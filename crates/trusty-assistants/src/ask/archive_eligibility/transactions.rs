//! What code can tell about a transaction in one message (#13772).
//!
//! Why: #13772 — mail about an unresolved transaction, such as an unconfirmed
//! refund, never enters an archive proposal, and mail whose transaction state
//! is unclear stays out too.
//! What: [`transaction_of`] reads the sender, subject and every text body.
//! Any open wording beside a transaction word gives `Unresolved`, whatever
//! else the message says. A refund, dispute or reimbursement is never read as
//! settled, because the sender's word does not prove the money arrived. Any
//! other named transaction needs a plain statement that it finished
//! ([`states_settled`]), else it is `Unclear`. A bare shopping word, as in a
//! promotion, is not a transaction. Known misses: a state worded outside
//! these lists, languages other than English (bar the refund words), look-alike
//! letters, text inside images or attachments, a second open transaction that
//! a settled one hides, and a sender's false statement that a payment is done.
//! Known over-keeping: a refund policy in a footer, or a promotion holding a
//! shopping word and an open phrase.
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
    "credit note",
    "rembours",
    "reembols",
    "rimborso",
    "erstattung",
];

/// Phrases that name one transaction of the owner's.
const NAMED_TERMS: &[&str] = &[
    "your payment",
    "payment of",
    "payment for",
    "transaction",
    "invoice",
    "your transfer",
    "wire transfer",
    "bank transfer",
    "money transfer",
    "direct debit",
    "direct deposit",
    "your deposit",
    "your withdrawal",
    "payout",
    "order number",
    "order #",
    "order no",
    "order confirmation",
    "order confirmed",
    "order received",
    "order shipped",
    "your order has",
    "your order is",
    "your order was",
    "your order will",
    "your purchase has",
    "your purchase is",
    "your purchase was",
    "your receipt",
    "receipt for",
    "receipt from",
    "your return",
    "your claim",
    "insurance claim",
    "your booking",
    "your reservation",
    "we charged",
    "was charged",
    "were charged",
    "been charged",
    "card charge",
    "charged to",
    "authorization hold",
];

/// Shopping and money words; a transaction only beside [`OPEN_PHRASES`].
const MENTION_TERMS: &[&str] = &[
    "order",
    "purchase",
    "payment",
    "transfer",
    "deposit",
    "withdrawal",
    "charge",
    "return",
    "credit",
    "receipt",
    "booking",
    "reservation",
    "subscription",
    "billing",
    "claim",
    "card",
    "delivery",
    "$",
    "€",
    "£",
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

/// Statements that a transaction finished.
const SETTLED_PHRASES: &[&str] = &[
    "payment received",
    "payment was received",
    "payment has been received",
    "received your payment",
    "thank you for your payment",
    "payment successful",
    "payment was successful",
    "payment confirmed",
    "payment complete",
    "payment completed",
    "payment processed",
    "payment was processed",
    "payment has been processed",
    "paid in full",
    "has been paid",
    "was paid",
    "successfully paid",
    "successfully charged",
    "transaction complete",
    "transaction completed",
    "transaction was successful",
    "transfer complete",
    "transfer completed",
    "order complete",
    "order completed",
    "order delivered",
    "order was delivered",
    "order has been delivered",
];

/// Words that turn a settled phrase of the same sentence into no statement.
const DOUBT_WORDS: &[&str] = &[
    "not", "no", "never", "if", "once", "until", "unless", "when", "whenever", "whether", "after",
    "before", "should", "may", "might", "could", "cannot", "will", "would", "must", "without",
    "assuming", "please", "soon", "yet",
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
/// one space.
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

/// Whether `phrase`, or it with a plural `s`, stands in `text` as whole words.
fn has_words(text: &str, phrase: &str) -> bool {
    let word = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
    // A phrase ending in a sign (`order #`) has no word boundary there.
    let open_start = !word(phrase.chars().next());
    let open_end = !word(phrase.chars().next_back());
    text.match_indices(phrase).any(|(at, _)| {
        let after = &text[at + phrase.len()..];
        let plural = after.strip_prefix('s').unwrap_or(after);
        (open_start || !word(text[..at].chars().next_back()))
            && (open_end || !word(after.chars().next()) || !word(plural.chars().next()))
    })
}

/// The first phrase of `phrases` that [`has_words`] finds in `text`.
fn first_of(text: &str, phrases: &[&'static str]) -> Option<&'static str> {
    phrases.iter().copied().find(|p| has_words(text, p))
}

/// Whether a sentence of the folded `text` plainly states a finished
/// transaction: a [`SETTLED_PHRASES`] phrase, no doubt word, no question.
fn states_settled(text: &str) -> bool {
    let mut start = 0;
    let mut sentences = Vec::new();
    for (at, c) in text.char_indices() {
        let next = at + c.len_utf8();
        // A stop inside an amount (`$40.00`) does not end a sentence.
        let ends = text[next..].chars().next().is_none_or(|n| n == ' ');
        if matches!(c, '.' | '!' | '?' | ';') && ends {
            sentences.push(&text[start..next]);
            start = next;
        }
    }
    sentences.push(&text[start..]);
    sentences.iter().any(|s| {
        let doubt = s
            .split(|c: char| !c.is_alphanumeric() && c != '\'')
            .any(|w| DOUBT_WORDS.contains(&w) || w.ends_with("n't"));
        !doubt && !s.ends_with('?') && first_of(s, SETTLED_PHRASES).is_some()
    })
}

/// The transaction state `texts` give, with the phrase it rests on.
///
/// Why: #13772 — the one rule, so propose, manual review and recheck agree.
/// What: see the module header. Open wording always wins, so no other text
/// in the message, such as a claim that it is safe to archive, clears it.
/// Test: `crate::ask::tests::archive_transaction_tests::the_state_comes_from_open_and_settled_wording`.
pub(super) fn transaction_of(texts: &[&str]) -> (Transaction, Option<&'static str>) {
    let text = folded(&texts.join(" . "));
    let claim = CLAIM_TERMS.iter().copied().find(|t| text.contains(t));
    let named = first_of(&text, NAMED_TERMS);
    let Some(term) = claim.or(named).or_else(|| first_of(&text, MENTION_TERMS)) else {
        return (Transaction::NotMentioned, None);
    };
    if let Some(open) = first_of(&text, OPEN_PHRASES) {
        return (Transaction::Unresolved, Some(open));
    }
    if claim.is_some() {
        return (Transaction::Unclear, Some(term));
    }
    if states_settled(&text) {
        return (Transaction::Settled, Some(term));
    }
    match named {
        Some(_) => (Transaction::Unclear, named),
        None => (Transaction::NotMentioned, None),
    }
}

/// The text of `html` with each tag replaced by `gap` and entities decoded.
///
/// What: a tag ends at its first `>`, never later than a mail client ends
/// it, so no visible text is dropped; an unclosed tag is kept as text.
/// Test: `crate::ask::tests::archive_transaction_tests::every_text_body_is_read`.
pub(super) fn html_text(html: &str, gap: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(at) = rest.find('<') {
        out.push_str(&rest[..at]);
        let tag = &rest[at + 1..];
        let opens = tag
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || matches!(c, '/' | '!' | '?'));
        match tag.find('>') {
            Some(end) if opens => {
                out.push_str(gap);
                rest = &tag[end + 1..];
            }
            _ => {
                out.push('<');
                rest = tag;
            }
        }
    }
    out.push_str(rest);
    decode_entities(&out)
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

/// `text` with numeric and the common named entities decoded.
fn decode_entities(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        let tail = &rest[at + 1..];
        // An entity name is short; a far `;` belongs to other text.
        let found = tail
            .bytes()
            .take(12)
            .position(|b| b == b';')
            .and_then(|end| entity(&tail[..end]).map(|c| (c, end)));
        match found {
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
    out
}
