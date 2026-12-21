//! The reply check against the computed time facts (#13994 criterion 2).
//!
//! Why: the `## Computed time facts` block only asks the model to use the
//! computed figures. A reply stating another arrival time, margin or verdict
//! reached the owner as the model wrote it.
//! What: [`checked`] recomputes the turn's fact the way the fact block does
//! ([`super::turn_fact`]) and, for an arrival fact, corrects every
//! contradicting claim: a wrong arrival time or margin is rewritten in place
//! from the computed values, and a sentence with a wrong late or not-late
//! verdict is replaced by the computed sentence. A corrected reply ends with
//! one line of the computed figures. A reply that agrees, or states no time
//! figure, is returned unchanged.
//! Test: `super::super::tests::time_math::an_opposing_reply_is_corrected_from_the_computed_facts`,
//! `super::super::tests::time_math::an_agreeing_reply_passes_unchanged`.

use std::ops::Range;
use std::sync::LazyLock;

use regex::Regex;

use super::{Arrival, AskKind, AskOrigin, Fact, clock, meridian, owner_turns, turn_fact};

/// A clock time as a reply writes it: `11:17`, `3:08 pm`.
const CLOCK: &str = r"\b[0-9]{1,2}:[0-9]{2}(?:\s*[ap]m\b)?";

/// A duration: `5 minutes`, `6-minute`, `2 hours`, `1 hour 5 minutes`.
const AMOUNT: &str = r"[0-9]{1,4}\s*-?\s*(?:hours?|hrs?)(?:\s*(?:and\s*)?[0-9]{1,2}\s*-?\s*(?:minutes?|mins?))?|[0-9]{1,4}\s*-?\s*(?:minutes?|mins?)";

/// A clock time anywhere.
static CLOCK_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&format!("(?i){CLOCK}")).expect("the clock pattern compiles"));

/// An arrival claim: an arrival word, filler words only, then a clock time.
static ARRIVE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"(?i)\b(?:arriv(?:e|es|ing|al)|eta|get(?:ting)? there|be there|reach(?:es|ing)? (?:it|there))\b(?:\s*(?::|-|\b(?:time|is|was|would be|will be|of|at|by|around|about|roughly|approximately|there|then)\b))*\s*(?P<t>{CLOCK})"
    ))
    .expect("the arrival claim pattern compiles")
});

/// A margin claim: `5 minutes late`, `6 minutes to spare`, `late by 5 minutes`.
static MARGIN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"(?i)\b(?P<by>late|early|ahead) by (?P<a1>{AMOUNT})\b|\b(?P<a2>{AMOUNT})\s+(?P<dir>late|behind|early|ahead|to spare|spare|of (?:buffer|margin|slack|spare time)|buffer|margin)\b"
    ))
    .expect("the margin claim pattern compiles")
});

/// A late verdict about the owner: `you'll be late`, `you won't make it`.
static SAYS_LATE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\byou(?:['’]ll| will|['’]re| are)(?: going to| gonna)?(?: still| probably| likely)?(?: be)?(?: running)? late\b|\byou(?: won['’]t| will not| can['’]t| cannot| can not)(?: quite)? make it\b")
        .expect("the late verdict pattern compiles")
});

/// A not-late verdict about the owner: `you'll make it`, `you won't be late`.
static SAYS_ON_TIME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\byou(?:['’]ll| will| should| can|['’]re going to| are going to)(?: still| easily| comfortably)? make it\b|\byou(?:['’]ll| will)(?: still)? be (?:on time|early)\b|\byou(?:['’]re| are) (?:on time|early)\b|\byou(?: won['’]t| will not| shouldn['’]t| should not)(?: be)? late\b")
        .expect("the on-time verdict pattern compiles")
});

/// Where a clause starts: punctuation or a joining word.
static CLAUSE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)[.?!;,:\n]|\b(?:but|so|and|because|while|then)\b")
        .expect("the clause pattern compiles")
});

/// A clause about something other than the owner's own arrival.
static OTHER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:train|shuttle|bus|flight|plane|ferry|subway|tram|taxi|driver|leav\w*|left|depart\w*|delay\w*|due|instead)\b")
        .expect("the other-subject pattern compiles")
});

/// A duration's minutes: each number before an `h` counts 60, before an `m` 1.
fn minutes_in(amount: &str) -> Option<i64> {
    static PART: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)([0-9]+)\s*-?\s*([hm])").expect("the duration part pattern compiles")
    });
    let mut total = 0i64;
    for c in PART.captures_iter(amount) {
        let n = c[1].parse::<i64>().ok()?;
        total += if c[2].eq_ignore_ascii_case("h") {
            n * 60
        } else {
            n
        };
    }
    Some(total)
}

/// Whether two clock texts name the same time; a side without am/pm matches
/// either half of the day. An unparsable side matches nothing.
fn same_clock(a: &str, b: &str) -> bool {
    let (Some(x), Some(y)) = (clock(a), clock(b)) else {
        return false;
    };
    let gap = x.signed_duration_since(y).num_minutes();
    gap == 0 || ((!meridian(a) || !meridian(b)) && gap.rem_euclid(720) == 0)
}

/// Whether the clause holding `at` is about a train, a delay or the
/// departure rather than the owner's arrival.
fn about_other(reply: &str, at: usize) -> bool {
    let from = CLAUSE.find_iter(&reply[..at]).last().map_or(0, |m| m.end());
    OTHER.is_match(&reply[from..at])
}

/// Whether the verdict at `at` restates the owner's question ("if you'll be late").
fn asked_back(reply: &str, at: usize) -> bool {
    reply[..at]
        .split_whitespace()
        .next_back()
        .is_some_and(|w| w.eq_ignore_ascii_case("if") || w.eq_ignore_ascii_case("whether"))
}

/// The sentence holding `range`, without its closing punctuation and
/// leading space.
fn sentence_of(reply: &str, range: &Range<usize>) -> Range<usize> {
    let ends = ['.', '?', '!', '\n'];
    let start = reply[..range.start].rfind(ends).map_or(0, |i| i + 1);
    let start = start + (reply[start..].len() - reply[start..].trim_start().len());
    let end = reply[range.end..]
        .find(ends)
        .map_or(reply.len(), |i| range.end + i);
    start..end
}

/// The computed arrival as one sentence, without closing punctuation.
fn computed_sentence(fact: &Arrival) -> String {
    let with = if fact.margin > 0 { "with " } else { "" };
    format!(
        "You will arrive at {}, {with}{}",
        fact.eta,
        fact.margin_text()
    )
}

/// The edits that correct `reply` from `fact`: each the byte range to
/// replace and its text. `asked` holds the question's clock times.
fn edits(reply: &str, fact: &Arrival, asked: &[&str]) -> Vec<(Range<usize>, String)> {
    let mut out = Vec::new();
    // A late or not-late verdict that the margin contradicts: the sentence goes.
    for (pattern, says_late) in [(&*SAYS_LATE, true), (&*SAYS_ON_TIME, false)] {
        for m in pattern.find_iter(reply) {
            if says_late != (fact.margin < 0) && !asked_back(reply, m.start()) {
                out.push((sentence_of(reply, &m.range()), computed_sentence(fact)));
            }
        }
    }
    // An arrival time that is neither the computed one nor one the owner gave.
    let eta = fact.eta.trim_end_matches(" the next day");
    for c in ARRIVE.captures_iter(reply) {
        let (Some(whole), Some(t)) = (c.get(0), c.name("t")) else {
            continue;
        };
        let claim = t.as_str();
        if clock(claim).is_none()
            || same_clock(claim, eta)
            || asked.iter().any(|q| same_clock(claim, q))
            || about_other(reply, whole.start())
        {
            continue;
        }
        out.push((t.range(), eta.to_owned()));
    }
    // A signed margin other than the computed one.
    for c in MARGIN.captures_iter(reply) {
        let Some(whole) = c.get(0) else { continue };
        let (amount, late) = match (c.name("by"), c.name("a1"), c.name("a2"), c.name("dir")) {
            (Some(by), Some(a), _, _) => (a, by.as_str().eq_ignore_ascii_case("late")),
            (_, _, Some(a), Some(dir)) => {
                let dir = dir.as_str().to_lowercase();
                (a, dir == "late" || dir == "behind")
            }
            _ => continue,
        };
        let Some(n) = minutes_in(amount.as_str()) else {
            continue;
        };
        let claimed = if late { -n } else { n };
        if claimed != fact.margin && !about_other(reply, whole.start()) {
            out.push((whole.range(), fact.margin_text()));
        }
    }
    out
}

/// `reply` with every claim that contradicts `fact` corrected, or `reply`
/// unchanged when none does. `question` is the owner's text.
fn corrected(reply: &str, fact: &Arrival, question: &str) -> String {
    let asked: Vec<&str> = CLOCK_RE.find_iter(question).map(|m| m.as_str()).collect();
    let mut fixes = edits(reply, fact, &asked);
    if fixes.is_empty() {
        return reply.to_owned();
    }
    // A replaced sentence wins over any figure edit inside it.
    fixes.sort_by_key(|(r, _)| (r.start, std::cmp::Reverse(r.end)));
    let mut out = String::with_capacity(reply.len() + 96);
    let mut at = 0;
    let mut applied = 0usize;
    for (range, text) in fixes {
        if range.start < at {
            continue;
        }
        out.push_str(&reply[at..range.start]);
        out.push_str(&text);
        at = range.end;
        applied += 1;
    }
    out.push_str(&reply[at..]);
    tracing::warn!(
        corrected = applied,
        "ask: reply time figures contradicted the computed facts and were corrected",
    );
    format!(
        "{}\n\nChecked against the computed times: arrival {}, {}.",
        out.trim_end(),
        fact.eta,
        fact.margin_text()
    )
}

/// The reply as the owner sees it, checked against the turn's computed
/// arrival fact.
///
/// Why: #13994 criterion 2 — the verdict, the margin and any draft ETA come
/// from one computed number, whatever the model wrote.
/// What: when [`super::turn_fact`] gives an arrival fact for `kind`,
/// `origin` and `question` (the same fact the system prompt carried), a
/// reply arrival time that is neither the computed time nor a time the owner
/// gave becomes the computed time; a margin with another sign or size
/// becomes the computed margin text; a sentence whose late or not-late
/// verdict the margin contradicts becomes the computed sentence; and the
/// reply then ends with the computed figures. Claims about a train, a delay
/// or the departure, and a verdict restated after "if" or "whether", are
/// left alone. Any other turn, and an agreeing reply, is returned unchanged.
/// Test: `super::super::tests::time_math::an_opposing_reply_is_corrected_from_the_computed_facts`,
/// `super::super::tests::time_math::an_agreeing_reply_passes_unchanged`.
pub(crate) fn checked(
    reply: &str,
    kind: AskKind,
    origin: Option<AskOrigin>,
    question: &str,
) -> String {
    match turn_fact(kind, origin, question) {
        Some(Fact::Arrival(fact)) => corrected(reply, &fact, owner_turns::owner_part(question)),
        _ => reply.to_owned(),
    }
}
