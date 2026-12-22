//! The one time result of an ask turn and the values of its slots (#14017).
//!
//! Why: the gate, the final pass and the tool-argument guard must read one
//! result, so a reply, its drafts and its tool calls cannot disagree.
//! What: [`TurnTime::of`] builds the result from the owner's text
//! ([`super::turn_fact`]) and the turn's successful `arrival_time` calls
//! ([`recorded_arrival`]). It is a pure function of the question and the call
//! records, so each step rebuilds the same value and no state is threaded
//! through the turn. Two results that disagree, an unreadable call record or
//! an unclear fact make the turn [`Basis::Unclear`].
//! Test: `super::super::tests::time_math_gate` — the gate and guard tests.

use std::ops::Range;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

use super::super::config::AskKind;
use super::super::live_state::ToolCallRecord;
use super::super::owner_turns::AskOrigin;
use super::tool::{ARRIVAL_TIME_TOOL_NAME, computed};
use super::{Arrival, Fact, owner_text, turn_fact};

/// The arrival line slot: the engine's whole computed line.
pub(crate) const ARRIVAL: &str = "ARRIVAL";
/// The computed arrival time.
pub(crate) const ETA: &str = "ETA";
/// The computed margin in words.
pub(crate) const MARGIN: &str = "MARGIN";
/// The computed verdict: late, early or on time.
pub(crate) const VERDICT: &str = "VERDICT";
/// The engine's ETA sentence for a message.
pub(crate) const ARRIVAL_DRAFT: &str = "ARRIVAL_DRAFT";
/// The owner's stated appointment time; barred in drafts and tool arguments.
pub(crate) const APPOINTMENT: &str = "APPOINTMENT";
/// The owner's stated leave time; barred in drafts and tool arguments.
pub(crate) const LEAVE: &str = "LEAVE";

/// The reason a turn is unclear when two results disagree.
const CONFLICT: &str = "two arrival calculations in this turn disagree, or one could not be read";

/// The reason a turn is unclear when the owner asked about arrival with no facts.
const NO_FACTS: &str = "the departure time, the travel time or the appointment time is missing";

/// The reason a turn is unclear when the owner stated times the matcher could not read.
const UNREAD: &str = "the stated times and travel time could not be read as one trip";

/// The closed list of clock shapes: `H:MM`, `H.MM`, either with am/pm,
/// `H am/pm`, noon and midnight.
/// Test: `super::super::tests::time_math_gate::every_clock_shape_is_withheld`.
pub(crate) static CLOCK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(?:[01]?[0-9]|2[0-3])[:.][0-5][0-9](?:\s*[ap]\.?m\b|\b)|\b(?:1[0-2]|0?[1-9])\s*[ap]\.?m\b|\b(?:noon|midnight)\b",
    )
    .expect("the clock pattern compiles")
});

/// The clock shapes [`CLOCK`] cannot anchor; group `n` is the clock. #14017
/// (A7): a bare hour after a time word, `o'clock`, `half past`/`quarter to`,
/// word hours ("eleven fifteen") and the ISO `T` form.
static LOOSE_CLOCK: LazyLock<Regex> = LazyLock::new(|| {
    let hour = "(?:one|two|three|four|five|six|seven|eight|nine|ten|eleven|twelve)";
    let unit = "(?:one|two|three|four|five|six|seven|eight|nine)";
    let minutes = format!(
        "(?:oh[ -]?{unit}|ten|eleven|twelve|thirteen|fourteen|fifteen|sixteen|seventeen|\
         eighteen|nineteen|(?:twenty|thirty|forty|fifty)(?:[ -]{unit})?)"
    );
    Regex::new(&format!(
        r"(?i)\b(?:at|by|around|about|before|after|until|till)\s+([01]?[0-9]|2[0-3])\b|\b((?:[0-9]{{1,2}}|{hour})\s*o['’]?\s?clock)\b|\b((?:half|quarter)\s+(?:past|to)\s+(?:[0-9]{{1,2}}|{hour}))\b|\b({hour}\s+{minutes})\b|\b([0-9]{{4}}-[0-9]{{2}}-[0-9]{{2}}T[0-9]{{2}}:[0-9]{{2}}(?::[0-9]{{2}})?)"
    ))
    .expect("the loose clock pattern compiles")
});

/// A unit after a bare hour: "about 10 minutes" is a duration, not a clock.
static UNIT_AFTER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^[ -]*(?:minutes?|mins?|hours?|hrs?)\b").expect("the unit pattern compiles")
});

/// A travel duration in digits: `24 minutes`, `21-minute`, `2 hours`.
pub(crate) static DURATION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b[0-9]+[ -]*(?:minutes?|mins?|hours?|hrs?)\b")
        .expect("the duration pattern compiles")
});

/// The byte ranges of every clock in `text`, in order: each [`CLOCK`] match,
/// then each [`LOOSE_CLOCK`] clock that overlaps none of them.
/// Test: `super::super::tests::time_math_gate::every_loose_clock_shape_is_withheld`.
pub(crate) fn clock_spans(text: &str) -> Vec<Range<usize>> {
    let mut spans: Vec<Range<usize>> = CLOCK.find_iter(text).map(|m| m.range()).collect();
    for c in LOOSE_CLOCK.captures_iter(text) {
        let Some(m) = c.iter().skip(1).flatten().next() else {
            continue;
        };
        let apart = spans
            .iter()
            .all(|s| m.end() <= s.start || m.start() >= s.end);
        if apart && !UNIT_AFTER.is_match(&text[m.end()..]) {
            spans.push(m.range());
        }
    }
    spans.sort_by_key(|s| s.start);
    spans
}

/// The closed list of arrival words that make a turn without facts unclear.
static ARRIVAL_WORDS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b(arrive|arrives|arriving|arrival|eta|late|on time|make it|get there)\b")
        .expect("the arrival words pattern compiles")
});

/// #14017 (N3, N4): trip words that count only beside a stated clock and a
/// duration; alone they are ordinary words ("reach out", "get to the gym").
static TRIP_WORDS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b(be there|get in|get to|reach|reaching|be early|in time)\b")
        .expect("the trip words pattern compiles")
});

/// What a turn's time result is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Basis {
    /// One computed arrival.
    Arrival(Arrival),
    /// One computed clock shift or interval.
    Value(String),
    /// Nothing computed: why.
    Unclear(String),
}

/// The time result of one turn: none on a turn that is not about time.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct TurnTime {
    /// The result, or `None` when the gate does not apply.
    basis: Option<Basis>,
    /// Whether the turn is unclear only because the owner used an arrival
    /// word, with no fact matched and no tool called.
    words_only: bool,
}

impl TurnTime {
    /// The time result of the turn asking `question` with tool `calls`.
    ///
    /// Why: #14017 — every step of the turn reads one result.
    /// What: an everyday, non-event, non-plan ask only ([`owner_text`]). The
    /// owner's fact ([`turn_fact`]) and each successful `arrival_time` record
    /// ([`recorded_arrival`]) are compared: an unclear fact, a record that
    /// does not read back, a value fact beside a tool call or two arrivals
    /// with another ETA or margin give [`Basis::Unclear`]; so does a failed
    /// `arrival_time` call. With no fact and no call, an arrival word in the
    /// owner's text gives [`Basis::Unclear`]: words-only unless the text also
    /// states a clock and a duration, when a trip word ("be early") counts
    /// too. Otherwise the turn has no basis.
    /// Test: `super::super::tests::time_math_gate::an_ordinary_reach_or_get_to_turn_is_not_gated`,
    /// `super::super::tests::time_math_gate::be_early_or_in_time_with_stated_times_is_gated`.
    /// Test: `super::super::tests::time_math_gate::conflicting_arrival_tool_results_withhold_every_clock`,
    /// `super::super::tests::time_math_gate::late_question_with_no_facts_and_no_tool_call_withholds_every_clock`,
    /// `super::super::tests::time_math_gate::a_failed_arrival_call_makes_the_turn_unclear`,
    /// `super::super::tests::time_math_gate::unread_clocks_and_a_duration_are_unclear_not_words_only`.
    pub(crate) fn of(
        kind: AskKind,
        origin: Option<AskOrigin>,
        question: &str,
        calls: &[ToolCallRecord],
    ) -> Self {
        let Some(owner) = owner_text(kind, origin, question) else {
            return Self::default();
        };
        let mut arrivals = Vec::new();
        let mut unreadable = false;
        for call in calls.iter().filter(|c| c.name == ARRIVAL_TIME_TOOL_NAME) {
            // #14017 (A5): a failed call is unreadable, so the turn is unclear.
            let read = if call.ok {
                recorded_arrival(&call.text)
            } else {
                None
            };
            match read {
                Some(a) => arrivals.push(a),
                None => unreadable = true,
            }
        }
        let unclear = |why: &str| Some(Basis::Unclear(why.to_string()));
        let lower = owner.to_lowercase().replace('’', "'");
        let mut words_only = false;
        let basis = match turn_fact(kind, origin, question) {
            Some(Fact::Unclear(why)) => Some(Basis::Unclear(why)),
            Some(Fact::Value(v)) if arrivals.is_empty() && !unreadable => Some(Basis::Value(v)),
            Some(Fact::Value(_)) => unclear(CONFLICT),
            _ if unreadable => unclear(CONFLICT),
            Some(Fact::Arrival(a)) => agreed(a, &arrivals),
            None => match arrivals.split_first() {
                Some((first, rest)) => agreed(first.clone(), rest),
                None => {
                    // #14017 (A4, N3): stated clocks and a duration the
                    // matcher did not read are unclear, never words only.
                    let stated = !clock_spans(&lower).is_empty() && DURATION.is_match(&lower);
                    let arrival = ARRIVAL_WORDS.is_match(&lower);
                    if stated && (arrival || TRIP_WORDS.is_match(&lower)) {
                        unclear(UNREAD)
                    } else if arrival {
                        words_only = true;
                        unclear(NO_FACTS)
                    } else {
                        None
                    }
                }
            },
        };
        Self { basis, words_only }
    }

    /// The result, or `None` when the gate does not apply.
    pub(crate) fn basis(&self) -> Option<&Basis> {
        self.basis.as_ref()
    }

    /// Whether the gate applies to this turn.
    pub(crate) fn is_active(&self) -> bool {
        self.basis.is_some()
    }

    /// Whether the turn is unclear only through an arrival word.
    pub(crate) fn words_only(&self) -> bool {
        self.words_only
    }

    /// The engine's line for the result: the arrival, the value, or the
    /// question asking for the missing facts.
    /// Test: `super::super::tests::time_math::timing_only_case_a_renders_with_no_model_call`.
    pub(crate) fn engine_line(&self) -> Option<String> {
        Some(match self.basis.as_ref()? {
            Basis::Arrival(a) => format!("Computed arrival: {} ({}).", a.eta, a.margin_text()),
            Basis::Value(v) => format!("Computed result: {v}."),
            Basis::Unclear(why) => format!(
                "I did not compute an arrival time: {why}. Tell me the missing facts and I will \
                 compute it."
            ),
        })
    }

    /// The value of slot `name`, or `None` when this turn cannot fill it.
    /// `in_draft` bars the owner's own clocks ([`APPOINTMENT`], [`LEAVE`]):
    /// a draft or a tool argument carries only computed values (ruling 5).
    /// Test: `super::super::tests::time_math_gate::the_appointment_slot_keeps_the_stated_appointment_time`,
    /// `super::super::tests::time_math_gate::a_barred_slot_in_a_draft_is_withheld`.
    pub(crate) fn slot_value(&self, name: &str, in_draft: bool) -> Option<String> {
        if name == ARRIVAL {
            return self.engine_line();
        }
        let Some(Basis::Arrival(a)) = &self.basis else {
            return None;
        };
        match name {
            ETA => Some(a.eta.clone()),
            MARGIN => Some(a.margin_text()),
            VERDICT => Some(verdict_words(a).to_string()),
            ARRIVAL_DRAFT => Some(draft_sentence(a)),
            APPOINTMENT if !in_draft => Some(a.appointment.clone()),
            LEAVE if !in_draft => Some(a.leave.clone()),
            _ => None,
        }
    }

    /// The clock times this turn's calculation produced, normalized
    /// ([`normalized_clock`]): the ETA, or a value's clock.
    pub(crate) fn computed_clocks(&self) -> Vec<String> {
        match &self.basis {
            Some(Basis::Arrival(a)) => vec![normalized_clock(clock_part(&a.eta))],
            Some(Basis::Value(v)) => vec![normalized_clock(clock_part(v))],
            _ => Vec::new(),
        }
    }

    /// The clocks a slot of this turn can put in a reply line: the computed
    /// clocks, plus the owner's own clocks outside a draft.
    pub(crate) fn fillable_clocks(&self, in_draft: bool) -> Vec<String> {
        let mut out = self.computed_clocks();
        if let (Some(Basis::Arrival(a)), false) = (&self.basis, in_draft) {
            out.push(normalized_clock(&a.appointment));
            out.push(normalized_clock(&a.leave));
        }
        out
    }
}

/// `a` when every result in `others` has its ETA and margin; else unclear.
fn agreed(a: Arrival, others: &[Arrival]) -> Option<Basis> {
    if others
        .iter()
        .all(|o| o.eta == a.eta && o.margin == a.margin)
    {
        Some(Basis::Arrival(a))
    } else {
        Some(Basis::Unclear(CONFLICT.to_string()))
    }
}

/// `late`, `early` or `on time`.
fn verdict_words(a: &Arrival) -> &'static str {
    match a.margin.cmp(&0) {
        std::cmp::Ordering::Less => "late",
        std::cmp::Ordering::Equal => "on time",
        std::cmp::Ordering::Greater => "early",
    }
}

/// The engine's ETA sentence for a message: `My ETA is 11:17, 5 minutes late.`
/// Test: `super::super::tests::time_math::timing_only_draft_request_renders_the_draft_with_no_model_call`.
pub(crate) fn draft_sentence(a: &Arrival) -> String {
    format!("My ETA is {}, {}.", a.eta, a.margin_text())
}

/// The first clock in `text`, without a day note such as ` the next day`;
/// `text` itself when it holds none.
fn clock_part(text: &str) -> &str {
    CLOCK.find(text).map_or(text, |m| m.as_str())
}

/// `clock` compared form: lower case, `a.m.` as `am`, no white space, and
/// `.` between the hour and the minutes as `:`.
/// Test: `super::super::tests::time_math_gate::every_clock_shape_is_withheld`.
pub(crate) fn normalized_clock(clock: &str) -> String {
    clock
        .to_lowercase()
        .replace("a.m.", "am")
        .replace("p.m.", "pm")
        .replace("a.m", "am")
        .replace("p.m", "pm")
        .chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| if c == '.' { ':' } else { c })
        .collect()
}

/// The arrival an `arrival_time` call record computes: the model's own
/// arguments, echoed as `inputs`, read by the tool's own [`computed`];
/// `None` when the record does not read back.
/// Test: `super::super::tests::time_math::the_tool_returns_slots_and_echoes_its_inputs`.
pub(crate) fn recorded_arrival(text: &str) -> Option<Arrival> {
    let value: Value = serde_json::from_str(text).ok()?;
    computed(value.get("inputs")?).ok()
}
