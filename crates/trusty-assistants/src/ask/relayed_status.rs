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
//!   words are the words before the first relay phrase and the capitalised
//!   words right after a `to` (or `to the`) that follows it, less [`SKIP`]
//!   words. Its names are those of its words written capitalised with three
//!   or more letters, less [`GENERIC`] words (`Budget memo forwarded to
//!   Dana`: words budget, memo, dana; names budget, dana).
//! - An answer clause is split at `;`, `,`, `|`, line ends, ` and `, ` but `
//!   and a `.`, `!` or `?` before a space or the end. Only a clause with no relay phrase, no protected
//!   text ([`protected`]), no [`BREAKS`] word before its status and exactly
//!   one status ([`status_pattern`]) is read. Its subject is the words before
//!   the status; its object is the words after it up to the clause end and
//!   any trailing `(…)` citation; both less [`SKIP`] words.
//! - The clause is tied to a relay line when every subject and object word
//!   is a word of that one line and at least one is a name of it. So `The Q3
//!   budget review is done` is not tied to `Budget memo forwarded`, and
//!   `Facilities has not started the second request` is not tied to
//!   `Facilities room-booking request relayed`. A tied clause is left alone
//!   when a successful tool result has a clause naming one of the line's
//!   names with the same status (negation and kind).
//! - A tied clause with no object has its status, and any `yet`, replaced by
//!   [`RELAYED`] (`are` for `are`/`were`/`have`, [`RELAYED_PLURAL`]; no verb
//!   for a bare `not started`, [`RELAYED_BARE`]): `Facilities has not been
//!   started.` becomes `Facilities is reported only as relayed (requested and
//!   passed on) in a source read for this ask.` A tied clause with an object
//!   becomes `<subject>: a source read for this ask reports <object> only as
//!   relayed (requested and passed on)`. A trailing citation is kept.
//! - Each rewrite holds a relay phrase in every clause, so checking a checked
//!   answer changes nothing.
//!
//! What it cannot catch: a status without an auxiliary (`Facilities
//! started the booking`, a table cell `| Facilities | Done |`); a subject or
//! object in other words than the source (`the building office`, `the
//! booking requests` for `request`); a relay the source states in other
//! words (`sent to Facilities`); a status after a [`BREAKS`] word (`you said
//! that Facilities has not started`); a clause with two statuses; an object
//! followed by more than a `(…)` citation (`has not started per log.md`).
//! Each is left alone.
//!
//! Test: `super::tests::relayed_status_tests` — the whole module.

use std::ops::Range;
use std::sync::OnceLock;

use regex::Regex;

use super::coverage_totals::protected;
use super::live_state::ToolCallRecord;

/// The phrases that report a task as relayed.
pub const RELAY: &str = r"(?i)\b(?:relayed|passed[ \t]+(?:on|along)|forwarded)\b";

/// What a rewritten singular status says instead.
// #12881: says only what the engine knows, a relay in a source read.
pub const RELAYED: &str =
    "is reported only as relayed (requested and passed on) in a source read for this ask";

/// What a rewritten plural status (`are`, `were`, `have`) says instead.
pub const RELAYED_PLURAL: &str =
    "are reported only as relayed (requested and passed on) in a source read for this ask";

/// What a rewritten bare status (`not started`) says instead.
pub const RELAYED_BARE: &str =
    "reported only as relayed (requested and passed on) in a source read for this ask";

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

/// Words a subject or object may carry that name nothing: articles,
/// possessives, prepositions, auxiliaries, team words and fillers.
pub const SKIP: &[&str] = &[
    "a",
    "all",
    "an",
    "are",
    "at",
    "be",
    "been",
    "being",
    "by",
    "department",
    "desk",
    "either",
    "far",
    "for",
    "from",
    "group",
    "had",
    "has",
    "have",
    "her",
    "his",
    "in",
    "is",
    "its",
    "my",
    "now",
    "of",
    "office",
    "on",
    "our",
    "so",
    "staff",
    "still",
    "team",
    "the",
    "their",
    "these",
    "this",
    "those",
    "to",
    "was",
    "were",
    "with",
    "yet",
    "your",
];

/// One relay line: its words and its names, lower-cased.
struct RelayLine {
    words: Vec<String>,
    names: Vec<String>,
}

/// `answer` with each status of a relayed task no source states rewritten
/// as relayed; unchanged when there is none.
///
/// Why: the one call site, in the ask engine after `coverage_totals`, so a
/// plain ask and a thread ask both get it before any log write.
/// What: applies the module rule; logs one line when it rewrites, never the
/// answer text.
/// Test: `super::tests::relayed_status_tests::a_relayed_task_reported_as_not_started_is_reported_as_relayed`,
/// `super::tests::relayed_status_tests::each_form_is_kept_or_rewritten_by_the_rule`,
/// `super::tests::relayed_status_tests::each_status_form_reads_as_a_sentence`,
/// `super::tests::relayed_status_tests::a_status_about_something_else_is_kept`,
/// `super::tests::relayed_status_tests::a_checked_answer_is_unchanged_by_a_second_check`.
pub fn checked(answer: &str, calls: &[ToolCallRecord]) -> String {
    let ok: Vec<&str> = calls
        .iter()
        .filter(|c| c.ok)
        .map(|c| c.text.as_str())
        .collect();
    let lines = relay_lines(&ok);
    if lines.is_empty() {
        return answer.to_string();
    }
    let shield = protected(answer);
    let mut out = String::with_capacity(answer.len() + 128);
    let mut at = 0;
    for clause in answer_clauses(answer) {
        let shielded = shield
            .iter()
            .any(|s| s.start < clause.end && clause.start < s.end);
        let text = &answer[clause.clone()];
        if shielded || relay_pattern().is_match(text) {
            continue;
        }
        let Some(edit) = rewrite(text, &lines, &ok) else {
            continue;
        };
        out.push_str(&answer[at..clause.start + edit.range.start]);
        out.push_str(&edit.with);
        at = clause.start + edit.range.end;
    }
    if at == 0 {
        return answer.to_string();
    }
    out.push_str(&answer[at..]);
    tracing::warn!("ask: a status for a task the sources report as relayed was replaced");
    out
}

/// One rewrite inside a clause: the byte range it replaces and the text.
struct Edit {
    range: Range<usize>,
    with: String,
}

/// The rewrite of one answer clause by the module rule; `None` leaves it.
fn rewrite(text: &str, lines: &[RelayLine], ok: &[&str]) -> Option<Edit> {
    let mut statuses = status_pattern().find_iter(text);
    let status = statuses.next()?;
    if statuses.next().is_some() {
        return None;
    }
    let prefix = &text[..status.start()];
    if lower_words(prefix).any(|w| BREAKS.contains(&w.as_str())) {
        return None;
    }
    let rest = &text[status.end()..];
    let core = &rest[..citation_start(rest)];
    let subject = named_words(prefix);
    let object = named_words(core);
    let all: Vec<String> = subject.iter().chain(&object).cloned().collect();
    if subject.is_empty() {
        return None;
    }
    let line = lines.iter().find(|l| {
        all.iter().all(|w| l.words.contains(w)) && all.iter().any(|w| l.names.contains(w))
    })?;
    if line.names.iter().any(|n| stated(ok, n, status.as_str())) {
        return None;
    }
    let core_end = status.end() + core.trim_end().len();
    if object.is_empty() {
        let aux = status
            .as_str()
            .split_whitespace()
            .next()
            .unwrap_or_default();
        let with = match aux.to_lowercase().as_str() {
            "are" | "were" | "have" | "aren't" | "weren't" | "haven't" => RELAYED_PLURAL,
            "not" => RELAYED_BARE,
            _ => RELAYED,
        };
        return Some(Edit {
            range: status.start()..core_end,
            with: with.to_string(),
        });
    }
    // #12881: with an object, the object is what the source reports as relayed.
    let subject_end = prefix.trim_end().len();
    Some(Edit {
        range: subject_end..core_end,
        with: format!(
            ": a source read for this ask reports {} only as relayed (requested and passed on)",
            core.trim()
        ),
    })
}

/// The start of a trailing run of `(…)` citations in `rest`, or its end.
fn citation_start(rest: &str) -> usize {
    static TAIL: OnceLock<Regex> = OnceLock::new();
    let tail = TAIL.get_or_init(|| {
        Regex::new(r"(?:\s*\([^()]*\))*\s*$").expect("citation pattern is a valid static regex")
    });
    tail.find(rest).map_or(rest.len(), |m| m.start())
}

/// The lower-cased words of `text`, split at anything but letters and
/// digits; a possessive `'s` splits off as `s`, which is dropped.
fn lower_words(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty() && *w != "s")
        .map(str::to_lowercase)
}

/// [`lower_words`] less [`SKIP`] words.
fn named_words(text: &str) -> Vec<String> {
    lower_words(text)
        .filter(|w| !SKIP.contains(&w.as_str()))
        .collect()
}

/// The names of every relay line in `texts`, lower-cased.
/// Test: `super::tests::relayed_status_tests::each_form_is_kept_or_rewritten_by_the_rule`,
/// `super::tests::relayed_status_tests::a_status_about_something_else_is_kept`.
pub fn relayed_subjects(texts: &[&str]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for name in relay_lines(texts).into_iter().flat_map(|l| l.names) {
        if !out.contains(&name) {
            out.push(name);
        }
    }
    out
}

/// Every relay line of `texts` with at least one name.
fn relay_lines(texts: &[&str]) -> Vec<RelayLine> {
    static CAPITAL: OnceLock<Regex> = OnceLock::new();
    let capital = CAPITAL.get_or_init(|| {
        Regex::new(r"\b[A-Z][A-Za-z-]{2,}\b").expect("capital pattern is a valid static regex")
    });
    let mut out = Vec::new();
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
                let rest = rest.strip_prefix("the ").unwrap_or(rest);
                rest.split_whitespace()
                    .take_while(|w| capital.is_match(w))
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .unwrap_or_default();
        let before = &clause[..relay.start()];
        let words: Vec<String> = named_words(before)
            .into_iter()
            .chain(named_words(&to))
            .collect();
        let names: Vec<String> = capital
            .find_iter(before)
            .chain(capital.find_iter(&to))
            .flat_map(|m| lower_words(m.as_str()).collect::<Vec<_>>())
            .filter(|w| w.len() >= 3 && !GENERIC.contains(&w.as_str()) && words.contains(w))
            .collect();
        if !names.is_empty() {
            out.push(RelayLine { words, names });
        }
    }
    out
}

/// Whether a clause of some `texts` names `name` with the same status as
/// `status` (same negation and kind).
fn stated(texts: &[&str], name: &str, status: &str) -> bool {
    let want = status_key(status);
    texts.iter().any(|t| {
        answer_clauses(t).into_iter().any(|c| {
            let clause = &t[c];
            lower_words(clause).any(|w| w == name)
                && status_pattern()
                    .find_iter(clause)
                    .any(|m| status_key(m.as_str()) == want)
        })
    })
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
/// punctuation, `|`, line ends, ` and ` and ` but `. A `.`, `!` or `?`
/// ends a clause only before a space or the end, so `(log.md)` stays whole.
fn answer_clauses(text: &str) -> Vec<Range<usize>> {
    static SPLIT: OnceLock<Regex> = OnceLock::new();
    // #12881: a citation's `.` is no clause end, so `(log.md)` reads as a citation.
    let split = SPLIT.get_or_init(|| {
        Regex::new(r"(?i)[.!?](?:\s|$)|[;,|\n]| and | but ")
            .expect("clause pattern is a valid static regex")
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

/// A status phrase: the whole auxiliary chain (`has not been`) or a bare
/// `not`, then started, done or in progress.
/// Test: `super::tests::relayed_status_tests::each_status_form_reads_as_a_sentence`.
pub fn status_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    // #12881: `has been`/`has not been` is one status, so no auxiliary is left behind.
    PATTERN.get_or_init(|| {
        Regex::new(concat!(
            r"(?i)\b(?:",
            r"(?:(?:has|have|had)(?:n't|n’t|\s+not)?(?:\s+yet)?\s+been",
            r"|(?:is|was|are|were)(?:n't|n’t|\s+not)?(?:\s+yet)?)\s+",
            r"(?:started|begun|done|completed|complete|finished|in\s+progress|underway|under\s+way)",
            r"|(?:has|have|had)(?:n't|n’t|\s+not)?(?:\s+yet)?\s+(?:started|begun|finished|completed|done)",
            r"|not\s+(?:yet\s+)?(?:started|begun|done|completed|complete|finished)",
            r")\b"
        ))
        .expect("status pattern is a valid static regex")
    })
}
