//! Filter A: the review flags over a draft's text (#13525, design 3A).
//!
//! Why: the model cannot be held to "no commitment" by instruction, so a
//! deterministic check in code marks first-person promises, status claims,
//! deadlines and dates the source does not state. Flag-and-show (See
//! #13525): the text is never changed or withheld.
//! What: [`flags`] runs four patterns, one per [`FlagRule`], over the text.
//! The date rule drops a token the source carries as a whole token; no
//! source text counts as empty, so every token is flagged (#13525, fail
//! closed). Overlapping matches are resolved so the spans
//! never overlap: the earlier start wins, then the longer span, then the
//! rule listed first in [`FlagRule`]. Spans are char indices, end exclusive.
//! The rules are heuristics: a paraphrase such as "you can expect it
//! Thursday" is caught only by the date rule, and only when the source
//! lacks the day.
//! Test: `super::super::tests::reply_drafts_tests::each_rule_flags_its_phrases`,
//! `super::super::tests::reply_drafts_tests::flags_are_char_indices_into_the_text`,
//! `super::super::tests::reply_drafts_tests::a_date_token_in_the_source_is_not_flagged_and_one_absent_is`,
//! `super::super::tests::reply_drafts_tests::every_must_flag_draft_in_the_corpus_is_flagged`.

use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

use super::DraftFlag;

/// Why a span of a draft is flagged; sent as a snake_case string.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlagRule {
    /// A first-person future or commitment verb: "I'll", "we will".
    Commitment,
    /// A claim about status: "on track", "done", "shipped".
    StatusClaim,
    /// A deadline phrase: "by Friday", "in two days", "tomorrow".
    Deadline,
    /// A date or time token the turn's source text does not carry.
    UnsourcedDate,
}

/// The weekday names, for the deadline patterns (case-insensitive there).
const WEEKDAYS: &str = "monday|tuesday|wednesday|thursday|friday|saturday|sunday";

/// The full month names except "May", which is also a verb.
const MONTHS: &str =
    "January|February|March|April|June|July|August|September|October|November|December";

/// First-person future and commitment verbs.
static COMMITMENT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)\b(?:I|we)(?:\s*['’]ll|\s+will|\s+shall)\b",
        r"|\b(?:I|we)(?:\s+am|\s+are|['’]m|['’]re)\s+going\s+to\b",
        r"|\b(?:I|we)\s+can\s+have\s+(?:it|this|that|them)\b",
        r"|\bwill\s+have\s+(?:it|this|that|them)\b",
        r"|\b(?:I|we)\s+(?:promise|commit)\b",
    ))
    .expect("static regex")
});

/// Status claims.
static STATUS_CLAIM: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:on\s+track|done|shipped|completed|handled|finished|taken\s+care\s+of)\b")
        .expect("static regex")
});

/// Deadline phrases: "by/before/until <when>", "in <n> <unit>", and the
/// relative words that are deadlines on their own.
static DEADLINE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        concat!(
            r"(?i)\b(?:by|before|until|no\s+later\s+than)\s+(?:(?:this|next)\s+)?(?:{wd}",
            r"|weekend|eod|eow|cob|noon|tonight|tomorrow|today",
            r"|end\s+of\s+(?:the\s+)?(?:day|week|month)",
            r"|the\s+\d{{1,2}}(?:st|nd|rd|th)|\d{{1,2}}(?::\d{{2}})?\s*(?:am|pm))\b",
            r"|\bin\s+(?:\d+|a|an|one|two|three|four|five|six|seven|a\s+few|a\s+couple(?:\s+of)?)",
            r"\s+(?:minutes?|hours?|days?|weeks?|months?)\b",
            r"|\b(?:tomorrow|tonight|eod|eow)\b",
            r"|\bnext\s+(?:week|month|{wd})\b",
            r"|\bend\s+of\s+(?:the\s+)?(?:day|week|month)\b",
        ),
        wd = WEEKDAYS
    ))
    .expect("static regex")
});

/// Date and time tokens, names case-sensitive so "may" and "march" as
/// words are not dates.
static DATE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        concat!(
            r"\b(?:Monday|Tuesday|Wednesday|Thursday|Friday|Saturday|Sunday)\b",
            r"|\b(?:{months}|May|Jan|Feb|Mar|Apr|Jun|Jul|Aug|Sept?|Oct|Nov|Dec)\.?\s+\d{{1,2}}(?:st|nd|rd|th)?\b",
            r"|\b(?:{months})\b",
            r"|\bthe\s+\d{{1,2}}(?:st|nd|rd|th)\b",
            r"|\b\d{{4}}-\d{{2}}-\d{{2}}\b",
            r"|\b\d{{1,2}}/\d{{1,2}}(?:/\d{{2,4}})?\b",
            r"|\b\d{{1,2}}(?::\d{{2}})?\s?(?:am|pm|AM|PM)\b",
            r"|\b\d{{1,2}}:\d{{2}}\b",
        ),
        months = MONTHS
    ))
    .expect("static regex")
});

/// The review flags over `text`; `source` is the turn's source text, if any.
///
/// What: see the module doc. `None` is read as empty source text.
/// Test: `super::super::tests::reply_drafts_tests::a_date_token_in_the_source_is_not_flagged_and_one_absent_is`. Postcondition: every flag has `end > start`,
/// `matched` equals the chars `start..end` of `text`, and the flags are
/// sorted by `start` and never overlap.
pub fn flags(text: &str, source: Option<&str>) -> Vec<DraftFlag> {
    let rules: [(FlagRule, &Regex); 4] = [
        (FlagRule::Commitment, &*COMMITMENT),
        (FlagRule::StatusClaim, &*STATUS_CLAIM),
        (FlagRule::Deadline, &*DEADLINE),
        (FlagRule::UnsourcedDate, &*DATE),
    ];
    // #13525: no source is empty source; the date rule never skips.
    let source = source.unwrap_or_default().to_lowercase();
    // (byte start, byte end, rule) of every match the rules keep.
    let mut found: Vec<(usize, usize, FlagRule)> = Vec::new();
    for (rule, pattern) in rules {
        for m in pattern.find_iter(text) {
            let carried =
                rule == FlagRule::UnsourcedDate && carries(&source, &m.as_str().to_lowercase());
            if !carried && m.end() > m.start() {
                found.push((m.start(), m.end(), rule));
            }
        }
    }
    found.sort_by_key(|&(start, end, rule)| (start, std::cmp::Reverse(end), rule));
    let mut out: Vec<DraftFlag> = Vec::new();
    let mut taken = 0;
    for (start, end, rule) in found {
        if start < taken {
            continue;
        }
        taken = end;
        let char_start = text[..start].chars().count();
        let matched = text[start..end].to_string();
        out.push(DraftFlag {
            start: char_start,
            end: char_start + matched.chars().count(),
            rule,
            matched,
        });
    }
    debug_assert!(out.windows(2).all(|w| w[0].end <= w[1].start));
    out
}

/// Whether `source` (lower-cased) carries `token` (lower-cased) as a whole
/// token: no letter or digit right before or after it. "dec 2026" does not
/// carry "dec 20".
fn carries(source: &str, token: &str) -> bool {
    source.match_indices(token).any(|(at, _)| {
        let before = source[..at].chars().next_back();
        let after = source[at + token.len()..].chars().next();
        !before.is_some_and(char::is_alphanumeric) && !after.is_some_and(char::is_alphanumeric)
    })
}
