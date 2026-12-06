//! Handoff claims settled against the approvals ledger (#12832).
//!
//! Why: in the writing acceptance run the assistant replied "I handed off your request
//! to the Architect" when the approvals ledger held only `proposed` records,
//! and once when no proposal was made at all. A proposal is not a handoff:
//! nothing leaves until the owner runs `ta approve <assistant> <key> --yes`.
//! What: [`guard`] finds each sentence in which the assistant reports its
//! own completed handoff ([`claims`]): by grammar, not by a list of hedge
//! words. The subject is `I` or `we` with only auxiliaries before
//! `handed … off|over`, or the sentence is a present-perfect passive ("has
//! been handed off") whose subject is not a negator. Code spans, fenced
//! blocks and quotations are not the assistant's own words and are skipped.
//! The claim stands only when a done record
//! exists: a `decided` line with outcome `dispatched` for every key this
//! turn proposed; with no proposal this turn, for a key the answer names, or
//! for any key when it names none. A `ta approve` command in the answer
//! ([`approve_commands`]) must name this assistant and a key this turn
//! proposed or the ledger holds; live mistral-small3.2 wrote one with an
//! invented key and no proposal. A sentence saying a request awaits approval
//! or that the assistant proposed it ([`pending_claims`]; the second kind
//! only in an answer that carries an approval sentence or a command) stands
//! only when this turn proposed or the ledger holds a proposal with no
//! decision and the answer carries no false command. The first false span is
//! replaced by [`PENDING_SENTENCE`] (this turn proposed),
//! [`UNCONFIRMED_SENTENCE`] (a handoff claim, and ledger lines were skipped)
//! or [`NOTHING_SENT_SENTENCE`]; the others are removed. Every key this turn
//! proposed that is not done gets its approve line appended when the answer
//! lacks it. An answer with no claim, no command and no proposal is
//! returned byte for byte. A ledger that cannot be read counts as holding no
//! proposal and no done record.
//! Test: `super::tests::writing_tests` (the handoff cases),
//! `super::tests::writing_unit_tests::claims_skip_hedged_and_negated_sentences`,
//! `super::tests::writing_unit_tests::approve_commands_are_found_with_their_sentences`,
//! `super::tests::writing_unit_tests::pending_claims_skip_hedged_sentences`.

use std::collections::HashSet;
use std::ops::Range;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

use super::live_state::{ToolCallRecord, backed, fenced};
use super::propose_handoff::PROPOSE_HANDOFF_TOOL_NAME;
use super::writing::append_note;
use crate::assistants::AssistantHome;
use crate::handoff::approvals::{APPROVAL_RECORD_VERSION, ApprovalRecord, Approvals, Decision};

/// Replaces a false claim or command sentence when this turn only proposed.
pub const PENDING_SENTENCE: &str =
    "I proposed this handoff; it is awaiting your approval, and nothing has been handed off yet.";

/// Replaces a false claim or command sentence when this turn proposed nothing.
pub const NOTHING_SENT_SENTENCE: &str =
    "Nothing has been handed off, and no handoff was proposed in this turn.";

/// Replaces a handoff claim when this turn proposed nothing and the ledger
/// held lines that could not be read, one of which may be its record.
pub const UNCONFIRMED_SENTENCE: &str = "No handoff was proposed in this turn, and the approvals \
     ledger could not confirm that anything was handed off.";

/// The assistant's own completed act: subject `I` or `we`, then only
/// auxiliaries or adverbs, then `handed … off|over`. A negation, a modal or
/// a future cannot sit between subject and verb, so "I have not handed it
/// off" and "we will hand it off" never match; a lead-in clause, with or
/// without a comma, does not matter.
static FIRST_PERSON_HANDED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(?:(?-i:I)|we)(?:['’]ve)?\s+(?:(?:have|had|just|already|now|also|successfully)\s+)*handed(?:-off\b|(?:\s+[^\s.!?,;:]+){0,5}?\s+(?:off|over)\b)",
    )
    .expect("static regex")
});

/// A present-perfect passive report: "your request has been handed off".
/// A story's past tense ("had been handed over") does not match.
static PERFECT_PASSIVE_HANDED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:\b(?:has|have)|['’]s)\s+(?:(?:now|already|just)\s+)?been\s+handed(?:\s+[^\s.!?,;:]+){0,5}?\s+(?:off|over)\b",
    )
    .expect("static regex")
});

/// A request reported as awaiting approval now: a present-tense lead
/// (`is`, `are`, `'s`, `remains`, `now`, `still`, `and`) right before it,
/// so "it will be awaiting your approval" does not match.
static AWAITING_APPROVAL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:\b(?:is|are|remains|now|still|and)|['’]s)\s+(?:(?:now|still)\s+)?(?:awaiting|pending)\s+(?:your\s+|the\s+owner['’]s\s+)?approval\b",
    )
    .expect("static regex")
});

/// The assistant saying it proposed something.
static FIRST_PERSON_PROPOSED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(?:(?-i:I)|we)(?:['’]ve)?\s+(?:(?:have|had|just|already|now|also)\s+)*proposed\b",
    )
    .expect("static regex")
});

/// English's closed class of negators.
static NEGATION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:not|no|nothing|none|never|nobody)\b|n['’]t\b").expect("static regex")
});

/// A `ta approve <instance> <key>` command, with its two words; a word may
/// open with a quote (live: `ta approve 'write a script …' --yes`).
static APPROVE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"\bta approve\s+['"]?([^\s`'"]+)(?:['"]?\s+['"]?([^\s`'"]+))?"#)
        .expect("static regex")
});

/// One proposal this turn made.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Proposed {
    key: String,
    approve: String,
}

/// The successful `propose_handoff` calls of the turn.
fn proposed(calls: &[ToolCallRecord]) -> Vec<Proposed> {
    calls
        .iter()
        .filter(|c| c.ok && c.name == PROPOSE_HANDOFF_TOOL_NAME)
        .filter_map(|c| {
            let body: Value = serde_json::from_str(&c.text).ok()?;
            Some(Proposed {
                key: body["key"].as_str()?.to_string(),
                approve: body["approve_command"].as_str()?.to_string(),
            })
        })
        .collect()
}

/// The sentence around `m` in `answer`: from after the previous `.`, `!`,
/// `?` or line break through the next `.`, `!` or `?`, or to the line end.
/// A closing quote or bracket right after a `.`, `!` or `?` belongs to the
/// sentence it ends (live: `"… my website." The task is …`); leading space
/// is skipped.
fn sentence(answer: &str, m: Range<usize>) -> Range<usize> {
    let closers = |s: &str| s.len() - s.trim_start_matches(['"', '\'', '”', '’', ')', ']']).len();
    let start = answer[..m.start]
        .rfind(['.', '!', '?', '\n'])
        .map_or(0, |i| i + 1);
    let start = if answer[..start].ends_with('\n') {
        start
    } else {
        start + closers(&answer[start..m.start])
    };
    let start = start + (answer[start..].len() - answer[start..].trim_start().len());
    let end = answer[m.end..]
        .find(['.', '!', '?', '\n'])
        .map_or(answer.len(), |i| {
            let at = m.end + i;
            if answer[at..].starts_with('\n') {
                at
            } else {
                at + 1 + closers(&answer[at + 1..])
            }
        });
    start..end
}

/// `spans` sorted, with overlapping ones merged.
fn merged(mut spans: Vec<Range<usize>>) -> Vec<Range<usize>> {
    spans.sort_by_key(|s| s.start);
    let mut out: Vec<Range<usize>> = Vec::new();
    for span in spans {
        match out.last_mut() {
            Some(last) if span.start <= last.end => last.end = last.end.max(span.end),
            _ => out.push(span),
        }
    }
    out
}

/// The sentence spans of `answer` claiming the assistant handed work off.
///
/// What: a [`FIRST_PERSON_HANDED`] match whose own words hold no
/// [`NEGATION`], or a [`PERFECT_PASSIVE_HANDED`] match whose subject is not
/// negated ([`subject_negated`]); either outside [`hidden`] text. The span
/// is the match's sentence. Overlapping spans are merged.
/// Test: `super::tests::writing_unit_tests::claims_skip_hedged_and_negated_sentences`,
/// `super::tests::writing_tests::ordinary_prose_is_never_rewritten`,
/// `super::tests::writing_tests::a_first_person_claim_is_corrected_whatever_clause_leads_it`.
pub fn claims(answer: &str) -> Vec<Range<usize>> {
    let mut out = found(&FIRST_PERSON_HANDED, answer, |m| {
        !NEGATION.is_match(&answer[m])
    });
    out.extend(found(&PERFECT_PASSIVE_HANDED, answer, |m| {
        !subject_negated(answer, m.start)
    }));
    merged(out)
}

/// The sentence spans of `answer` saying a request awaits approval
/// ([`AWAITING_APPROVAL`], subject not negated) or that the assistant
/// proposed something ([`FIRST_PERSON_PROPOSED`]), outside [`hidden`] text.
/// [`guard`] counts the second kind only in an answer about approval.
/// Test: `super::tests::writing_unit_tests::pending_claims_skip_hedged_sentences`.
pub fn pending_claims(answer: &str) -> Vec<Range<usize>> {
    let mut out = approval_claims(answer);
    out.extend(found(&FIRST_PERSON_PROPOSED, answer, |m| {
        !NEGATION.is_match(&answer[m])
    }));
    merged(out)
}

/// The sentence spans of `answer` saying a request awaits approval.
fn approval_claims(answer: &str) -> Vec<Range<usize>> {
    found(&AWAITING_APPROVAL, answer, |m| {
        !subject_negated(answer, m.start)
    })
}

/// The sentences of `answer` holding a match of `re` that starts outside
/// [`hidden`] text and that `keep` accepts.
fn found(re: &Regex, answer: &str, keep: impl Fn(Range<usize>) -> bool) -> Vec<Range<usize>> {
    let hidden = hidden(answer);
    let spans = re
        .find_iter(answer)
        .filter(|m| !hidden.iter().any(|h| h.contains(&m.start())))
        .filter(|m| keep(m.range()))
        .map(|m| sentence(answer, m.range()))
        .collect();
    merged(spans)
}

/// Whether one of the two words before `at`, in its sentence, is a
/// [`NEGATION`] ("Nothing has been handed off", "No request is awaiting …").
fn subject_negated(answer: &str, at: usize) -> bool {
    let start = answer[..at]
        .rfind(['.', '!', '?', '\n'])
        .map_or(0, |i| i + 1);
    answer[start..at]
        .split_whitespace()
        .rev()
        .take(2)
        .any(|w| NEGATION.is_match(w))
}

/// The text that is not the assistant's own statement: fenced code blocks,
/// inline code spans, and `"…"` or `“…”` quotations, each paired within a
/// line. An unpaired backtick or quote hides nothing.
/// Test: `super::tests::writing_tests::ordinary_prose_is_never_rewritten`.
fn hidden(answer: &str) -> Vec<Range<usize>> {
    let mut out = fenced(answer);
    let mut at = 0;
    for line in answer.split_inclusive('\n') {
        for (open, close) in [('`', '`'), ('"', '"'), ('“', '”')] {
            let mut from: Option<usize> = None;
            for (i, c) in line.char_indices() {
                match from {
                    None if c == open => from = Some(i),
                    Some(s) if c == close => {
                        out.push(at + s..at + i + c.len_utf8());
                        from = None;
                    }
                    _ => {}
                }
            }
        }
        at += line.len();
    }
    out
}

/// The span a command at `m` occupies in `answer`.
///
/// What: a command that opens its line (after spaces, backticks or `$ `)
/// takes the whole line, or the whole fenced block the line sits in, and a
/// lead-in sentence ending in `:` just before it. Any
/// other command takes its sentence, extended through the closing backtick
/// of an inline code span and a `.` right after it, so a quoted argument
/// holding a `.` is never cut.
fn command_span(answer: &str, m: Range<usize>) -> Range<usize> {
    let line_start = answer[..m.start].rfind('\n').map_or(0, |i| i + 1);
    let line_end = answer[m.end..]
        .find('\n')
        .map_or(answer.len(), |i| m.end + i);
    let lead = answer[line_start..m.start].trim_start_matches([' ', '\t', '`', '$']);
    if lead.is_empty() {
        let fences: Vec<usize> = answer
            .match_indices("```")
            .map(|(i, _)| i)
            .filter(|&i| i == 0 || answer[..i].ends_with('\n'))
            .collect();
        let open = fences.iter().rposition(|&i| i < line_start);
        let block = match open
            .filter(|o| o % 2 == 0)
            .and_then(|o| Some((o, *fences.get(o + 1)?)))
        {
            Some((o, close)) => {
                fences[o]
                    ..answer[close..]
                        .find('\n')
                        .map_or(answer.len(), |i| close + i)
            }
            None => line_start..line_end,
        };
        // A lead-in sentence ending in `:` belongs to the command it opens.
        let before = answer[..block.start].trim_end();
        let start = if before.ends_with(':') {
            sentence(answer, before.len() - 1..before.len()).start
        } else {
            block.start
        };
        return start..block.end;
    }
    let mut span = sentence(answer, m.clone());
    let ticks = answer[line_start..m.start].matches('`').count();
    if ticks % 2 == 1
        && let Some(i) = answer[m.end..line_end].find('`')
    {
        let mut end = m.end + i + 1;
        if answer[end..].starts_with(['.', '!', '?']) {
            end += 1;
        }
        span.end = span.end.max(end);
    }
    span
}

/// Each `ta approve` command in `answer`: its instance and key words (empty
/// when missing, trailing punctuation trimmed) and its span
/// ([`command_span`]).
/// Test: `super::tests::writing_unit_tests::approve_commands_are_found_with_their_sentences`.
pub fn approve_commands(answer: &str) -> Vec<(String, String, Range<usize>)> {
    APPROVE
        .captures_iter(answer)
        .filter_map(|c| {
            let all = c.get(0)?;
            let word = |i| {
                c.get(i).map_or(String::new(), |m| {
                    let end = ['.', ',', ';', ':', ')', ']', '!', '?'];
                    m.as_str().trim_end_matches(end).to_string()
                })
            };
            Some((word(1), word(2), command_span(answer, all.range())))
        })
        .collect()
}

/// What the approvals ledger holds.
#[derive(Debug, Default)]
struct Ledger {
    /// Every key with a `proposed` record.
    proposed: HashSet<String>,
    /// Keys whose latest decision is `dispatched`.
    done: HashSet<String>,
    /// Every key with a `decided` record.
    decided: HashSet<String>,
    /// #12832: lines that did not parse or carry another schema version.
    skipped: usize,
}

impl Ledger {
    /// Whether a proposal still awaits its decision.
    fn undecided(&self) -> bool {
        self.proposed.iter().any(|k| !self.decided.contains(k))
    }
}

/// The approvals ledger of `home`; `None` when it cannot be read.
///
/// What: reads `stores/approvals.jsonl` without its lock, so a running
/// `ta approve` never blocks an ask; a missing file is empty. A line that
/// does not parse, or carries a schema version other than
/// [`APPROVAL_RECORD_VERSION`], is skipped and counted, and the count (never
/// the content) is logged as a warning: a skipped line can hide a record.
/// Test: `super::tests::writing_tests::a_garbled_ledger_line_is_counted_and_never_denies_a_handoff`.
fn ledger(home: &AssistantHome) -> Option<Ledger> {
    let path = Approvals::path_for(home);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(Ledger::default()),
        Err(e) => {
            tracing::warn!(error = %e, "ask: approvals ledger unreadable; no handoff counts as proposed or done");
            return None;
        }
    };
    let mut out = Ledger::default();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        match serde_json::from_str(line) {
            Ok(ApprovalRecord::Proposed { v, key, .. }) if v == APPROVAL_RECORD_VERSION => {
                out.proposed.insert(key);
            }
            Ok(ApprovalRecord::Decided { v, key, result, .. }) if v == APPROVAL_RECORD_VERSION => {
                out.decided.insert(key.clone());
                if matches!(result, Decision::Dispatched { .. }) {
                    out.done.insert(key);
                } else {
                    out.done.remove(&key);
                }
            }
            Ok(_) | Err(_) => out.skipped += 1,
        }
    }
    if out.skipped > 0 {
        tracing::warn!(
            skipped = out.skipped,
            "ask: approvals ledger lines skipped (garbled or unknown schema); a handoff they hold cannot be confirmed",
        );
    }
    Some(out)
}

/// The answer with its handoff claims settled against the ledger.
///
/// Why: #12832 criterion 6 — a reply says "handed off" only when a done
/// record exists, and a proposal's reply gives its real `ta approve` line.
/// What: see the module docs; `calls` are this turn's tool calls.
/// Test: `super::tests::writing_tests::a_proposed_only_handoff_is_not_reported_as_handed_off`,
/// `super::tests::writing_tests::a_claim_with_no_proposal_is_replaced`,
/// `super::tests::writing_tests::a_dispatched_handoff_keeps_its_claim`,
/// `super::tests::writing_tests::an_unreadable_ledger_never_confirms_a_handoff`,
/// `super::tests::writing_tests::an_invented_approve_command_is_replaced`,
/// `super::tests::writing_tests::a_compliant_handoff_reply_is_kept_byte_for_byte`,
/// `super::tests::writing_tests::ordinary_prose_is_never_rewritten`,
/// `super::tests::writing_tests::a_first_person_claim_is_corrected_whatever_clause_leads_it`,
/// `super::tests::writing_tests::a_garbled_ledger_line_is_counted_and_never_denies_a_handoff`.
pub fn guard(answer: &str, calls: &[ToolCallRecord], home: &AssistantHome) -> String {
    let proposals = proposed(calls);
    let spans = claims(answer);
    let commands = approve_commands(answer);
    // #12832: "I proposed" is a handoff statement only in an answer about
    // approval; "I proposed a toast" is not.
    let about_approval = !commands.is_empty() || !approval_claims(answer).is_empty();
    let pendings = if about_approval {
        pending_claims(answer)
    } else {
        Vec::new()
    };
    if spans.is_empty() && pendings.is_empty() && commands.is_empty() && proposals.is_empty() {
        return answer.to_string();
    }
    let ledger = ledger(home).unwrap_or_default();
    let lower = answer.to_lowercase();
    let pending: Vec<&Proposed> = proposals
        .iter()
        .filter(|p| !ledger.done.contains(&p.key))
        .collect();
    let claim_true = if proposals.is_empty() {
        let done = &ledger.done;
        done.iter().any(|k| backed(k, &lower)) || (!done.is_empty() && !has_key_shape(&lower))
    } else {
        pending.is_empty()
    };
    let instance = home.id().to_string();
    let real = |key: &str| proposals.iter().any(|p| p.key == key) || ledger.proposed.contains(key);
    let mut wrong: Vec<Range<usize>> = commands
        .into_iter()
        .filter(|(who, key, _)| *who != instance || !real(key))
        .map(|(_, _, span)| span)
        .collect();
    let invented = wrong.len();
    if !claim_true {
        wrong.extend(spans.iter().cloned());
    }
    // #12832: "proposed" stands only when a proposal awaits a decision, and
    // never beside an invented command, which names the proposal it means.
    let pending_true = !proposals.is_empty() || (invented == 0 && ledger.undecided());
    if !pending_true {
        wrong.extend(pendings.iter().cloned());
    }
    let wrong = merged(wrong);
    let mut out = answer.to_string();
    if !wrong.is_empty() {
        let sentence = if !proposals.is_empty() {
            PENDING_SENTENCE
        } else if ledger.skipped > 0 && !claim_true && !spans.is_empty() {
            // #12832: a skipped line may be the record; never deny it.
            UNCONFIRMED_SENTENCE
        } else {
            NOTHING_SENT_SENTENCE
        };
        // The first false span says what is true; the others are removed.
        for (i, span) in wrong.iter().enumerate().rev() {
            if i == 0 {
                out.replace_range(span.clone(), sentence);
            } else {
                let gone = removal(&out, span.clone());
                out.replace_range(gone, "");
            }
        }
        tracing::warn!(
            claims = spans.len(),
            pending_claims = pendings.len(),
            invented_commands = invented,
            proposed = proposals.len(),
            "ask: the answer claimed a handoff or approve command the ledger does not hold; corrected",
        );
    }
    for p in pending {
        if !out.contains(&p.approve) {
            let note = format!(
                "This request is proposed and awaiting your approval: review it with \
                 `{0}`, then send it with `{0} --yes`.",
                p.approve
            );
            append_note(&mut out, &note);
        }
    }
    out
}

/// `span` widened so removing it leaves no stray space or blank line: the
/// spaces after it, the spaces before it when it ends a line, and a line
/// it empties together with one blank line around it.
fn removal(text: &str, span: Range<usize>) -> Range<usize> {
    let blank = |c: char| c == ' ' || c == '\t';
    let mut end =
        span.end + (text[span.end..].len() - text[span.end..].trim_start_matches(blank).len());
    let mut start = span.start;
    let ends_line = end == text.len() || text[end..].starts_with('\n');
    if ends_line {
        start = text[..start].trim_end_matches(blank).len();
    }
    let starts_line = start == 0 || text[..start].ends_with('\n');
    if ends_line && starts_line {
        if text[end..].starts_with('\n') {
            end += 1;
        }
        if text[end..].starts_with('\n') && text[..start].ends_with("\n\n") {
            end += 1;
        }
    }
    start..end
}

/// Whether the lower-cased answer names something shaped like a ledger key.
fn has_key_shape(lower: &str) -> bool {
    static KEY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b")
            .expect("static regex")
    });
    KEY.is_match(lower)
}
