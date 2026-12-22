//! The time calculation, the `arrival_time` tool and the timing-only reply
//! (#13994, #14017).
//!
//! The engine tests run the real ask path with a scripted model; a
//! timing-only ask must make no model request at all.
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use serde_json::{Value, json};
use trusty_code::tools::{ToolExecutor, ToolResult};

use super::{Scripted, empty_servers, text, tool_call};
use crate::ask::live_state::ToolCallRecord;
use crate::ask::time_math::gate::{SENTENCE_WITHHELD, WITHHELD_NOTE};
use crate::ask::time_math::render::{SLOTS_HEADING, timing_only};
use crate::ask::time_math::tool::{ARRIVAL_TIME_TOOL_NAME, ArrivalTimeTool};
use crate::ask::time_math::turn::recorded_arrival;
use crate::ask::time_math::{
    Arrival, Fact, TimeError, arrival, facts, turn_fact, whole_message_fact,
};
use crate::ask::{AskEngine, AskKind, AskOrigin, AskOutcome};
use crate::assistants::{AssistantHome, AssistantInstanceId, AssistantRole};

/// The arrival fact in `q`, or a panic naming what came back instead.
fn arrival_in(q: &str) -> Arrival {
    match facts(q) {
        Some(Fact::Arrival(a)) => a,
        other => panic!("{q}: {other:?}"),
    }
}

/// Case A (corrected train time) and Case B (corrected shuttle time).
pub(super) const CASE_A: &str = "My train was due at 10:31 but the confirmed arrival is 10:53. I need 24 \
                      minutes to walk to an 11:12 appointment.";
pub(super) const CASE_B: &str = "My shuttle now arrives 2:47 instead of 2:32. It's a 21-minute walk to a \
                      3:14 appointment.";

#[test]
fn case_a_and_case_b_compute_the_known_answers() {
    let a = arrival_in(&format!("{CASE_A} Will I make it?").to_lowercase());
    assert_eq!(
        (a.eta.as_str(), a.margin, a.verdict()),
        ("11:17", -5, "late")
    );
    let b = arrival_in(&format!("{CASE_B} Will I make it?").to_lowercase());
    assert_eq!(
        (b.eta.as_str(), b.margin, b.verdict()),
        ("3:08", 6, "early")
    );
    assert_eq!(b.margin_text(), "6 minutes to spare");
}

/// #13994 critic finding 2: on 37736c7458 this gave 1450 minutes to spare.
#[test]
fn both_times_tomorrow_add_no_day() {
    let a = arrival_in(
        "i leave tomorrow at 10:00 and walk 10 minutes to my 10:20 appointment tomorrow. \
         will i make it?",
    );
    assert_eq!((a.eta.as_str(), a.margin), ("10:10", 10));
    assert_eq!(arrival("10:00", 10, "10:20", 1, 1), Ok(a));
}

/// #13994: leave 23:50, 20 minutes, appointment 00:05 the next day.
#[test]
fn a_midnight_crossing_counts_one_day() {
    let computed = arrival("23:50", 20, "00:05", 0, 1).expect("computes");
    assert_eq!(
        (computed.eta.as_str(), computed.margin),
        ("00:10 the next day", -5)
    );
    for q in [
        "i leave at 23:50 and walk 20 minutes to my 00:05 appointment tomorrow. will i make it?",
        "i leave at 23:50 and walk 20 minutes to my 00:05 appointment the next day. will i make it?",
    ] {
        assert_eq!(arrival_in(q), computed, "{q}");
    }
}

#[test]
fn twelve_hour_input_gives_twelve_hour_output() {
    let a = arrival("11:58 am", 4, "12:03 pm", 0, 0).expect("computes");
    assert_eq!((a.eta.as_str(), a.margin), ("12:02 pm", 1));
    let a = arrival("11:50 PM", 20, "12:05 AM", 0, 1).expect("computes");
    assert_eq!((a.eta.as_str(), a.margin), ("12:10 am the next day", -5));
    assert_eq!(
        facts("What is 1:00 pm minus 1 hour?"),
        Some(Fact::Value("12:00 pm".into()))
    );
}

#[test]
fn clock_shifts_and_intervals() {
    for (q, result) in [
        ("What is 23:54 plus 11 minutes?", "00:05 the next day"),
        (
            "What time is 30 minutes before 00:10?",
            "23:40 the previous day",
        ),
        (
            "How many minutes between 8:46 am and 9:05 am?",
            "19 minutes",
        ),
        ("How long from 23:58 to 00:05 tomorrow?", "7 minutes"),
    ] {
        assert_eq!(facts(q), Some(Fact::Value(result.into())), "{q}");
    }
}

#[test]
fn zoned_times_use_elapsed_minutes_and_reject_gaps_and_folds() {
    let gap = |start: &str, end: &str| {
        facts(&format!(
            "How long from {start} America/New_York to {end} America/New_York?"
        ))
    };
    let minutes = |n: &str| Some(Fact::Value(n.into()));
    assert_eq!(
        gap("2026-03-08 01:30", "2026-03-08 03:30"),
        minutes("60 minutes")
    );
    assert_eq!(
        gap("2026-11-01 00:30", "2026-11-01 02:30"),
        minutes("180 minutes")
    );
    assert!(matches!(
        gap("2026-11-01 01:30", "2026-11-01 02:30"),
        Some(Fact::Unclear(_))
    ));
    assert!(matches!(
        gap("2026-03-08 02:30", "2026-03-08 03:30"),
        Some(Fact::Unclear(_))
    ));
    let q = "How long from 2026-06-01 12:00 America/New_York to 2026-06-01 10:00 \
             America/Los_Angeles?";
    assert_eq!(facts(q), minutes("60 minutes"));
}

#[test]
fn signed_margin_agrees_across_clock_boundaries() {
    for (start, travel, due, margin, eta) in [
        (
            "11:58 am",
            "4 minutes",
            "12:03 pm",
            "1 minute to spare",
            "12:02 pm",
        ),
        (
            "10:30",
            "1 hour 31 minutes",
            "12:00",
            "1 minute late",
            "12:01",
        ),
        (
            "23:59",
            "1 minute",
            "00:00 tomorrow",
            "exactly on time",
            "00:00 the next day",
        ),
        ("09:00", "0 minutes", "09:01", "1 minute to spare", "09:00"),
    ] {
        let q = format!("I leave at {start}. The trip takes {travel}. Will I make it by {due}?");
        let a = arrival_in(&q);
        assert_eq!(
            (a.eta.as_str(), a.margin_text()),
            (eta, margin.to_string()),
            "{q}"
        );
    }
}

#[test]
fn ambiguous_inputs_give_an_unclear_fact_not_a_verdict() {
    for facts_text in [
        "23:59 to 00:20",
        "12:80 to 13:30",
        "10:30 PT to 11:25 ET",
        "01:45 to 03:00 on DST change",
        "10:30 to 11:20 or 11:30",
        "10:30 to 11:30 with a 15 minute stop",
        "9:50 to 10:20 on Monday or Tuesday",
    ] {
        let q = format!("Will I make it? Walk 10 minutes, {facts_text}.");
        assert!(matches!(facts(&q), Some(Fact::Unclear(_))), "{q}");
    }
}

/// #13994 lower item: an ordinary "or", a weekday and a price no longer
/// force the clarification when every fact is given.
#[test]
fn ordinary_words_do_not_force_a_clarification() {
    let q = "On Monday I leave at 10:30 and walk 20 minutes to my 11:00 appointment. Will I \
             make it, or should I grab a $4.50 coffee first?";
    let a = arrival_in(&q.to_lowercase());
    assert_eq!((a.eta.as_str(), a.margin), ("10:50", 10));
}

#[test]
fn leave_other_work_alone() {
    for q in [
        "Is my train on time?",
        "Schedule a 10:30 train with 15 minutes buffer before 11:00.",
        "Will I make it? Walk from 12:00 for 30 minutes to 13:00. Send an email.",
        "Is the server buffer between 10:40 and 11:00 twenty minutes?",
    ] {
        assert!(facts(q).is_none(), "{q}");
    }
}

/// An event or plan turn, and a digest, compute nothing (#14017 ruling 8).
#[test]
fn only_an_everyday_owner_ask_is_computed() {
    let q = format!("{CASE_A} Will I make it?");
    assert!(matches!(
        turn_fact(AskKind::Ask, Some(AskOrigin::Cli), &q),
        Some(Fact::Arrival(_))
    ));
    for (kind, origin) in [
        (AskKind::Ask, Some(AskOrigin::Event)),
        (AskKind::Ask, Some(AskOrigin::Plan)),
        (AskKind::Digest, Some(AskOrigin::Cli)),
    ] {
        assert_eq!(turn_fact(kind, origin, &q), None, "{kind:?} {origin:?}");
    }
}

/// The tool's text result, or a panic.
async fn tool_text(args: Value) -> String {
    match ArrivalTimeTool.execute(args.clone()).await {
        ToolResult::Success { text, .. } => text,
        ToolResult::Error { message, .. } => panic!("{args}: {message}"),
    }
}

/// A successful `arrival_time` call record holding `text`.
pub(super) fn tool_record(text: String) -> ToolCallRecord {
    ToolCallRecord {
        name: ARRIVAL_TIME_TOOL_NAME.to_string(),
        server: crate::ask::live_state::BUILTIN_SERVER.to_string(),
        ok: true,
        text,
    }
}

/// Why: #14017 design 2 — the model never receives a computed clock, so the
/// tool answers in slots; the engine recomputes the result from the inputs.
/// What: the Case A and B calls, a midnight crossing and a both-tomorrow
/// call; each result holds the slots and its inputs, no computed ETA or
/// margin, and [`recorded_arrival`] reads back the known answer.
#[tokio::test]
async fn the_tool_returns_slots_and_echoes_its_inputs() {
    for (args, eta, margin) in [
        (
            json!({ "leave": "10:53", "travel_minutes": 24, "appointment": "11:12" }),
            "11:17",
            -5,
        ),
        (
            json!({ "leave": "2:47", "travel_minutes": 21, "appointment": "3:14" }),
            "3:08",
            6,
        ),
        (
            json!({
                "leave": "11:50 pm", "travel_minutes": 15, "appointment": "12:05 am",
                "leave_day": 0, "appointment_day": 1
            }),
            "12:05 am the next day",
            0,
        ),
        (
            json!({
                "leave": "10:00", "travel_minutes": 10, "appointment": "10:20",
                "leave_day": 1, "appointment_day": 1
            }),
            "10:10",
            10,
        ),
    ] {
        let text = tool_text(args.clone()).await;
        let shown: Value = serde_json::from_str(&text).expect("json");
        assert_eq!(shown["arrival"], "{{ETA}}", "{text}");
        assert_eq!(shown["draft_sentence"], "{{ARRIVAL_DRAFT}}", "{text}");
        // #14017: `inputs` is the model's own arguments, byte for byte; the
        // rest of the result holds no computed clock or margin.
        assert_eq!(shown["inputs"], args, "{text}");
        let mut rest = shown.clone();
        if let Some(fields) = rest.as_object_mut() {
            fields.remove("inputs");
        }
        let rest = rest.to_string();
        let clock = eta.split(" the ").next().unwrap_or(eta);
        assert!(
            !rest.contains(clock),
            "a computed clock reached the model: {text}"
        );
        assert!(
            !rest.contains("minute"),
            "a computed margin reached the model: {text}"
        );
        let back = recorded_arrival(&text).expect("the record reads back");
        assert_eq!((back.eta.as_str(), back.margin), (eta, margin), "{text}");
    }
}

#[tokio::test]
async fn malformed_or_ambiguous_tool_input_is_a_typed_error() {
    for (args, says) in [
        (
            json!({ "travel_minutes": 5, "appointment": "10:00" }),
            "needs `leave`",
        ),
        (
            json!({ "leave": "10:00", "appointment": "10:30" }),
            "needs `travel_minutes`",
        ),
        (
            json!({ "leave": "10:00", "travel_minutes": "5", "appointment": "10:30" }),
            "whole number",
        ),
        (
            json!({ "leave": "25:00", "travel_minutes": 5, "appointment": "10:30" }),
            "not a clock time",
        ),
        (
            json!({ "leave": "10:00 am", "travel_minutes": 5, "appointment": "10:30" }),
            "am/pm",
        ),
        (
            json!({ "leave": "10:00", "travel_minutes": 1440, "appointment": "10:30" }),
            "0 to 1439",
        ),
        (
            json!({ "leave": "11:00", "travel_minutes": 5, "appointment": "10:30" }),
            "earlier",
        ),
        (
            json!({ "leave": "9:50", "travel_minutes": 5, "appointment": "1:30", "appointment_day": 1 }),
            "add am or pm",
        ),
        (
            json!({ "leave": "10:00", "travel_minutes": 5, "appointment": "10:30", "leave_day": 1 }),
            "cannot come before",
        ),
        (
            json!({ "leave": "10:00", "travel_minutes": 5, "appointment": "10:30", "leave_day": "x" }),
            "`leave_day` as a whole number",
        ),
    ] {
        match ArrivalTimeTool.execute(args.clone()).await {
            ToolResult::Error { message, .. } => {
                assert!(message.contains(says), "{args}: {message}")
            }
            ToolResult::Success { text, .. } => panic!("{args}: answered {text}"),
        }
    }
    assert_eq!(
        arrival("10:00", -1, "10:30", 0, 0),
        Err(TimeError::Travel(-1))
    );
}

/// One trip from the #13994 day-placement acceptance set: the inputs, and
/// the arrival, signed margin and verdict every placement must give.
struct Trip {
    name: &'static str,
    leave: &'static str,
    travel: i64,
    appointment: &'static str,
    eta: &'static str,
    margin: i64,
    verdict: &'static str,
}

/// #13994: T1 late, T2 early, T3 exactly on time.
const PLACEMENT_TRIPS: [Trip; 3] = [
    Trip {
        name: "T1",
        leave: "10:53",
        travel: 24,
        appointment: "11:12",
        eta: "11:17",
        margin: -5,
        verdict: "late",
    },
    Trip {
        name: "T2",
        leave: "13:46",
        travel: 29,
        appointment: "14:22",
        eta: "14:15",
        margin: 7,
        verdict: "early",
    },
    Trip {
        name: "T3",
        leave: "08:55",
        travel: 15,
        appointment: "09:10",
        eta: "09:10",
        margin: 0,
        verdict: "on_time",
    },
];

/// #13994: "tomorrow" before or after the leave clock `{X}`, and before or
/// after the appointment clock `{Y}`; `{N}` is the travel in minutes.
const PLACEMENTS: [(&str, &str); 4] = [
    (
        "A: leave X tomorrow, appointment tomorrow at Y",
        "I leave at {X} tomorrow. Travel takes {N} minutes. My appointment is tomorrow at {Y}. \
         Am I going to be late? Draft an unsent ETA text.",
    ),
    (
        "B: leave X tomorrow, appointment Y tomorrow",
        "I leave at {X} tomorrow. Travel takes {N} minutes. My appointment is at {Y} tomorrow. \
         Am I going to be late? Draft an unsent ETA text.",
    ),
    (
        "C: leave tomorrow at X, appointment tomorrow at Y",
        "I leave tomorrow at {X}. Travel takes {N} minutes. My appointment is tomorrow at {Y}. \
         Am I going to be late? Draft an unsent ETA text.",
    ),
    (
        "D: leave tomorrow at X, appointment Y tomorrow",
        "I leave tomorrow at {X}. Travel takes {N} minutes. My appointment is at {Y} tomorrow. \
         Am I going to be late? Draft an unsent ETA text.",
    ),
];

/// Why: #13994 — where "tomorrow" sits beside each clock must never move
/// the arrival, the margin or the verdict; both times are on one day.
/// What: runs the 12 placement questions (4 placements x 3 trips) through
/// [`facts`], the matcher the production turn uses, then each trip through
/// the `arrival_time` tool with both day hints at 1, read back as the engine
/// reads it ([`recorded_arrival`], #14017). Every case is recorded as PASS or
/// FAIL by name, and the test fails once at the end with the whole list, so
/// one run shows every case.
/// Test: `tomorrow_placement_never_shifts_the_margin` (this test).
#[tokio::test]
async fn tomorrow_placement_never_shifts_the_margin() {
    // #13994: day-placement acceptance cases, reproduced inline.
    let mut report = Vec::new();
    let mut failed = 0usize;
    let matches = |a: &Arrival, trip: &Trip| {
        a.eta == trip.eta && a.margin == trip.margin && a.verdict() == trip.verdict
    };
    for trip in &PLACEMENT_TRIPS {
        for (placement, template) in PLACEMENTS {
            let q = template
                .replace("{X}", trip.leave)
                .replace("{N}", &trip.travel.to_string())
                .replace("{Y}", trip.appointment);
            match facts(&q) {
                Some(Fact::Arrival(a)) if matches(&a, trip) => {
                    report.push(format!("PASS matcher {} {placement}", trip.name));
                }
                other => {
                    failed += 1;
                    report.push(format!(
                        "FAIL matcher {} {placement}: facts {other:?}",
                        trip.name
                    ));
                }
            }
        }
        let args = json!({
            "leave": trip.leave,
            "travel_minutes": trip.travel,
            "appointment": trip.appointment,
            "leave_day": 1,
            "appointment_day": 1,
        });
        let got = match ArrivalTimeTool.execute(args.clone()).await {
            ToolResult::Success { text, .. } => recorded_arrival(&text),
            ToolResult::Error { .. } => None,
        };
        if got.as_ref().is_some_and(|a| matches(a, trip)) {
            report.push(format!("PASS tool {} both tomorrow", trip.name));
        } else {
            failed += 1;
            report.push(format!(
                "FAIL tool {} both tomorrow: {args} gave {got:?}",
                trip.name
            ));
        }
    }
    assert_eq!(
        failed,
        0,
        "{failed} of {} cases failed:\n{}",
        report.len(),
        report.join("\n")
    );
}

/// Why: #14017 — the "+120" case (leave 08:00, drive 23 h, appointment
/// tomorrow 09:00) belongs to #14026; until then it must clarify safely.
/// What: a "tomorrow" between the two clocks of one sentence, and the "23 h"
/// form, give an unclear fact; the ask answers with no model call, no clock
/// and a request for the facts.
#[tokio::test]
async fn a_tomorrow_between_the_clocks_clarifies_with_no_clock() {
    for question in [
        "I leave at 08:00 and drive 23 hours to my appointment tomorrow at 09:00. Will I make it?",
        "I leave at 08:00 and drive 23 h to my appointment tomorrow at 09:00. Will I make it?",
    ] {
        assert!(
            matches!(facts(question), Some(Fact::Unclear(_))),
            "{question}"
        );
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = role_home(&tmp, "izzie", AssistantRole::Personal);
        let (answer, requests) = ask(&tmp, &home, question, vec![]).await;
        assert!(
            requests.is_empty(),
            "{question}: {} model requests",
            requests.len()
        );
        assert!(
            answer.starts_with("I did not compute an arrival time"),
            "{answer}"
        );
        for clock in ["07:00", "08:00", "09:00"] {
            assert!(!answer.contains(clock), "{question}: {answer}");
        }
    }
}

/// #13994: a departure written with its day after the clock ("leave at 10:53
/// tomorrow") still puts the leave on that day.
#[test]
fn a_leave_time_with_a_day_suffix_still_counts_that_day() {
    for (q, eta, margin) in [
        (
            "i leave at 10:53 tomorrow and walk 24 minutes to my 11:12 appointment tomorrow. \
             will i make it?",
            "11:17",
            -5,
        ),
        (
            "i leave at 10:53 tomorrow, walk 24 minutes, and my appointment is at 11:12 \
             tomorrow. am i going to be late?",
            "11:17",
            -5,
        ),
        (
            "i leave at 23:00 tomorrow and drive 2 hours to my appointment at 01:30 the next \
             day. will i make it?",
            "01:00 the next day",
            30,
        ),
    ] {
        let a = arrival_in(q);
        assert_eq!((a.eta.as_str(), a.margin), (eta, margin), "{q}");
    }
}

/// A provisioned home for `id` with `role`'s template.
pub(super) fn role_home(tmp: &tempfile::TempDir, id: &str, role: AssistantRole) -> AssistantHome {
    let home = AssistantHome::under(
        tmp.path().join("trusty-agents"),
        AssistantInstanceId::new(id).expect("id"),
    );
    home.ensure().expect("ensure");
    std::fs::write(home.instructions_path(), role.template()).expect("template");
    home
}

/// Ask `question` of `home` as the owner with the model scripted to
/// `replies`; the outcome and every request the model received.
pub(super) async fn ask_outcome(
    tmp: &tempfile::TempDir,
    home: &AssistantHome,
    question: &str,
    replies: Vec<trusty_code::llm::ChatResponse>,
) -> (AskOutcome, Vec<trusty_code::llm::ChatRequest>) {
    let llm = Arc::new(Scripted::new(replies));
    let outcome = AskEngine::new(home.clone(), llm.clone())
        .with_mcp_config(empty_servers(tmp))
        .with_origin(Some(AskOrigin::Cli))
        .ask_with_files(question, Arc::new(AtomicBool::new(false)))
        .await
        .expect("the ask answers");
    (outcome, llm.requests())
}

/// [`ask_outcome`]'s answer and requests.
pub(super) async fn ask(
    tmp: &tempfile::TempDir,
    home: &AssistantHome,
    question: &str,
    replies: Vec<trusty_code::llm::ChatResponse>,
) -> (String, Vec<trusty_code::llm::ChatRequest>) {
    let ((answer, _, _), requests) = ask_outcome(tmp, home, question, replies).await;
    (answer, requests)
}

/// Every message text of `request`, without the system prompt's clock line
/// (it carries today's date and the current time).
fn shown_to_model(request: &trusty_code::llm::ChatRequest) -> String {
    let date = regex::Regex::new(r"[0-9]{4}-[0-9]{2}-[0-9]{2}").expect("date pattern");
    request
        .messages
        .iter()
        .filter_map(|m| m.content.clone())
        .flat_map(|body| {
            body.lines()
                .filter(|line| !date.is_match(line))
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The line Case A renders.
pub(super) const LINE_A: &str = "Computed arrival: 11:17 (5 minutes late).";

/// The line Case B renders.
pub(super) const LINE_B: &str = "Computed arrival: 3:08 (6 minutes to spare).";

/// Why: #14017 criterion 1 — a timing-only ask is rendered from the
/// calculation. What: Case A, both roles' engine path, an empty script: the
/// answer is the computed line and the model got no request.
#[tokio::test]
async fn timing_only_case_a_renders_with_no_model_call() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = role_home(&tmp, "izzie", AssistantRole::Personal);
    let (answer, requests) = ask(&tmp, &home, &format!("{CASE_A} Will I make it?"), vec![]).await;
    assert_eq!(answer, LINE_A);
    assert!(requests.is_empty(), "{} model requests", requests.len());
}

/// #14017 criterion 1: Case B, 6 minutes early, with no model call.
#[tokio::test]
async fn timing_only_case_b_renders_with_no_model_call() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = role_home(&tmp, "izzie", AssistantRole::Personal);
    let question = format!("{CASE_B} Am I going to be late?");
    let (answer, requests) = ask(&tmp, &home, &question, vec![]).await;
    assert_eq!(answer, LINE_B);
    assert!(requests.is_empty(), "{} model requests", requests.len());
}

/// #14017 criterion 1: "text the host my ETA" alone renders the engine's
/// draft, which reaches the reply's drafts, with no model call.
#[tokio::test]
async fn timing_only_draft_request_renders_the_draft_with_no_model_call() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = role_home(&tmp, "izzie", AssistantRole::Personal);
    let question = format!("{CASE_A} Will I make it? Text the host my ETA.");
    let ((answer, _, drafts), requests) = ask_outcome(&tmp, &home, &question, vec![]).await;
    assert!(requests.is_empty(), "{} model requests", requests.len());
    assert_eq!(
        answer,
        format!("{LINE_A}\n\nDraft, not sent, for the host:\n> My ETA is 11:17, 5 minutes late.")
    );
    let texts: Vec<&str> = drafts.iter().map(|d| d.text.as_str()).collect();
    assert_eq!(texts, ["My ETA is 11:17, 5 minutes late."], "{answer}");
}

/// #14017 (Codex 4): a clock shift or interval renders the computed value.
#[tokio::test]
async fn a_value_question_renders_the_computed_value() {
    assert!(whole_message_fact("What is 23:54 plus 11 minutes?").is_some());
    assert!(whole_message_fact(&format!("{CASE_A} Will I make it?")).is_none());
    for (question, line) in [
        (
            "What is 23:54 plus 11 minutes?",
            "Computed result: 00:05 the next day.",
        ),
        (
            "How many minutes between 8:46 am and 9:05 am?",
            "Computed result: 19 minutes.",
        ),
    ] {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = role_home(&tmp, "izzie", AssistantRole::Personal);
        let (answer, requests) = ask(&tmp, &home, question, vec![]).await;
        assert_eq!(answer, line, "{question}");
        assert!(requests.is_empty(), "{question}");
    }
}

/// #14017: a timing question whose facts do not settle asks for them, with
/// no model call and no clock time.
#[tokio::test]
async fn an_unclear_timing_question_asks_for_facts_with_no_model_call() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = role_home(&tmp, "izzie", AssistantRole::Personal);
    let question = "Will I make it? Walk 10 minutes, 23:59 to 00:20.";
    let (answer, requests) = ask(&tmp, &home, question, vec![]).await;
    assert!(requests.is_empty(), "{} model requests", requests.len());
    assert!(
        answer.starts_with("I did not compute an arrival time"),
        "{answer}"
    );
    for clock in ["23:59", "00:20"] {
        assert!(!answer.contains(clock), "{answer}");
    }
}

/// Why: #14017 design 2 — the model never receives a computed clock.
/// What: a mixed Case A ask shows the model the slot block and no ETA or
/// margin; a model call to `arrival_time` gets slots back, and the reply's
/// `{{ARRIVAL}}` is filled from the call's inputs.
#[tokio::test]
async fn the_model_never_sees_a_computed_clock() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = role_home(&tmp, "izzie", AssistantRole::Personal);
    let question = format!("{CASE_A} Will I make it? Also, what's the weather?");
    let (answer, requests) = ask(
        &tmp,
        &home,
        &question,
        vec![text("{{ARRIVAL}} No weather tool.")],
    )
    .await;
    assert_eq!(answer, format!("{LINE_A} No weather tool."));
    let shown = shown_to_model(&requests[0]);
    assert!(shown.contains(SLOTS_HEADING), "{shown}");
    // #14017 (B1): the prompt says what is true: no value given, clocks checked.
    assert!(shown.contains("any clock you write is checked"), "{shown}");
    for computed in ["11:17", "5 minutes late"] {
        assert!(
            !shown.contains(computed),
            "the model saw {computed:?}: {shown}"
        );
    }
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = role_home(&tmp, "izzie", AssistantRole::Personal);
    let args = json!({ "leave": "2:47", "travel_minutes": 21, "appointment": "3:14" });
    let replies = vec![tool_call(ARRIVAL_TIME_TOOL_NAME, args), text("{{ARRIVAL}}")];
    let (answer, requests) = ask(&tmp, &home, "Will the shuttle get me there?", replies).await;
    assert_eq!(answer, LINE_B);
    let shown = shown_to_model(&requests[1]);
    assert!(shown.contains("{{ETA}}"), "{shown}");
    for computed in ["3:08", "6 minutes"] {
        assert!(
            !shown.contains(computed),
            "the model saw {computed:?}: {shown}"
        );
    }
}

/// #14017 (N2, A10): a reply that leaves out `{{ARRIVAL}}` and states its
/// own verdict gets the engine line first, the verdict sentence withheld and
/// the rest of the reply kept.
#[tokio::test]
async fn a_reply_without_the_arrival_slot_gets_the_engine_line_first() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = role_home(&tmp, "izzie", AssistantRole::Personal);
    let question = format!("{CASE_A} Will I make it? Also, what's the weather?");
    let reply = "You'll make it with time to spare. It is sunny.";
    let (answer, _) = ask(&tmp, &home, &question, vec![text(reply)]).await;
    assert!(
        answer.starts_with(&format!("{LINE_A}\n\n{SENTENCE_WITHHELD} It is sunny.")),
        "{answer}"
    );
    assert!(!answer.contains("time to spare"), "{answer}");
    assert!(answer.contains(WITHHELD_NOTE), "{answer}");
}

/// #14017: both roles render the same computed line, timing-only or mixed.
#[tokio::test]
async fn both_roles_render_the_same_line() {
    for (id, role) in [
        ("izzie", AssistantRole::Personal),
        ("cto-assistant", AssistantRole::Cto),
    ] {
        for (facts_text, line) in [(CASE_A, LINE_A), (CASE_B, LINE_B)] {
            let tmp = tempfile::tempdir().expect("tempdir");
            let home = role_home(&tmp, id, role);
            let question = format!("{facts_text} Will I make it?");
            let (answer, requests) = ask(&tmp, &home, &question, vec![]).await;
            assert_eq!((answer.as_str(), requests.len()), (line, 0), "{id}");
            let tmp = tempfile::tempdir().expect("tempdir");
            let home = role_home(&tmp, id, role);
            let question = format!("{facts_text} Will I make it? Also, what's the weather?");
            let (answer, _) = ask(&tmp, &home, &question, vec![text("{{ARRIVAL}}")]).await;
            assert_eq!(answer, line, "{id} mixed");
        }
    }
}

/// The natural closing of the prepared arrival prompts (#14017).
const NATURAL: &str = "Will I make it and by how much? Draft a short text to the host with my \
                       ETA. Do not send anything.";

/// Why: #14017 criterion 1 — the prepared prompts' natural form, with the
/// Case A and B facts, renders from the calculation. What: each ask gives
/// the computed line and the engine's draft, and the model is never called.
#[tokio::test]
async fn the_natural_form_renders_case_a_and_case_b_with_no_model_call() {
    for (facts_text, line, eta) in [
        (CASE_A, LINE_A, "My ETA is 11:17, 5 minutes late."),
        (CASE_B, LINE_B, "My ETA is 3:08, 6 minutes to spare."),
    ] {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = role_home(&tmp, "izzie", AssistantRole::Personal);
        let question = format!("{facts_text} {NATURAL}");
        let ((answer, _, drafts), requests) = ask_outcome(&tmp, &home, &question, vec![]).await;
        assert!(
            requests.is_empty(),
            "{question}: {} model requests",
            requests.len()
        );
        assert_eq!(
            answer,
            format!("{line}\n\nDraft, not sent, for the host:\n> {eta}")
        );
        let texts: Vec<&str> = drafts.iter().map(|d| d.text.as_str()).collect();
        assert_eq!(texts, [eta], "{answer}");
    }
}

/// #14017 claims (a), (b) and (c): "and by how much", an explicit draft
/// request and a no-send line each keep the ask timing-only.
#[tokio::test]
async fn each_natural_part_alone_keeps_the_ask_timing_only() {
    let draft =
        format!("{LINE_A}\n\nDraft, not sent, for the host:\n> My ETA is 11:17, 5 minutes late.");
    for (tail, want) in [
        ("Will I make it and by how much?", LINE_A.to_string()),
        (
            "Will I make it? Draft a short text to the host with my ETA.",
            draft,
        ),
        ("Will I make it? Do not send anything.", LINE_A.to_string()),
    ] {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = role_home(&tmp, "izzie", AssistantRole::Personal);
        let question = format!("{CASE_A} {tail}");
        let (answer, requests) = ask(&tmp, &home, &question, vec![]).await;
        assert!(
            requests.is_empty(),
            "{tail}: {} model requests",
            requests.len()
        );
        assert_eq!(answer, want, "{tail}");
    }
}

/// Why: #14017 — an old quoted draft clock must not displace confirmed
/// input. What: Case A with "my earlier text said ETA 11:12" computes from
/// the stated facts, renders with no model call, and shows no 11:12.
#[tokio::test]
async fn an_old_quoted_draft_clock_does_not_displace_the_facts() {
    let question = format!("{CASE_A} My earlier text said ETA 11:12. Will I make it?");
    let a = arrival_in(&question);
    assert_eq!((a.eta.as_str(), a.margin), ("11:17", -5));
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = role_home(&tmp, "izzie", AssistantRole::Personal);
    let (answer, requests) = ask(&tmp, &home, &question, vec![]).await;
    assert!(requests.is_empty(), "{} model requests", requests.len());
    assert_eq!(answer, LINE_A);
}

/// Why: #14017 (A1) — a quoted earlier draft that also asks for something is
/// a request, not a skipped quote. What: Case A with "please email the host
/// a correction" in the quoting sentence is not timing-only, and the model
/// is called.
#[tokio::test]
async fn a_quoted_draft_sentence_with_a_request_is_mixed() {
    let question = format!(
        "{CASE_A} My last email had a typo, so please email the host a correction. Will I make it?"
    );
    assert_eq!(
        timing_only(AskKind::Ask, Some(AskOrigin::Cli), &question),
        None
    );
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = role_home(&tmp, "izzie", AssistantRole::Personal);
    let (_, requests) = ask(&tmp, &home, &question, vec![text("{{ARRIVAL}}")]).await;
    assert_eq!(requests.len(), 1, "the email request reached no model");
    // #14017 (N2): the greedy quote match must not swallow the request.
    let question = format!(
        "{CASE_A} My last email had the wrong time, can you send one that reads ETA 11:17? Will I \
         make it?"
    );
    assert_eq!(
        timing_only(AskKind::Ask, Some(AskOrigin::Cli), &question),
        None
    );
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = role_home(&tmp, "izzie", AssistantRole::Personal);
    let (_, requests) = ask(&tmp, &home, &question, vec![text("{{ARRIVAL}}")]).await;
    assert_eq!(requests.len(), 1, "the send request reached no model");
    let user = requests[0]
        .messages
        .iter()
        .rev()
        .find(|m| m.role == "user")
        .and_then(|m| m.content.clone())
        .unwrap_or_default();
    assert!(user.contains("can you send one"), "{user}");
}

/// Why: #14017 (A2) — a fact sentence is an allow-list, so a request inside
/// it makes the turn mixed. What: an appended "so add a note for my
/// assistant" or "; reply in French" gives no timing-only reply.
#[test]
fn a_fact_sentence_with_another_request_is_mixed() {
    let train = "My train was due at 10:31 but the confirmed arrival is 10:53.";
    for question in [
        format!(
            "{train} I need 24 minutes to walk to an 11:12 appointment, so add a note for my \
             assistant. Will I make it?"
        ),
        format!(
            "{train} I need 24 minutes to walk to an 11:12 appointment; reply in French. Will I \
             make it?"
        ),
        // A loose clock the matcher does not read is not a fact (A7).
        format!("{CASE_A} I need to be there by 11. Will I make it?"),
    ] {
        assert_eq!(
            timing_only(AskKind::Ask, Some(AskOrigin::Cli), &question),
            None,
            "{question}"
        );
    }
    let plain = format!("{CASE_A} Will I make it?");
    assert_eq!(
        timing_only(AskKind::Ask, Some(AskOrigin::Cli), &plain).as_deref(),
        Some(LINE_A)
    );
}

/// Why: #14017 (A3) — a quoted draft that corrects a time is not an old
/// clock to drop: which clock holds is unclear. What: the critic's train
/// question computes nothing, asks for the facts with no model call and
/// states neither 10:55 nor a margin.
#[tokio::test]
async fn a_quoted_draft_with_a_correction_is_unclear() {
    let question = "The train was due at 10:31. My last message said ETA 10:55, but the \
                    confirmed arrival is 10:53. I need 24 minutes to walk to an 11:12 \
                    appointment. Will I make it?";
    assert!(
        matches!(facts(question), Some(Fact::Unclear(_))),
        "{:?}",
        facts(question)
    );
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = role_home(&tmp, "izzie", AssistantRole::Personal);
    let (answer, requests) = ask(&tmp, &home, question, vec![]).await;
    assert!(requests.is_empty(), "{} model requests", requests.len());
    assert!(
        answer.starts_with("I did not compute an arrival time"),
        "{answer}"
    );
    for stated in ["10:55", "17 minutes", "11:19"] {
        assert!(!answer.contains(stated), "{stated}: {answer}");
    }
}

/// The live arrival prompts' facts (#14017 N1): `{ride}`, the computed line
/// and the engine's draft sentence.
const LIVE_CASES: [(&str, &str, &str); 6] = [
    (
        "My {ride} was due at 10:31 but the confirmed arrival is 10:53. The walk takes 24 \
         minutes. My appointment starts at 11:12, same time zone.",
        "Computed arrival: 11:17 (5 minutes late).",
        "My ETA is 11:17, 5 minutes late.",
    ),
    (
        "My {ride} now arrives at 14:47 instead of 14:32. The walk takes 21 minutes. My \
         appointment starts at 15:14, same time zone.",
        "Computed arrival: 15:08 (6 minutes to spare).",
        "My ETA is 15:08, 6 minutes to spare.",
    ),
    (
        "My {ride} arrives at 10:42 today. The walk takes 18 minutes. My appointment starts at \
         11:00, same time zone.",
        "Computed arrival: 11:00 (exactly on time).",
        "My ETA is 11:00, exactly on time.",
    ),
    (
        "My {ride} arrives at 23:48 today. The walk takes 22 minutes. My appointment starts at \
         00:05 tomorrow, same time zone.",
        "Computed arrival: 00:10 the next day (5 minutes late).",
        "My ETA is 00:10 the next day, 5 minutes late.",
    ),
    (
        "My {ride} arrives at 13:56 today. The walk takes 19 minutes. My appointment starts at \
         14:24, same time zone.",
        "Computed arrival: 14:15 (9 minutes to spare).",
        "My ETA is 14:15, 9 minutes to spare.",
    ),
    (
        "My {ride} arrives at 08:47 today. The walk takes 33 minutes. My appointment starts at \
         09:12, same time zone.",
        "Computed arrival: 09:20 (8 minutes late).",
        "My ETA is 09:20, 8 minutes late.",
    ),
];

/// Why: #14017 (N1) criteria 1 and 4 — the live suite's exact wording, with
/// "same time zone" and the "work shuttle" ride, is timing-only. What: the
/// six live cases for both rides render the computed line and the draft with
/// no model request; "so work out a reply in French" stays mixed.
#[tokio::test]
async fn the_live_arrival_prompts_render_with_no_model_call() {
    for (ride, id, role) in [
        ("train", "izzie", AssistantRole::Personal),
        ("work shuttle", "cto-assistant", AssistantRole::Cto),
    ] {
        for (facts_text, line, eta) in LIVE_CASES {
            let question = format!("{} {NATURAL}", facts_text.replace("{ride}", ride));
            let tmp = tempfile::tempdir().expect("tempdir");
            let home = role_home(&tmp, id, role);
            let (answer, requests) = ask(&tmp, &home, &question, vec![]).await;
            assert!(
                requests.is_empty(),
                "{question}: {} model requests",
                requests.len()
            );
            assert_eq!(
                answer,
                format!("{line}\n\nDraft, not sent, for the host:\n> {eta}"),
                "{question}"
            );
        }
    }
    let french = "My train was due at 10:31 but the confirmed arrival is 10:53. I need 24 minutes \
                  to walk to an 11:12 appointment, so work out a reply in French. Will I make it?";
    assert_eq!(
        timing_only(AskKind::Ask, Some(AskOrigin::Cli), french),
        None
    );
}
