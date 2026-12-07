//! Relayed status: a task a source reports as relayed is reported as
//! relayed, never as started, done or not started (#12881).
//!
//! Why: a catch-up source showed a Facilities request only as relayed
//! (requested, passed on), and a local model answered that Facilities "has
//! not started". The source says nothing about starting, so the engine
//! checks the status against what the ask read.
//!
//! What, the whole rule:
//! - A relay line is a clause of a successful tool result (split at `.`,
//!   `;`, `:`, `!`, `?`, `|` and line ends) holding a relay phrase
//!   ([`RELAY`]: `relayed`, `passed on`, `passed along`, `forwarded`). Its
//!   subjects are the capitalised words of three or more letters before the
//!   first relay phrase, and those right after a `to` that follows it
//!   (`relayed to Facilities`), minus [`GENERIC`] words.
//! - An answer clause is split at `.`, `;`, `,`, `!`, `?`, `|`, line ends,
//!   ` and ` and ` but `. A status is a phrase with an auxiliary or `not`
//!   ([`status_pattern`]): `has (not) started`, `is (not) done`, `not yet
//!   started`, `was completed`, `is in progress`. A status is rewritten only
//!   when its clause has no relay phrase, a subject appears as a whole word
//!   (any case) before the status with at most three words between, none of
//!   them a [`BREAKS`] word (`whether`, `asked`, …), and no successful tool
//!   result has a clause with that subject and the same status (negation and
//!   kind: started, done or in progress).
//! - A rewritten status becomes [`RELAYED`]; the rest of the answer is kept.
//!   Text in fenced code, inline code, a `>` quote or a `"…"` quote is never
//!   read. [`RELAYED`] holds a relay phrase, so checking a checked answer
//!   changes nothing.
//!
//! What it cannot catch: a status without an auxiliary (`Facilities
//! started the booking`, a table cell `| Facilities | Done |`); a subject
//! the answer names in other words (`the facilities team` is caught, `the
//! building office` is not); a relay the source states in other words
//! (`sent to Facilities`). Where the subject and the status are not tied
//! within one clause, the answer is left alone.
//!
//! Test: `super::tests::relayed_status_tests` — the whole module.

use std::ops::Range;
use std::sync::OnceLock;

use regex::Regex;

use super::coverage_totals::protected;
use super::live_state::ToolCallRecord;

/// The phrases that report a task as relayed.
pub const RELAY: &str = r"(?i)\b(?:relayed|passed[ \t]+(?:on|along)|forwarded)\b";

/// What a rewritten status says instead.
pub const RELAYED: &str =
    "is reported only as relayed (requested and passed on); the sources read give no later status";

/// Capitalised words that name no task or team.
pub const GENERIC: &[&str] = &[
    "item", "message", "reply", "request", "requests", "status", "task", "tasks", "the", "this",
    "that", "update", "they", "you",
];

/// Words that break the tie between a subject and a later status.
pub const BREAKS: &[&str] = &[
    "after", "asked", "asks", "because", "before", "if", "reported", "reports", "said", "says",
    "since", "that", "until", "when", "whether", "which", "while", "who",
];

/// `answer` with each status of a relayed task no source states replaced by
/// [`RELAYED`]; unchanged when there is none.
///
/// Why: the one call site, in the ask engine after `coverage_totals`, so a
/// plain ask and a thread ask both get it before any log write.
/// What: applies the module rule; logs one line when it rewrites, never the
/// answer text.
/// Test: `super::tests::relayed_status_tests::a_relayed_task_reported_as_not_started_is_reported_as_relayed`,
/// `super::tests::relayed_status_tests::each_form_is_kept_or_rewritten_by_the_rule`,
/// `super::tests::relayed_status_tests::a_checked_answer_is_unchanged_by_a_second_check`.
pub fn checked(answer: &str, calls: &[ToolCallRecord]) -> String {
    let ok: Vec<&str> = calls
        .iter()
        .filter(|c| c.ok)
        .map(|c| c.text.as_str())
        .collect();
    let subjects = relayed_subjects(&ok);
    if subjects.is_empty() {
        return answer.to_string();
    }
    let shield = protected(answer);
    let mut out = String::with_capacity(answer.len() + 128);
    let mut at = 0;
    for clause in answer_clauses(answer) {
        let text = &answer[clause.clone()];
        if relay_pattern().is_match(text) {
            continue;
        }
        for status in status_pattern().find_iter(text) {
            let span = clause.start + status.start()..clause.start + status.end();
            let shielded = shield
                .iter()
                .any(|s| s.start < span.end && span.start < s.end);
            let tied = subjects
                .iter()
                .filter(|s| tied_before(&text[..status.start()], s))
                .any(|s| !stated(&ok, s, status.as_str()));
            if shielded || !tied || span.start < at {
                continue;
            }
            out.push_str(&answer[at..span.start]);
            out.push_str(RELAYED);
            at = span.end;
        }
    }
    if at == 0 {
        return answer.to_string();
    }
    out.push_str(&answer[at..]);
    tracing::warn!("ask: a status for a task the sources report as relayed was replaced");
    out
}

/// The subjects of every relay line in `texts`, lower-cased.
/// Test: `super::tests::relayed_status_tests::each_form_is_kept_or_rewritten_by_the_rule`.
pub fn relayed_subjects(texts: &[&str]) -> Vec<String> {
    static CAPITAL: OnceLock<Regex> = OnceLock::new();
    let capital = CAPITAL.get_or_init(|| {
        Regex::new(r"\b[A-Z][A-Za-z-]{2,}\b").expect("capital pattern is a valid static regex")
    });
    let mut out: Vec<String> = Vec::new();
    for clause in texts
        .iter()
        .flat_map(|t| t.split(['.', ';', ':', '!', '?', '|', '\n']))
    {
        let Some(relay) = relay_pattern().find(clause) else {
            continue;
        };
        let after = clause[relay.end()..].trim_start();
        let to = after
            .strip_prefix("to ")
            .map(|rest| {
                rest.split_whitespace()
                    .take_while(|w| capital.is_match(w))
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .unwrap_or_default();
        let words = capital
            .find_iter(&clause[..relay.start()])
            .map(|m| m.as_str().to_string())
            .chain(capital.find_iter(&to).map(|m| m.as_str().to_string()));
        for word in words.map(|w| w.to_lowercase()) {
            if !GENERIC.contains(&word.as_str()) && !out.contains(&word) {
                out.push(word);
            }
        }
    }
    out
}

/// Whether `subject` is a whole word of `before` with at most three words,
/// none a [`BREAKS`] word, after its last use.
fn tied_before(before: &str, subject: &str) -> bool {
    // A possessive `'s` splits off as `s`, which is no word of its own.
    let words: Vec<String> = before
        .split(|c: char| !c.is_alphanumeric() && c != '-')
        .filter(|w| !w.is_empty() && *w != "s")
        .map(str::to_lowercase)
        .collect();
    let Some(last) = words.iter().rposition(|w| w == subject) else {
        return false;
    };
    let between = &words[last + 1..];
    between.len() <= 3 && between.iter().all(|w| !BREAKS.contains(&w.as_str()))
}

/// Whether a clause of some `texts` names `subject` with the same status as
/// `status` (same negation and kind).
fn stated(texts: &[&str], subject: &str, status: &str) -> bool {
    let want = status_key(status);
    texts.iter().any(|t| {
        answer_clauses(t).into_iter().any(|c| {
            let clause = &t[c];
            tied_anywhere(clause, subject)
                && status_pattern()
                    .find_iter(clause)
                    .any(|m| status_key(m.as_str()) == want)
        })
    })
}

/// Whether `subject` is a whole word of `clause`, any case.
fn tied_anywhere(clause: &str, subject: &str) -> bool {
    clause
        .split(|c: char| !c.is_alphanumeric() && c != '-')
        .any(|w| w.eq_ignore_ascii_case(subject))
}

/// A status phrase's negation and kind (`started`, `done`, `progress`).
fn status_key(status: &str) -> (bool, &'static str) {
    let lower = status.to_lowercase();
    let negated = lower.contains("not") || lower.contains("n't") || lower.contains("n’t");
    let kind = if lower.contains("start") || lower.contains("begun") {
        "started"
    } else if lower.contains("progress") || lower.contains("way") {
        "progress"
    } else {
        "done"
    };
    (negated, kind)
}

/// The byte ranges of `text`'s clauses: split at sentence and list
/// punctuation, `|`, line ends, ` and ` and ` but `.
fn answer_clauses(text: &str) -> Vec<Range<usize>> {
    static SPLIT: OnceLock<Regex> = OnceLock::new();
    let split = SPLIT.get_or_init(|| {
        Regex::new(r"(?i)[.;,!?|\n]| and | but ").expect("clause pattern is a valid static regex")
    });
    let mut out = Vec::new();
    let mut at = 0;
    for m in split.find_iter(text) {
        out.push(at..m.start());
        at = m.end();
    }
    out.push(at..text.len());
    out
}

/// A relay phrase ([`RELAY`]).
fn relay_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| Regex::new(RELAY).expect("relay pattern is a valid static regex"))
}

/// A status phrase: an auxiliary or `not`, then started, done or in progress.
/// Test: `super::tests::relayed_status_tests::each_form_is_kept_or_rewritten_by_the_rule`.
pub fn status_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| {
        Regex::new(concat!(
            r"(?i)\b(?:",
            r"(?:has|have|had)(?:n't|n’t|\s+not)?(?:\s+yet)?\s+(?:started|begun|finished|completed)",
            r"|(?:is|was|are|were|been)(?:n't|n’t|\s+not)?(?:\s+yet)?\s+",
            r"(?:started|begun|done|completed|complete|finished|in\s+progress|underway|under\s+way)",
            r"|not\s+(?:yet\s+)?(?:started|begun|done|completed|complete|finished)",
            r")\b"
        ))
        .expect("status pattern is a valid static regex")
    })
}
