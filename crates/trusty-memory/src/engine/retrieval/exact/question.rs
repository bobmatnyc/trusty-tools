//! The literals of a question (#14232).
//!
//! Why: exact lookup needs the issue numbers and names the user typed, from
//! the raw question, and must know whether anything else was asked.
//! What: [`Question::parse`] applies sections 4.1, 4.2 and 4.5 of the hybrid
//! recall design; [`Question::with_supplied`] takes the literals from a caller.
//! Test: `a_question_yields_its_literals_in_order`.

use super::literal::{Literal, MAX_NAME_BYTES, classify_name, is_plain_number, named_in_short};
use super::number::{NumberForm, is_tracker_word, number_form};

/// Most literals one question may look up.
pub(super) const MAX_LITERALS: usize = 8;

/// Words that ask for a memory without saying anything about it (section 4.5).
const FILLER: &[&str] = &[
    "a", "about", "all", "any", "are", "did", "do", "does", "find", "for", "give", "in", "is",
    "it", "me", "memories", "memory", "mention", "mentions", "of", "on", "or", "recall", "related",
    "say", "says", "search", "show", "that", "the", "to", "was", "what", "what's", "when", "where",
    "which", "who", "why",
];

/// Characters trimmed from both ends of a token.
const TRIM: &[char] = &[
    '(', ')', '[', ']', '{', '}', '<', '>', '"', '\'', '\u{2018}', '\u{2019}', '\u{201c}',
    '\u{201d}', ',', ';', '!', '?',
];

/// What a question asks to look up exactly.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Question {
    /// At most [`MAX_LITERALS`], in question order, without duplicates.
    pub(super) literals: Vec<Literal>,
    /// Literals past the limit, names too long to look up (cut short here),
    /// and supplied entries that name nothing.
    pub(super) skipped: Vec<String>,
    /// Whether nothing but literals and filler words was asked.
    pub(super) literal_only: bool,
}

/// One whitespace token, trimmed.
struct Token<'a> {
    text: &'a str,
    quoted: bool,
}

impl Question {
    /// Read the literals of `question`, all of them, then keep the first eight.
    /// Test: `a_question_yields_its_literals_in_order`.
    pub(super) fn parse(question: &str) -> Self {
        let found = read(question);
        Self::limited(found.literals, &found.too_long, found.literal_only)
    }

    /// Look up `supplied` instead of the question's own literals.
    ///
    /// Why: a caller that shortens a long prompt reads the literals from the
    /// full prompt first, or the shortening could remove one.
    /// What: each entry is read as a question of its own, and all its literals
    /// count; one that is no literal by itself is matched as an exact name when
    /// it is one token of three or more characters, and is skipped otherwise.
    /// `question` still decides whether only literals were asked.
    /// Test: `supplied_literals_replace_the_questions_own`,
    /// `a_supplied_entry_can_hold_several_literals`.
    pub(super) fn with_supplied(question: &str, supplied: &[String]) -> Self {
        let mut literals: Vec<Literal> = Vec::new();
        let mut unusable = Vec::new();
        for entry in supplied {
            let mut own = read(entry);
            if own.is_empty() {
                own = read(&format!("`{}`", entry.trim()));
            }
            if own.is_empty() {
                unusable.push(entry.clone());
            }
            unusable.extend(own.too_long);
            // #14232: an entry can hold more than one literal.
            for literal in own.literals {
                push_new(&mut literals, literal);
            }
        }
        let literal_only = read(question).literal_only;
        Self::limited(literals, &unusable, literal_only)
    }

    fn limited(mut literals: Vec<Literal>, unusable: &[String], literal_only: bool) -> Self {
        let over = literals.split_off(literals.len().min(MAX_LITERALS));
        let mut skipped: Vec<String> = over.into_iter().map(|l| l.shown).collect();
        skipped.extend(unusable.iter().map(|text| named_in_short(text)));
        Self {
            literal_only: literal_only && !literals.is_empty(),
            literals,
            skipped,
        }
    }
}

/// Every literal of `question` as the answer names it, without the limit.
///
/// What: a name too long to look up comes last and whole, so the recall it is
/// supplied to can tell that it is too long, and names it as skipped.
/// Test: `a_question_yields_its_literals_in_order`,
/// `a_very_long_token_is_skipped_and_named_in_short`.
pub(super) fn literal_texts(question: &str) -> Vec<String> {
    let found = read(question);
    let shown = found.literals.into_iter().map(|l| l.shown);
    shown.chain(found.too_long).collect()
}

fn push_new(literals: &mut Vec<Literal>, literal: Literal) {
    if !literals.iter().any(|l| l.same_as(&literal)) {
        literals.push(literal);
    }
}

/// What one text holds, without the limit of eight.
struct Found {
    literals: Vec<Literal>,
    /// Names longer than [`MAX_NAME_BYTES`], whole.
    too_long: Vec<String>,
    /// Whether the text holds nothing else but filler words.
    literal_only: bool,
}

impl Found {
    fn is_empty(&self) -> bool {
        self.literals.is_empty() && self.too_long.is_empty()
    }
}

/// All literals of `question`, and whether it holds nothing else.
fn read(question: &str) -> Found {
    let (mut found, rest) = take_issue_numbers(question);
    let tokens: Vec<(usize, Token<'_>)> = words(&rest)
        .map(|(at, raw)| (at, trim_token(raw)))
        .filter(|(_, t)| !t.text.is_empty())
        .collect();
    let alone = found.is_empty() && tokens.len() == 1;
    let (mut numbers, mut too_long) = (Vec::new(), Vec::new());
    let mut other = false;
    let mut previous = "";
    for (at, token) in &tokens {
        if let Some(kind) = classify_name(token.text, token.quoted, alone) {
            // #14232: one pasted token must not fill the answer's note.
            if token.text.len() > MAX_NAME_BYTES {
                too_long.push(token.text.to_string());
            } else {
                found.push((*at, Literal::name(token.text, kind)));
            }
        } else if is_plain_number(token.text) {
            numbers.push((*at, Literal::number(token.text)));
        } else if !is_filler(token.text, previous) {
            other = true;
        }
        previous = token.text;
    }
    // Section 4.1: a plain number counts only when nothing else was asked.
    let literal_only = !other && !(found.is_empty() && numbers.is_empty());
    if literal_only {
        found.extend(numbers);
    }
    found.sort_by_key(|(at, _)| *at);
    let mut literals = Vec::new();
    for (_, literal) in found {
        push_new(&mut literals, literal);
    }
    Found {
        literals,
        too_long,
        literal_only,
    }
}

fn is_filler(token: &str, previous: &str) -> bool {
    let lower = token.to_lowercase();
    FILLER.contains(&lower.as_str())
        || is_tracker_word(&lower)
        || (lower == "request" && previous.eq_ignore_ascii_case("pull"))
}

/// Take the issue numbers out of `question`: each with its offset, and the
/// question with every one blanked, offsets unchanged.
///
/// What: blanks the tracker word or `#`, the number, a possessive `'s`, and a
/// repository name joined to the `#`, which section 4.1 does not compare.
/// Test: `a_question_yields_its_literals_in_order`.
fn take_issue_numbers(question: &str) -> (Vec<(usize, Literal)>, String) {
    let mut found = Vec::new();
    let mut spans = Vec::new();
    for (start, end) in digit_runs(question) {
        let Some(hit) = number_form(question, start, end) else {
            continue;
        };
        let from = match hit.form {
            NumberForm::Plain => continue,
            NumberForm::Hash => repository_start(&question[..hit.start]),
            NumberForm::Word => hit.start,
        };
        let after = &question[end..];
        let possessive = ["'s", "\u{2019}s"]
            .into_iter()
            .find(|s| after.starts_with(s))
            .map_or(0, str::len);
        found.push((hit.start, Literal::issue(&question[start..end])));
        spans.push(from..end + possessive);
    }
    let mut rest = String::with_capacity(question.len());
    for (at, c) in question.char_indices() {
        if spans.iter().any(|s| s.contains(&at)) {
            rest.extend(std::iter::repeat_n(' ', c.len_utf8()));
        } else {
            rest.push(c);
        }
    }
    (found, rest)
}

/// Where the `owner/repo` that ends `before` starts, or its end when there is
/// none.
fn repository_start(before: &str) -> usize {
    let name = |c: char| c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | '/');
    let start = before.trim_end_matches(name).len();
    let repository = &before[start..];
    let one_slash = repository
        .split_once('/')
        .is_some_and(|(o, r)| !o.is_empty() && !r.is_empty() && !r.contains('/'));
    if one_slash { start } else { before.len() }
}

/// The byte ranges of the runs of ASCII digits in `text`.
fn digit_runs(text: &str) -> Vec<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut runs = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        let start = at;
        while at < bytes.len() && bytes[at].is_ascii_digit() {
            at += 1;
        }
        if at > start {
            runs.push((start, at));
        } else {
            at += 1;
        }
    }
    runs
}

/// The whitespace-separated words of `text` with their byte offsets.
fn words(text: &str) -> impl Iterator<Item = (usize, &str)> {
    text.split_whitespace()
        .map(move |w| (w.as_ptr() as usize - text.as_ptr() as usize, w))
}

/// Trim one token as section 4.2 says: brackets, quotes and punctuation, a
/// final `.` or `:`, a final `'s`, backticks, and a line number.
fn trim_token(raw: &str) -> Token<'_> {
    let mut text = raw;
    let mut quoted = false;
    loop {
        let before = text;
        text = text.trim_matches(TRIM).trim_end_matches(['.', ':']);
        for suffix in ["'s", "\u{2019}s"] {
            text = text.strip_suffix(suffix).unwrap_or(text);
        }
        if let Some(inner) = text.strip_prefix('`').and_then(|t| t.strip_suffix('`')) {
            text = inner;
            quoted = true;
        }
        text = strip_line_number(text);
        if text == before {
            break;
        }
    }
    // A backtick left over belongs to a quote of several words.
    text = text.trim_matches('`');
    Token { text, quoted }
}

/// `text` without a final `:277`.
fn strip_line_number(text: &str) -> &str {
    match text.rsplit_once(':') {
        Some((head, line))
            if !line.is_empty()
                && !head.ends_with(':')
                && line.bytes().all(|b| b.is_ascii_digit()) =>
        {
            head
        }
        _ => text,
    }
}
