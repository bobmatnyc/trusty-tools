//! Relayed status: a task a source reports as relayed is reported as
//! relayed, never as started, done or not started (#12881).
//!
//! Why: a catch-up source showed a Facilities request only as relayed
//! (requested, passed on), and a local model answered that Facilities "has
//! not started". Rewriting the model's status words in place left debris
//! (`... the room-booking request yet only as relayed`) and spread the relay
//! to clauses no source names (`... and the catering`). So the status of a
//! relayed task comes only from the source, never from the model's words.
//!
//! What, the whole rule:
//! - A relay line is a clause of a successful tool result (split at `.`,
//!   `;`, `:`, `!`, `?`, `|` and line ends) holding a relay phrase
//!   ([`RELAY`]) with no negation ([`NEGATED`]) just before it. Its actor is the capitalised words after a `to` (or `to
//!   the`) that follows the phrase, else the leading capitalised words before
//!   it; a word of three or more letters, not a [`GENERIC`] word. Its task is
//!   the rest of the words before the phrase, less a leading article and a
//!   trailing auxiliary. A clause with no actor is no relay line.
//! - An answer sentence (split at `.`, `!` or `?` before a space or the line
//!   end, and at line ends; a list bullet stays with its line) names a relay
//!   line when, with `(…)` citations removed, it holds a task word of the
//!   line and either the actor or no capitalised name besides task words;
//!   or it holds the actor and no word a source ties to the actor besides
//!   the task (`ties`).
//! - A sentence naming a relay line and holding a status word ([`STATUS`])
//!   is dropped whole; the rest of that sentence is not restated. A line left
//!   empty by a drop goes too. Any other sentence is kept byte for byte, and
//!   so is text inside fenced code, inline code, a `>` quote line or a quote.
//! - For each relay line any sentence names, one line built from the source
//!   (`source_line`) is appended after a blank line, unless the answer
//!   already holds it. It ends `; no later status reported` only when no
//!   source clause naming the actor and the task states a status.
//! - The appended line holds no status word, so checking a checked answer
//!   changes nothing.
//!
//! What it cannot catch: a relay the source states in other words (`sent to
//! Facilities`); a task the answer names in other words (`the reservation`);
//! a status in other words (`Facilities has booked it`). Each is left alone.
//! A sentence naming a relayed task and another task in one status is dropped
//! whole, so the other task's status is left unstated.
//!
//! Test: `super::tests::relayed_status_tests` — the whole module.

use std::ops::Range;
use std::sync::OnceLock;

use regex::Regex;

use super::coverage_totals::protected;
use super::live_state::ToolCallRecord;

/// The phrases that report a task as relayed.
pub const RELAY: &str = r"(?i)\b(?:relayed|passed[ \t]+(?:on|along)|forwarded)\b";

/// A negation ending at most two words before a relay phrase: `not been
/// forwarded`, `never passed on`, `hasn't been relayed`, `yet to be
/// forwarded`, `without`. Matched against the clause text before the phrase.
pub const NEGATED: &str = concat!(
    r"(?i)(?:\b(?:not|never|without|cannot)|n['’]t|\byet[ \t]+to)",
    r"(?:[ \t]+[\w'’-]+){0,2}[ \t]*$"
);

/// The words that state a task's status: started, done, not started and
/// their equivalents (`not started` holds `started`, so no negation entry).
pub const STATUS: &str = concat!(
    r"(?i)\b(?:started|begun|began|finished|completed|complete|done|underway",
    r"|under[ \t]+way|in[ \t]+progress)\b"
);

/// What the appended line says of a relayed task.
pub const RELAYED: &str = "relayed (requested and passed on)";

/// The appended line's tail when no source states a later status.
pub const NO_LATER: &str = "no later status reported";

/// Capitalised words that name no task or team.
pub const GENERIC: &[&str] = &[
    "item", "message", "reply", "request", "requests", "status", "task", "tasks", "the", "this",
    "that", "update", "they", "you",
];

/// Words that name nothing: articles, possessives, prepositions,
/// auxiliaries and their `n't` stems, negations, team words and fillers.
pub const SKIP: &[&str] = &[
    "a",
    "all",
    "an",
    "and",
    "are",
    "aren",
    "at",
    "be",
    "been",
    "being",
    "but",
    "by",
    "department",
    "desk",
    "either",
    "far",
    "for",
    "from",
    "group",
    "had",
    "hadn",
    "has",
    "hasn",
    "have",
    "haven",
    "her",
    "his",
    "in",
    "is",
    "isn",
    "it",
    "its",
    "my",
    "no",
    "not",
    "now",
    "of",
    "office",
    "on",
    "or",
    "our",
    "so",
    "staff",
    "still",
    "t",
    "team",
    "the",
    "their",
    "these",
    "this",
    "those",
    "to",
    "was",
    "wasn",
    "were",
    "weren",
    "with",
    "yet",
    "your",
];

/// The single words of [`STATUS`], left out of a sentence's other words.
const STATUS_WORDS: &[&str] = &[
    "started",
    "begun",
    "began",
    "finished",
    "completed",
    "complete",
    "done",
    "underway",
    "under",
    "way",
    "progress",
];

/// Leading words of a task that name nothing.
const TASK_LEAD: &[&str] = &[
    "a", "an", "the", "this", "that", "our", "your", "my", "their",
];

/// Trailing words of a task that name nothing.
const TASK_TAIL: &[&str] = &[
    "was", "were", "is", "are", "has", "have", "had", "been", "being", "be", "just", "now",
];

/// One relay line: the source's actor and task, and their lower-cased words.
struct RelayLine {
    actor: String,
    task: String,
    actor_words: Vec<String>,
    task_words: Vec<String>,
}

/// One clause of a successful tool result: its lower-cased words and
/// whether it holds a status word.
struct SourceClause {
    words: Vec<String>,
    status: bool,
}

/// What [`edit_line`] reads: the relay lines, the source clauses and the
/// protected spans of the answer.
struct Ctx {
    lines: Vec<RelayLine>,
    clauses: Vec<SourceClause>,
    shield: Vec<Range<usize>>,
}

/// `answer` with every sentence that states a status for a task a source
/// reports as relayed dropped, and one source-built line per relayed task
/// it names appended; unchanged when it names none.
///
/// Why: the one call site, in the ask engine after `coverage_totals`, so a
/// plain ask and a thread ask both get it before any log write.
/// What: applies the module rule; logs one line when it drops a sentence,
/// never the answer text.
/// Test: `super::tests::relayed_status_tests::h1_a_not_started_status_for_a_relayed_task_is_dropped_whole`,
/// `super::tests::relayed_status_tests::h1_a_done_status_with_a_preposition_is_dropped_whole`,
/// `super::tests::relayed_status_tests::h2_a_second_task_in_the_dropped_sentence_is_left_unstated`,
/// `super::tests::relayed_status_tests::a_relayed_task_named_twice_gets_one_source_line`,
/// `super::tests::relayed_status_tests::a_sentence_naming_no_relayed_task_is_kept`.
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
    let ctx = Ctx {
        clauses: source_clauses(&ok),
        shield: protected(answer),
        lines,
    };
    let mut named = vec![false; ctx.lines.len()];
    let mut dropped = false;
    let mut skip_blank = false;
    let mut out = String::with_capacity(answer.len() + 128);
    let mut base = 0;
    for line in answer.split_inclusive('\n') {
        let edited = edit_line(line, base, &ctx, &mut named);
        base += line.len();
        if skip_blank && line.trim().is_empty() {
            skip_blank = false;
            continue;
        }
        skip_blank = false;
        match edited {
            None => out.push_str(line),
            Some(kept) => {
                dropped = true;
                if kept.is_empty() {
                    // #12881: a removed line leaves no doubled blank line.
                    skip_blank = out.is_empty() || out.ends_with("\n\n");
                } else {
                    out.push_str(&kept);
                }
            }
        }
    }
    let body = out.trim_end();
    let mut added: Vec<String> = Vec::new();
    for (line, _) in ctx.lines.iter().zip(&named).filter(|(_, n)| **n) {
        let text = source_line(line, &ctx.clauses);
        if !body.contains(&text) && !added.contains(&text) {
            added.push(text);
        }
    }
    if !dropped && added.is_empty() {
        return answer.to_string();
    }
    if dropped {
        tracing::warn!("ask: a status for a task the sources report as relayed was dropped");
    }
    match (body.is_empty(), added.is_empty()) {
        (_, true) => body.to_string(),
        (true, false) => added.join("\n"),
        // #13237: before a closing thread-name line.
        (false, false) => super::writing::with_note(body, &added.join("\n")),
    }
}

/// `line` (starting at byte `base` of the answer) less each sentence that
/// names a relay line and states a status; `None` when none is dropped, an
/// empty string when nothing but a bullet is left. Marks in `named` each
/// relay line a sentence names.
fn edit_line(line: &str, base: usize, ctx: &Ctx, named: &mut [bool]) -> Option<String> {
    let body_end = line.trim_end_matches(['\n', '\r']).len();
    let body = &line[..body_end];
    let lead = lead_pattern().find(body).map_or(0, |m| m.end());
    let mut kept = String::new();
    let mut any = false;
    for s in sentences(&body[lead..]) {
        let (start, end) = (lead + s.start, lead + s.end);
        let text = &body[start..end];
        if overlaps(&ctx.shield, base + start..base + end) {
            kept.push_str(text);
            continue;
        }
        let bare = strip_citations(text);
        let tied = ties(&bare, ctx);
        for &i in &tied {
            named[i] = true;
        }
        // #12881: the whole sentence goes; no clause of it is restated.
        if !tied.is_empty() && status_pattern().is_match(&bare) {
            any = true;
            continue;
        }
        kept.push_str(text);
    }
    if !any {
        return None;
    }
    let kept = kept.trim_end();
    if kept.trim().is_empty() {
        return Some(String::new());
    }
    Some(format!("{}{kept}{}", &body[..lead], &line[body_end..]))
}

/// The indexes of the relay lines `sentence` names, by the module rule.
/// Test: `super::tests::relayed_status_tests::a_sentence_naming_no_relayed_task_is_kept`.
fn ties(sentence: &str, ctx: &Ctx) -> Vec<usize> {
    let words: Vec<String> = lower_words(sentence).collect();
    let names: Vec<String> = capital_pattern()
        .find_iter(sentence)
        .flat_map(|m| lower_words(m.as_str()).collect::<Vec<_>>())
        .filter(|w| !GENERIC.contains(&w.as_str()))
        .collect();
    let mut out = Vec::new();
    for (i, line) in ctx.lines.iter().enumerate() {
        let actor = names_actor(&words, line);
        let task = line.task_words.iter().any(|t| words.contains(t));
        let tied = if actor && task {
            true
        } else if actor {
            // #12881: a word a source ties to this actor names another task.
            !words.iter().any(|w| {
                !line.actor_words.contains(w) && !ignored(w) && paired(&ctx.clauses, line, w)
            })
        } else {
            task && names.iter().all(|n| line.task_words.contains(n))
        };
        if tied {
            out.push(i);
        }
    }
    out
}

/// The line built from the source for one relay line: `<actor>: <task> -
/// relayed (requested and passed on); no later status reported.`
/// Test: `super::tests::relayed_status_tests::h1_a_not_started_status_for_a_relayed_task_is_dropped_whole`.
fn source_line(line: &RelayLine, clauses: &[SourceClause]) -> String {
    // #12881: a later status is one a clause naming the actor and task states.
    let later = clauses.iter().any(|c| {
        c.status
            && names_actor(&c.words, line)
            && (line.task_words.is_empty() || line.task_words.iter().any(|t| c.words.contains(t)))
    });
    let head = if line.task.is_empty() {
        format!("{}: {RELAYED}", line.actor)
    } else {
        format!("{}: {} - {RELAYED}", line.actor, line.task)
    };
    if later {
        format!("{head}.")
    } else {
        format!("{head}; {NO_LATER}.")
    }
}

/// Every relay line of `texts` with an actor, each actor and task once; a
/// clause whose relay phrase is negated ([`NEGATED`]) is no relay line.
/// Test: `super::tests::relayed_status_tests::a_negated_relay_in_the_source_keeps_the_status_sentence`.
fn relay_lines(texts: &[&str]) -> Vec<RelayLine> {
    let mut out: Vec<RelayLine> = Vec::new();
    for clause in texts.iter().flat_map(|t| t.split(CLAUSE_ENDS)) {
        let Some(relay) = relay_pattern().find(clause) else {
            continue;
        };
        // #12881: "has not been forwarded to X" reports no relay.
        if negated_pattern().is_match(&clause[..relay.start()]) {
            continue;
        }
        let before: Vec<&str> = clause[..relay.start()].split_whitespace().collect();
        let after = clause[relay.end()..].trim_start();
        let to: Vec<&str> = after
            .strip_prefix("to ")
            .map(|rest| {
                let rest = rest.strip_prefix("the ").unwrap_or(rest);
                rest.split_whitespace()
                    .map(trim_word)
                    .take_while(|w| is_name(w))
                    .collect()
            })
            .unwrap_or_default();
        let (actor, task) = if to.is_empty() {
            let lead = before.iter().take_while(|w| is_name(trim_word(w))).count();
            let actor: Vec<&str> = before[..lead].iter().copied().map(trim_word).collect();
            (actor, &before[lead..])
        } else {
            (to, before.as_slice())
        };
        if actor.is_empty() {
            continue;
        }
        let actor = actor.join(" ");
        let task = trim_task(task);
        let actor_words: Vec<String> = lower_words(&actor).collect();
        let task_words: Vec<String> = lower_words(&task)
            .filter(|w| !SKIP.contains(&w.as_str()) && !GENERIC.contains(&w.as_str()))
            .collect();
        let line = RelayLine {
            actor,
            task,
            actor_words,
            task_words,
        };
        let same = |l: &RelayLine| {
            l.actor.eq_ignore_ascii_case(&line.actor) && l.task.eq_ignore_ascii_case(&line.task)
        };
        if !out.iter().any(same) {
            out.push(line);
        }
    }
    out
}

/// The task words of a relay line, less a leading article and a trailing
/// auxiliary, joined by single spaces.
fn trim_task(words: &[&str]) -> String {
    let lower = |w: &&str| w.to_lowercase();
    let mut words = words;
    while let Some((first, rest)) = words.split_first() {
        if !TASK_LEAD.contains(&lower(first).as_str()) {
            break;
        }
        words = rest;
    }
    while let Some((last, rest)) = words.split_last() {
        if !TASK_TAIL.contains(&lower(last).as_str()) {
            break;
        }
        words = rest;
    }
    words.join(" ")
}

/// Every clause of `texts`, split at [`CLAUSE_ENDS`].
fn source_clauses(texts: &[&str]) -> Vec<SourceClause> {
    texts
        .iter()
        .flat_map(|t| t.split(CLAUSE_ENDS))
        .map(|c| SourceClause {
            words: lower_words(c).collect(),
            status: status_pattern().is_match(c),
        })
        .collect()
}

/// Where a tool result's clause ends.
const CLAUSE_ENDS: [char; 7] = ['.', ';', ':', '!', '?', '|', '\n'];

/// Whether `words` hold every word of `line`'s actor.
fn names_actor(words: &[String], line: &RelayLine) -> bool {
    line.actor_words.iter().all(|a| words.contains(a))
}

/// Whether a source clause naming `line`'s actor holds `w`.
fn paired(clauses: &[SourceClause], line: &RelayLine, w: &str) -> bool {
    clauses
        .iter()
        .any(|c| c.words.iter().any(|x| x == w) && names_actor(&c.words, line))
}

/// Whether `spans` overlap `r`.
fn overlaps(spans: &[Range<usize>], r: Range<usize>) -> bool {
    spans.iter().any(|p| p.start < r.end && r.start < p.end)
}

/// Whether `w` is a word a sentence holds besides a task: a [`SKIP`],
/// [`GENERIC`] or [`STATUS_WORDS`] word.
fn ignored(w: &str) -> bool {
    SKIP.contains(&w) || GENERIC.contains(&w) || STATUS_WORDS.contains(&w)
}

/// Whether `w` is a name: capitalised, three or more letters, not generic.
fn is_name(w: &str) -> bool {
    w.chars().next().is_some_and(char::is_uppercase)
        && w.chars().filter(|c| c.is_alphabetic()).count() >= 3
        && !GENERIC.contains(&w.to_lowercase().as_str())
}

/// `w` less leading and trailing punctuation, a hyphen inside kept.
fn trim_word(w: &str) -> &str {
    w.trim_matches(|c: char| !c.is_alphanumeric())
}

/// The lower-cased words of `text`, split at anything but letters and
/// digits; a possessive `'s` splits off as `s`, which is dropped.
fn lower_words(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty() && *w != "s")
        .map(str::to_lowercase)
}

/// `text` with every `(…)` citation removed.
fn strip_citations(text: &str) -> String {
    static PAREN: OnceLock<Regex> = OnceLock::new();
    let paren = PAREN.get_or_init(|| {
        Regex::new(r"\([^()]*\)").expect("citation pattern is a valid static regex")
    });
    paren.replace_all(text, " ").into_owned()
}

/// The byte ranges of `text`'s sentences: each ends after a `.`, `!` or `?`
/// run and the spaces after it, so `(log.md)` stays whole.
fn sentences(text: &str) -> Vec<Range<usize>> {
    static END: OnceLock<Regex> = OnceLock::new();
    let end = END.get_or_init(|| {
        Regex::new(r"[.!?]+(?:[ \t]+|$)").expect("sentence end is a valid static regex")
    });
    let mut out = Vec::new();
    let mut at = 0;
    for m in end.find_iter(text) {
        out.push(at..m.end());
        at = m.end();
    }
    if at < text.len() {
        out.push(at..text.len());
    }
    out
}

/// A list bullet or number at a line start, with the space after it.
fn lead_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| {
        Regex::new(r"^[ \t]*(?:[-*+]|\d+[.)])[ \t]+")
            .expect("bullet pattern is a valid static regex")
    })
}

/// A capitalised word of three or more letters.
fn capital_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| {
        Regex::new(r"\b[A-Z][A-Za-z-]{2,}\b").expect("capital pattern is a valid static regex")
    })
}

/// A relay phrase ([`RELAY`]).
fn relay_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| Regex::new(RELAY).expect("relay pattern is a valid static regex"))
}

/// A negation before a relay phrase ([`NEGATED`]).
fn negated_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| Regex::new(NEGATED).expect("negation pattern is a valid static regex"))
}

/// A status word ([`STATUS`]).
fn status_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| Regex::new(STATUS).expect("status pattern is a valid static regex"))
}
