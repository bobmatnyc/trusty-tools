//! Generic match and count claims against the turn's tool results (#13309).
//!
//! Why: on installed `ta` 736fa924b (2026-12-21) one reply said the items of
//! a fictional list "matched", another said "nine remaining", and a third
//! restated a Slack count ("17") from history, each with no tool call in the
//! turn. The Slack guard in [`super::store_claims`] reads Slack wording only,
//! so all three reached the owner and were logged for replay.
//! What: [`unbacked`] is true when no successful call that reads (any call
//! that is not [`is_acting_class`] and not [`reads_nothing`], #13773) ran in the turn and the reply's own words
//! assert a looked-up match or count:
//! - a match ([`MATCH`]): "matched", "mismatch", "do|does|did not match", or
//!   "all|both|none|each|every … match(es) the|your|its|their|with|up|in|on";
//! - a count: a whole number after "returned|found|matched|counted"
//!   ([`COUNT_AFTER`]), or before "remaining|remain(s)|left|matched|match|
//!   found|returned" with up to three words between ([`COUNT_BEFORE`]);
//! - a bare count: the whole reply is a short sentence ending in a number
//!   ("17.", "The answer is still 17.") and the question asks how many of a
//!   looked-up thing ([`LOOKUP_COUNT_Q`]).
//!
//! Not a claim: a time, date, decimal, money, percentage or ordinal (blanked
//! first, [`NOT_COUNTS`]); a number the question states, or the turn's
//! saved-state block states ([`state_numbers`]), or a `time_overlap` call of
//! the turn computed as minutes ([`computed_minutes`], #13773); a number followed
//! by a unit of time or measure ([`UNIT`]); a sentence that hedges
//! ([`HEDGE`]); any claim when the question carries its own data
//! ([`owner_data`]: arithmetic, a line break, or three or more commas). The
//! question is read without the window's own suffixes
//! ([`owner_turns::owner_question`]). Quotes and code are not the reply's
//! own words (the caller blanks them).
//! The word lists are bounded and reviewed, not a closed set: "12 items are
//! on the list" has no lookup verb and is no claim. A sentence that cannot
//! be sliced is a claim, so the check fails closed.
//! Test: `super::tests::unbacked_claim_cases_tests` — the whole module.

use std::collections::HashSet;
use std::ops::Range;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

use super::about_me::is_acting_class;
use super::live_state::ToolCallRecord;
use super::owner_turns;
use super::source_tools::reads_nothing;
use super::store_claims::sentences;
use super::time_overlap::TIME_OVERLAP_TOOL_NAME;

/// The whole answer in place of one stating a match or count no tool result
/// in the turn backs (#13309). It holds no number and no match claim, so a
/// second check leaves it unchanged.
pub const NO_TOOL_RESULT: &str = "No tool looked this up in this turn, so I can't confirm the \
     match or count I was about to give. Ask me to look it up and I'll run the search.";

/// A whole number in digits or words; "one" is left out, as it is mostly a
/// pronoun ("the one left").
const NUM: &str = concat!(
    r"(?:\d+|zero|two|three|four|five|six|seven|eight|nine|ten|eleven|twelve|thirteen",
    r"|fourteen|fifteen|sixteen|seventeen|eighteen|nineteen|twenty|thirty|forty|fifty|hundred)",
);

/// A time, date, decimal, money amount, percentage or ordinal: blanked
/// before any number is read, so "3:08" or "12/21" is no count.
static NOT_COUNTS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)\d+(?:[:/.]\d+)+|[$€£]\s?\d+|\d+\s*(?:%|percent\b|a\.?m\b|p\.?m\b)",
        r"|\d+(?:st|nd|rd|th)\b",
    ))
    .expect("static regex")
});

/// A whole number anywhere: the numbers a question states.
static NUMBER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!(r"(?i)\b{NUM}\b")).expect("static regex"));

/// A count after a lookup verb: "returned 17", "found nine".
static COUNT_AFTER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"(?i)\b(?:returned|found|matched|counted)\s+(?:only\s+|just\s+|exactly\s+|about\s+)?(?P<n>{NUM})\b"
    ))
    .expect("static regex")
});

/// A count before a lookup verb: "nine items are still remaining", "3 matched".
static COUNT_BEFORE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"(?i)\b(?P<n>{NUM})(?P<mid>(?:\s+[\w'’-]+){{0,3}}?)\s+(?:remaining|remains?|left|matched|match|found|returned)\b"
    ))
    .expect("static regex")
});

/// A match claim, in the reply's own words.
static MATCH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)\bmatched\b|\bmismatch(?:es|ed)?\b|\b(?:do|does|did)\s*(?:not\s+|n['’]t\s+)match\b",
        r"|\b(?:all|both|none|each|every)\b[^.!?\n]{0,60}?\bmatch(?:es)?\s+",
        r"(?:the|your|its|their|with|up|in|on)\b",
    ))
    .expect("static regex")
});

/// A unit of time or measure: "2 hours left" is no looked-up count.
static UNIT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)^(?:seconds?|secs?|minutes?|mins?|hours?|hrs?|days?|weeks?|months?|years?",
        r"|percent|dollars?|euros?|pounds?|cents?|miles?|km|kilomet(?:er|re)s?|met(?:er|re)s?",
        r"|feet|foot|inch(?:es)?|kg|kilos?|lbs?|grams?|calories|points?|times|degrees?)$",
    ))
    .expect("static regex")
});

/// A sentence that hedges rather than asserts: "I can't tell which matched".
static HEDGE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)\b(?:can['’]?t|cannot|couldn['’]?t|unable|whether|if|would|could|might|may",
        r"|without|don['’]?t\s+(?:have|know)|no\s+way\s+to)\b",
    ))
    .expect("static regex")
});

/// A question asking how many of a looked-up thing; the word after "how
/// many" is read for a unit ("how many hours") by [`lookup_count_question`].
static LOOKUP_COUNT_Q: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)\bhow\s+many\s+(?P<obj>[\w'’-]+)[^?\n]{0,80}?",
        r"\b(?:messages?|results?|items?|matches|entries|records|rows|e?mails?|files?",
        r"|documents?|docs?|tasks?|events?|hits?|threads?|contacts?|returned|found|matched",
        r"|remaining|left|search(?:es|ed)?)\b",
    ))
    .expect("static regex")
});

/// A whole reply that is a short sentence ending in a number: "17.", "It is
/// still 17", at most five words before it.
static BARE_COUNT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"(?i)^(?:[\w'’,]+\s+){{0,5}}?(?P<n>{NUM})\s*[.!]?$"
    ))
    .expect("static regex")
});

/// Arithmetic over two numbers: "9 + 8 − 4".
static ARITHMETIC: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\d+\s*[-+*/×÷−]\s*\d+").expect("static regex"));

/// Whether `own` (the reply's own words, quotes and code blanked) or `kept`
/// (the same, without a closing thread-name line) asserts a match or count
/// that no successful read in `calls` backs, for the owner's `question`;
/// `state` is the saved-state block the turn's system prompt carried, or "".
///
/// Why: #13309 AC1 — an ask never reports a looked-up result without a
/// matching tool call in that turn, whatever the source it names. A count
/// the state block gave the model this turn needs no tool.
/// What: the module rule. Any successful call that does not act backs every
/// claim in the reply, as a successful `slack-mcp` call backs a Slack claim.
/// The question is read as [`owner_turns::owner_question`] gives it, and
/// every number of [`state_numbers`] counts as stated.
/// Test: `super::tests::unbacked_claim_cases_tests::a_fictional_match_claim_is_replaced_where_slack_is_offered`,
/// `super::tests::unbacked_claim_cases_tests::a_restated_count_without_a_count_noun_or_slack_name_is_replaced`,
/// `super::tests::unbacked_claim_cases_tests::a_backed_count_or_match_in_the_same_turn_passes`,
/// `super::tests::unbacked_claim_cases_tests::owner_stated_numbers_and_owner_data_are_not_claims`,
/// `super::tests::unbacked_claim_cases_tests::times_dates_units_and_ordinary_numbers_are_not_claims`,
/// `super::tests::unbacked_claim_cases_tests::a_hedged_sentence_is_not_a_claim`,
/// `super::tests::unbacked_claim_cases_tests::a_count_the_state_block_states_passes_with_no_call`,
/// `super::tests::unbacked_claim_cases_tests::a_window_ask_match_or_count_with_no_call_is_replaced`.
/// #14330: gives the byte range of each such claim; empty when there is none.
pub(crate) fn unbacked(
    own: &str,
    kept: &str,
    question: &str,
    state: &str,
    calls: &[ToolCallRecord],
) -> Vec<Range<usize>> {
    // #13309: a successful read backs the reply, as a Slack call backs a Slack claim.
    // #13773: a computation reads nothing.
    if calls
        .iter()
        .any(|c| c.ok && !is_acting_class(&c.name) && !reads_nothing(&c.name))
    {
        return Vec::new();
    }
    // #13309: the window's format note and naming request are not the owner's data.
    let question = blank_not_counts(owner_turns::owner_question(question));
    if owner_data(&question) {
        return Vec::new();
    }
    let mut stated: HashSet<u64> = NUMBER
        .find_iter(&question)
        .filter_map(|m| value(m.as_str()))
        .collect();
    // #13309: a count the state block gave the model this turn is stated, not looked up.
    stated.extend(state_numbers(state));
    // #13773: a minute value the turn computed is stated, not looked up.
    stated.extend(computed_minutes(calls));
    let text = blank_not_counts(own);
    // #13309: fail closed — a sentence that cannot be read is a claim.
    let mut claims: Vec<Range<usize>> = sentences(&text)
        .filter(|range| {
            text.get(range.clone())
                .is_none_or(|s| !HEDGE.is_match(s) && (MATCH.is_match(s) || counts(s, &stated)))
        })
        .collect();
    if bare_count(&blank_not_counts(kept), &question, &stated) {
        claims.push(0..kept.len());
    }
    claims
}

/// The counts the saved-state block `state` states: each section's item
/// count (#13309).
///
/// Why: "You have 3 commitments remaining" restates the block the system
/// prompt carried this turn ([`super::state_block::render`]). Only a count
/// the block states is backed; a due date, a digit in an item's text, a key
/// or a handle is no count.
/// What: for each run of `- ` item lines, how many items it holds, where
/// `- … and N more` adds N. Empty for a turn with no block.
/// Test: `super::tests::unbacked_claim_cases_tests::a_count_the_state_block_states_passes_with_no_call`,
/// `super::tests::unbacked_claim_cases_tests::a_number_inside_a_state_item_is_not_a_stated_count`.
fn state_numbers(state: &str) -> HashSet<u64> {
    // #13309: section item counts only; no other number in the block is backed.
    let mut out = HashSet::new();
    let mut items = 0;
    for line in state.lines().chain([""]) {
        match line.strip_prefix("- ") {
            Some(item) => {
                let more = item
                    .strip_prefix("… and ")
                    .and_then(|rest| rest.strip_suffix(" more"))
                    .and_then(|n| n.parse::<u64>().ok());
                items += more.unwrap_or(1);
            }
            // #13309: a header or the end closes a section; its item count is stated.
            None => {
                out.extend((items > 0).then_some(items));
                items = 0;
            }
        }
    }
    out
}

/// The minutes the turn's `time_overlap` calls computed.
///
/// Why: #13773 — the call reads nothing, yet the reply must be able to quote
/// the minutes it returned.
/// What: every `duration_minutes` and `overlap_minutes` of the candidate and
/// the bookings in a successful call's result. A failed call, an unreadable
/// result or another tool adds nothing. The number alone is compared: the
/// reply's words and unit are not read.
/// Test: `super::tests::reads_nothing_tests::computed_minutes_back_the_same_number_and_nothing_else`.
fn computed_minutes(calls: &[ToolCallRecord]) -> HashSet<u64> {
    calls
        .iter()
        .filter(|c| c.ok && c.name == TIME_OVERLAP_TOOL_NAME)
        .filter_map(|c| serde_json::from_str::<Value>(&c.text).ok())
        .flat_map(|report| {
            let bookings = report["bookings"].as_array().cloned().unwrap_or_default();
            std::iter::once(report["candidate"].clone()).chain(bookings)
        })
        .flat_map(|i| {
            [
                i["duration_minutes"].as_u64(),
                i["overlap_minutes"].as_u64(),
            ]
        })
        .flatten()
        .collect()
}

/// Whether sentence `s` holds a count claim whose number the question did
/// not state; a number that does not parse counts as unstated.
fn counts(s: &str, stated: &HashSet<u64>) -> bool {
    let unstated = |n: &str| value(n).is_none_or(|v| !stated.contains(&v));
    let after = COUNT_AFTER
        .captures_iter(s)
        .any(|c| c.name("n").is_some_and(|n| unstated(n.as_str())));
    let before = COUNT_BEFORE.captures_iter(s).any(|c| {
        // #13309: "2 hours left" is a duration, not a looked-up count.
        let unit = c
            .name("mid")
            .is_some_and(|m| m.as_str().split_whitespace().any(|w| UNIT.is_match(w)));
        !unit && c.name("n").is_some_and(|n| unstated(n.as_str()))
    });
    after || before
}

/// Whether the whole of `kept` is a bare count answering a how-many question
/// about a looked-up thing, its number not one the question stated.
fn bare_count(kept: &str, question: &str, stated: &HashSet<u64>) -> bool {
    if !lookup_count_question(question) {
        return false;
    }
    BARE_COUNT
        .captures(kept.trim())
        .and_then(|c| c.name("n"))
        .is_some_and(|n| value(n.as_str()).is_none_or(|v| !stated.contains(&v)))
}

/// Whether `question` asks how many of a looked-up thing, not of a unit.
fn lookup_count_question(question: &str) -> bool {
    LOOKUP_COUNT_Q
        .captures(question)
        .and_then(|c| c.name("obj"))
        .is_some_and(|obj| !UNIT.is_match(obj.as_str()))
}

/// Whether the owner's `question` carries the data a reply could count or
/// match: arithmetic, a line break, or three or more commas.
/// Why: #13309 — "9 + 8 − 4" or a pasted list is the owner's data, so a
/// count or match worked out from it needs no tool.
fn owner_data(question: &str) -> bool {
    ARITHMETIC.is_match(question)
        || question.trim().contains('\n')
        || question.matches(',').count() >= 3
}

/// `text` with every [`NOT_COUNTS`] span blanked, byte for byte.
fn blank_not_counts(text: &str) -> String {
    let mut out = text.to_string();
    for m in NOT_COUNTS.find_iter(text) {
        out.replace_range(m.range(), &" ".repeat(m.len()));
    }
    out
}

/// The value of a [`NUM`] token, digits or a number word.
fn value(token: &str) -> Option<u64> {
    if let Ok(n) = token.parse::<u64>() {
        return Some(n);
    }
    let n = match token.to_ascii_lowercase().as_str() {
        "zero" => 0,
        "two" => 2,
        "three" => 3,
        "four" => 4,
        "five" => 5,
        "six" => 6,
        "seven" => 7,
        "eight" => 8,
        "nine" => 9,
        "ten" => 10,
        "eleven" => 11,
        "twelve" => 12,
        "thirteen" => 13,
        "fourteen" => 14,
        "fifteen" => 15,
        "sixteen" => 16,
        "seventeen" => 17,
        "eighteen" => 18,
        "nineteen" => 19,
        "twenty" => 20,
        "thirty" => 30,
        "forty" => 40,
        "fifty" => 50,
        "hundred" => 100,
        _ => return None,
    };
    Some(n)
}
