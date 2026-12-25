//! Whether a message names a transaction, and whether it is open (#13772).
//!
//! Why: #13772 — mail about an unresolved transaction, such as an unconfirmed
//! refund, never enters an archive proposal, and mail whose transaction state
//! is unclear stays out too. Prose cannot prove a transaction finished: a
//! later sentence can reopen it in words no list holds.
//! What: [`transaction_of`] reads the sender, subject and every text body. A
//! listed word makes the message `Unclear`, or `Unresolved` beside open
//! wording ([`OPEN_PHRASES`]); nothing in the message clears it.
//! Cost: mail with a listed transaction word is never proposed, settled receipts included.
//! Limits: a transaction named by no listed word, languages other than
//! English (bar the refund words), look-alike letters, images and attachments
//! are not seen. A body that is only HTML is read with its markup too, so a
//! listed word there keeps the message back.
//! Every pass is linear in the text; `build_facts` scans no text over
//! `TEXT_CAP` and calls it `Unclear`.
//! Test: `crate::ask::tests::archive_transaction_tests` — the whole module.

use super::Transaction;

/// Money owed back or contested, matched anywhere, also inside a word.
const CLAIM_TERMS: &[&str] = &[
    "refund",
    "reimburs",
    "chargeback",
    "charge back",
    "disput",
    "rembours",
    "reembols",
    "rimborso",
    "erstattung",
];

/// Transaction words matched at the start of a word (`charg` in `charged`).
const STEMS: &[&str] = &[
    "pay",
    "paid",
    "unpaid",
    "prepaid",
    "repay",
    "autopay",
    "invoic",
    "charg",
    "billed",
    "billing",
    "receipt",
    "transaction",
    "debit",
    "order",
    "preorder",
    "reorder",
    "backorder",
    "purchas",
    "deliver",
    "shipp",
    "shipment",
    "dispatch",
    "parcel",
    "transfer",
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
    "ereceipt",
    "einvoic",
    "ebill",
];

/// Transaction words matched whole, with or without a plural `s`.
const WORDS: &[&str] = &[
    "bill", "card", "amount", "fee", "money", "fund", "balance", "$", "€", "£", "usd", "eur",
    "gbp", "ship", "package", "bought", "owe", "owed", "owing", "loan", "mortgage", "rent",
    "salary", "cash",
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

/// Whether `c` is a letter. A digit ends a word, so `usd40` names `usd` (#13772).
fn wordy(c: Option<char>) -> bool {
    c.is_some_and(char::is_alphabetic)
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

/// The first listed transaction word in the folded `text`.
fn term_in(text: &str) -> Option<&'static str> {
    let starts = |stem: &str| {
        text.match_indices(stem)
            .any(|(at, _)| !wordy(text[..at].chars().next_back()))
    };
    let claim = CLAIM_TERMS.iter().copied().find(|t| text.contains(t));
    claim
        .or_else(|| STEMS.iter().copied().find(|stem| starts(stem)))
        .or_else(|| first_of(text, WORDS))
}

/// The transaction state `texts` give, with the phrase it rests on.
///
/// Why: #13772 — the one rule, so propose, manual review and recheck agree.
/// What: see the module header.
/// Test: `crate::ask::tests::archive_transaction_tests::the_state_comes_from_listed_and_open_wording`,
/// `crate::ask::tests::archive_transaction_tests::mail_with_a_transaction_word_stays_out_on_every_route`.
pub(super) fn transaction_of(texts: &[&str]) -> (Transaction, Option<&'static str>) {
    let text = folded(&texts.join(" . "));
    let Some(term) = term_in(&text) else {
        return (Transaction::NotMentioned, None);
    };
    match first_of(&text, OPEN_PHRASES) {
        Some(open) => (Transaction::Unresolved, Some(open)),
        None => (Transaction::Unclear, Some(term)),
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
