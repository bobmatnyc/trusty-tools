//! What code can tell about a transaction in one message (#13772).
//!
//! Why: #13772 — mail about an unresolved transaction, such as an unconfirmed
//! refund, never enters an archive proposal, and mail whose transaction state
//! is unclear stays out too.
//! What: [`transaction_of`] reads the sender, subject and every text body.
//! A transaction word makes the message `Unclear` by default, or `Unresolved`
//! beside open wording ([`OPEN_PHRASES`]). Only positive evidence clears it:
//! every kind of transaction it names ([`PARTS`]) has its own finished
//! statement, every sentence naming one is a plain statement
//! ([`plain_statement`]), and it shows one amount, order and invoice at most. A refund, credit,
//! renewal, booking or deposit has no such statement, so it always stays out.
//! Known misses: a transaction named by no listed word, languages other than
//! English (bar the refund words), look-alike letters, images and
//! attachments, a sentence that reopens a settled one without a listed word,
//! and a sender's false statement. Known over-keeping: most promotions that
//! name an order, a price or a delivery, and most real receipts, because a
//! shop name in the sentence is not a known word; a message with only an HTML
//! body is read with its markup too, so it never counts as settled.
//! Cost: every pass is linear in the text; `build_facts` scans no text over
//! `TEXT_CAP` and calls it `Unclear`.
//! Test: `crate::ask::tests::archive_transaction_tests` — the whole module.

use super::Transaction;

/// Money owed back or contested, matched inside words. Never `Settled`.
const CLAIM_TERMS: &[&str] = &[
    "refund",
    "reimburs",
    "chargeback",
    "charge back",
    "charge-back",
    "disput",
    "rembours",
    "reembols",
    "rimborso",
    "erstattung",
];

/// One kind of transaction: the words that name it and the statements that
/// say it finished. A statement about one part never settles another.
struct Part {
    /// Matched at the start of a word (`charg` in `charged`).
    stems: &'static [&'static str],
    /// Matched as whole words, with or without a plural `s`.
    words: &'static [&'static str],
    /// Empty when no wording proves it finished.
    settled: &'static [&'static str],
}

/// The transaction kinds; the last one is never `Settled`.
const PARTS: &[Part] = &[
    // Money the owner pays.
    Part {
        stems: &[
            "pay",
            "paid",
            "unpaid",
            "prepaid",
            "repay",
            "invoic",
            "charg",
            "billed",
            "billing",
            "receipt",
            "transaction",
            "debit",
        ],
        words: &[
            "bill", "card", "amount", "fee", "money", "fund", "balance", "$", "€", "£", "usd",
            "eur", "gbp",
        ],
        settled: &[
            "payment received",
            "payment was received",
            "payment has been received",
            "received your payment",
            "payment successful",
            "payment was successful",
            "payment complete",
            "payment completed",
            "paid in full",
            "has been paid",
            "was paid",
            "successfully paid",
            "successfully charged",
            "transaction complete",
            "transaction completed",
            "transaction was successful",
        ],
    },
    // Goods on their way to the owner.
    Part {
        stems: &[
            "order", "preorder", "reorder", "purchas", "deliver", "shipp", "shipment", "dispatch",
            "parcel",
        ],
        words: &["ship", "package", "bought"],
        settled: &[
            "order delivered",
            "order was delivered",
            "order has been delivered",
        ],
    },
    Part {
        stems: &["transfer"],
        words: &[],
        settled: &["transfer complete", "transfer completed"],
    },
    Part {
        stems: &[
            "credit",
            "renew",
            "subscription",
            "booking",
            "booked",
            "reserv",
            "return",
            "claim",
            "deposit",
            "withdraw",
            "payout",
            "rebate",
            "cashback",
            "compensat",
            "installment",
            "instalment",
            "donat",
        ],
        words: &["owe", "owed", "owing", "loan", "mortgage", "salary", "cash"],
        settled: &[],
    },
];

/// Wording that says something is not finished.
const OPEN_PHRASES: &[&str] = &[
    "pending",
    "unconfirmed",
    "not confirmed",
    "not yet",
    "awaiting",
    "waiting for",
    "waiting on",
    "in progress",
    "processing",
    "being processed",
    "under review",
    "being reviewed",
    "on hold",
    "failed",
    "declined",
    "unsuccessful",
    "not successful",
    "not received",
    "not complete",
    "not completed",
    "not been",
    "has not",
    "hasn't",
    "have not",
    "haven't",
    "did not go through",
    "didn't go through",
    "unable to",
    "could not",
    "couldn't",
    "incomplete",
    "unresolved",
    "unpaid",
    "overdue",
    "past due",
    "is due",
    "amount due",
    "balance due",
    "due on",
    "due by",
    "delayed",
    "reversed",
    "will be processed",
    "will be charged",
    "will be credited",
    "will be debited",
    "will be paid",
    "has shipped",
    "on its way",
    "in transit",
    "out for delivery",
    "estimated delivery",
];

/// The signs an amount follows.
const CURRENCY: &[&str] = &["$", "€", "£"];

/// The only words a sentence about a settled transaction may hold. Any other
/// word (`if`, `rejected`, `second`, a name) leaves the state unclear.
const PLAIN_WORDS: &[&str] = &[
    "a",
    "an",
    "the",
    "your",
    "you",
    "we",
    "us",
    "our",
    "is",
    "was",
    "has",
    "have",
    "been",
    "in",
    "on",
    "for",
    "with",
    "by",
    "and",
    "thank",
    "thanks",
    "number",
    "reference",
    "date",
    "total",
    "amount",
    "usd",
    "eur",
    "gbp",
    "card",
    "bill",
    "invoice",
    "receipt",
    "payment",
    "transaction",
    "transfer",
    "order",
    "purchase",
    "paid",
    "charged",
    "received",
    "delivered",
    "complete",
    "completed",
    "successful",
    "successfully",
    "full",
];

/// Whether `c` shows nothing, so it must not split a word past the rule.
fn invisible(c: char) -> bool {
    matches!(
        c as u32,
        0xad | 0x34f | 0x180e | 0xfeff
            | 0x200b..=0x200f
            | 0x202a..=0x202e
            | 0x2060..=0x2069
            | 0xfe00..=0xfe0f
    )
}

/// `text` for matching: lowercase, [`invisible`] characters dropped,
/// full-width letters and curly apostrophes made plain, each whitespace run
/// one space. One pass.
fn folded(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars().filter(|c| !invisible(*c)) {
        let c = match c as u32 {
            0x2018 | 0x2019 => '\'',
            0x2010 | 0x2011 => '-',
            code @ 0xff01..=0xff5e => char::from_u32(code - 0xfee0).unwrap_or(c),
            _ => c,
        };
        if !c.is_whitespace() {
            out.extend(c.to_lowercase());
        } else if !out.ends_with(' ') {
            out.push(' ');
        }
    }
    out
}

/// Whether `c` is a letter or digit.
fn wordy(c: Option<char>) -> bool {
    c.is_some_and(char::is_alphanumeric)
}

/// Whether `phrase`, or it with a plural `s`, stands in `text` as whole words.
fn has_words(text: &str, phrase: &str) -> bool {
    // A currency sign has no word boundary.
    let sign = !wordy(phrase.chars().next());
    text.match_indices(phrase).any(|(at, _)| {
        let after = &text[at + phrase.len()..];
        let plural = after.strip_prefix('s').unwrap_or(after);
        sign || !wordy(text[..at].chars().next_back())
            && (!wordy(after.chars().next()) || !wordy(plural.chars().next()))
    })
}

/// The first phrase of `phrases` that [`has_words`] finds in `text`.
fn first_of(text: &str, phrases: &[&'static str]) -> Option<&'static str> {
    phrases.iter().copied().find(|p| has_words(text, p))
}

impl Part {
    /// The first word of this part that `text` holds.
    fn term_in(&self, text: &str) -> Option<&'static str> {
        let starts = |stem: &str| {
            text.match_indices(stem)
                .any(|(at, _)| !wordy(text[..at].chars().next_back()))
        };
        self.stems
            .iter()
            .copied()
            .find(|stem| starts(stem))
            .or_else(|| first_of(text, self.words))
    }
}

/// The sentences of the folded `text`.
fn sentences(text: &str) -> Vec<&str> {
    let mut start = 0;
    let mut found = Vec::new();
    for (at, c) in text.char_indices() {
        let next = at + c.len_utf8();
        // A stop inside an amount (`$40.00`) does not end a sentence.
        let ends = text[next..].chars().next().is_none_or(|n| n == ' ');
        if matches!(c, '.' | '!' | '?') && ends {
            found.push(&text[start..next]);
            start = next;
        }
    }
    found.push(&text[start..]);
    found
}

/// Whether `sentence` is no question and holds only [`PLAIN_WORDS`] and
/// numbers.
fn plain_statement(sentence: &str) -> bool {
    !sentence.ends_with('?')
        && sentence
            .split(|c: char| !c.is_alphanumeric() && c != '\'')
            .all(|w| w.chars().all(|c| c.is_ascii_digit()) || PLAIN_WORDS.contains(&w))
}

/// Whether `text` shows two different numbers after `markers`: two amounts,
/// or two orders of which only one may be finished.
fn numbers_differ(text: &str, markers: &[&str]) -> bool {
    let mut first: Option<&str> = None;
    for marker in markers {
        for (at, _) in text.match_indices(marker) {
            let rest = text[at + marker.len()..].trim_start_matches([' ', '#']);
            let rest = rest.strip_prefix("number ").unwrap_or(rest);
            let end = rest
                .find(|c: char| !c.is_ascii_digit() && !matches!(c, '.' | ','))
                .unwrap_or(rest.len());
            let number = rest[..end].trim_end_matches(['.', ',']);
            if !number.is_empty() && *first.get_or_insert(number) != number {
                return true;
            }
        }
    }
    false
}

/// The transaction state of a message, with the phrase it rests on. `senders`
/// may name a transaction but never settle one; `texts` may do both.
///
/// Why: #13772 — the one rule, so propose, manual review and recheck agree.
/// What: see the module header.
/// Test: `crate::ask::tests::archive_transaction_tests::the_state_comes_from_open_and_settled_wording`,
/// `crate::ask::tests::archive_transaction_tests::a_transaction_without_settled_evidence_stays_out`.
pub(super) fn transaction_of(
    senders: &[&str],
    texts: &[&str],
) -> (Transaction, Option<&'static str>) {
    let stated = folded(&texts.join(" . "));
    let text = format!("{} . {stated}", folded(&senders.join(" . ")));
    let claim = CLAIM_TERMS.iter().copied().find(|t| text.contains(t));
    let named: Vec<(&Part, &'static str)> = PARTS
        .iter()
        .filter_map(|part| part.term_in(&text).map(|term| (part, term)))
        .collect();
    let Some(term) = claim.or_else(|| named.first().map(|(_, term)| *term)) else {
        return (Transaction::NotMentioned, None);
    };
    if let Some(open) = first_of(&text, OPEN_PHRASES) {
        return (Transaction::Unresolved, Some(open));
    }
    // #13772: unclear unless every part named has its own settled evidence.
    let settled = claim.is_none()
        && named
            .iter()
            .all(|(part, _)| first_of(&stated, part.settled).is_some())
        && ![CURRENCY, &["order"], &["invoice"]]
            .iter()
            .any(|markers| numbers_differ(&stated, markers))
        && sentences(&stated)
            .into_iter()
            .filter(|s| PARTS.iter().any(|part| part.term_in(s).is_some()))
            .all(plain_statement);
    if settled {
        (Transaction::Settled, Some(term))
    } else {
        (Transaction::Unclear, Some(term))
    }
}

/// The text of `html` with each tag replaced by `gap` and entities decoded.
///
/// What: a tag ends at its first `>`, never later than a mail client ends
/// it, so no visible text is dropped; an unclosed tag is kept as text.
/// Test: `crate::ask::tests::archive_transaction_tests::every_text_body_is_read`.
pub(super) fn html_text(html: &str, gap: &str) -> String {
    decode_entities(&strip_tags(html, gap).0).0
}

/// `html` with each tag replaced by `gap`, and the bytes examined for it.
/// Test: `tests::a_hostile_body_costs_linear_work`.
fn strip_tags(html: &str, gap: &str) -> (String, usize) {
    let mut out = String::with_capacity(html.len());
    let (mut rest, mut work) = (html, html.len());
    while let Some(at) = rest.find('<') {
        out.push_str(&rest[..at]);
        let tag = &rest[at + 1..];
        let opens = tag
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || matches!(c, '/' | '!' | '?'));
        // #13772: only an opening looks for its end, and that stretch is then
        // consumed, so no byte is searched twice.
        let close = if opens { tag.find('>') } else { None };
        if opens {
            work += close.map_or(tag.len(), |end| end + 1);
        }
        match close {
            Some(end) => {
                out.push_str(gap);
                rest = &tag[end + 1..];
            }
            // No `>` is left for this tag or any later one: all is text.
            None if opens => {
                out.push('<');
                out.push_str(tag);
                rest = "";
            }
            None => {
                out.push('<');
                rest = tag;
            }
        }
    }
    out.push_str(rest);
    (out, work)
}

/// The character the entity `name` (without `&` and `;`) stands for.
fn entity(name: &str) -> Option<char> {
    let code = match name {
        "nbsp" => 0x20,
        "amp" => 0x26,
        "lt" => 0x3c,
        "gt" => 0x3e,
        "quot" => 0x22,
        "apos" | "rsquo" | "lsquo" => 0x27,
        "shy" | "zwnj" | "zwj" => 0xad,
        "euro" => 0x20ac,
        "pound" => 0xa3,
        _ => {
            let digits = name.strip_prefix('#')?;
            match digits.strip_prefix(['x', 'X']) {
                Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                None => digits.parse().ok()?,
            }
        }
    };
    char::from_u32(code)
}

/// The most bytes read after `&` for an entity's `;`.
const ENTITY_BYTES: usize = 12;

/// `text` with numeric and the common named entities decoded, and the bytes
/// examined for it.
/// Test: `tests::a_hostile_body_costs_linear_work`.
fn decode_entities(text: &str) -> (String, usize) {
    let mut out = String::with_capacity(text.len());
    let (mut rest, mut work) = (text, text.len());
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        let tail = &rest[at + 1..];
        // An entity name is short; a far `;` belongs to other text.
        let end = tail.bytes().take(ENTITY_BYTES).position(|b| b == b';');
        work += end.map_or(tail.len().min(ENTITY_BYTES), |end| end + 1);
        match end.and_then(|end| entity(&tail[..end]).map(|c| (c, end))) {
            Some((c, end)) => {
                out.push(c);
                rest = &tail[end + 1..];
            }
            None => {
                out.push('&');
                rest = tail;
            }
        }
    }
    out.push_str(rest);
    (out, work)
}

#[cfg(test)]
mod tests {
    use super::super::provider_facts::TEXT_CAP;
    use super::*;

    /// #13772: on hostile bodies up to the cap, the bytes examined double
    /// when the body doubles; a rescan per `<` or `&` would square them.
    #[test]
    fn a_hostile_body_costs_linear_work() {
        for unit in ["<", "<a", "< ", "<!--", "</", "&", "&#", "&a;", "<b>&"] {
            let body = |size: usize| unit.repeat(size / unit.len());
            // One late `>` that a lone `<` must not search for each time.
            for end in ["", ">"] {
                let cost = |size: usize| {
                    let html = body(size) + end;
                    let (text, tags) = strip_tags(&html, " ");
                    tags + decode_entities(&text).1
                };
                let (half, full) = (cost(TEXT_CAP / 2), cost(TEXT_CAP));
                assert!(
                    full <= 2 * half + 256 && full <= 32 * TEXT_CAP,
                    "`{unit}` then `{end}`: {half} bytes examined at half the cap, {full} at the cap"
                );
            }
        }
    }
}
