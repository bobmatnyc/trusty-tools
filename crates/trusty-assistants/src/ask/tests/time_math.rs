//! The time calculation, its fact block and the `arrival_time` tool (#13994).
//!
//! The engine tests run the real ask path with a scripted model: the model
//! receives the computed facts or calls the tool, and writes the reply.
use std::sync::Arc;

use serde_json::{Value, json};
use trusty_code::tools::{ToolExecutor, ToolResult};

use super::{Scripted, empty_servers, text, tool_call};
use crate::ask::time_math::tool::{ARRIVAL_TIME_TOOL_NAME, ArrivalTimeTool};
use crate::ask::time_math::{
    Arrival, FACTS_HEADING, Fact, TimeError, arrival, fact_block_for, facts,
};
use crate::ask::{AskEngine, AskKind, AskOrigin};
use crate::assistants::{AssistantHome, AssistantInstanceId, AssistantRole};

/// The arrival fact in `q`, or a panic naming what came back instead.
fn arrival_in(q: &str) -> Arrival {
    match facts(q) {
        Some(Fact::Arrival(a)) => a,
        other => panic!("{q}: {other:?}"),
    }
}

/// Case A (corrected train time) and Case B (corrected shuttle time).
const CASE_A: &str = "My train was due at 10:31 but the confirmed arrival is 10:53. I need 24 \
                      minutes to walk to an 11:12 appointment.";
const CASE_B: &str = "My shuttle now arrives 2:47 instead of 2:32. It's a 21-minute walk to a \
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
    let expected = Arrival {
        eta: "00:10 the next day".into(),
        margin: -5,
    };
    assert_eq!(arrival("23:50", 20, "00:05", 0, 1).as_ref(), Ok(&expected));
    for q in [
        "i leave at 23:50 and walk 20 minutes to my 00:05 appointment tomorrow. will i make it?",
        "i leave at 23:50 and walk 20 minutes to my 00:05 appointment the next day. will i make it?",
    ] {
        assert_eq!(arrival_in(q), expected, "{q}");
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
        let block = fact_block_for(AskKind::Ask, Some(AskOrigin::Cli), &q);
        assert!(block.contains(margin), "{q}: {block}");
        assert!(
            block.contains(&format!("- arrival: {eta}\n")),
            "{q}: {block}"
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

/// An event or plan turn, and a digest, get no fact block.
#[test]
fn only_an_everyday_owner_ask_gets_the_fact_block() {
    let q = format!("{CASE_A} Will I make it?");
    assert!(fact_block_for(AskKind::Ask, Some(AskOrigin::Cli), &q).starts_with("\n\n"));
    for (kind, origin) in [
        (AskKind::Ask, Some(AskOrigin::Event)),
        (AskKind::Ask, Some(AskOrigin::Plan)),
        (AskKind::Digest, Some(AskOrigin::Cli)),
    ] {
        assert_eq!(fact_block_for(kind, origin, &q), "", "{kind:?} {origin:?}");
    }
}

/// The tool's text result, or a panic.
async fn tool_ok(args: Value) -> Value {
    match ArrivalTimeTool.execute(args.clone()).await {
        ToolResult::Success { text, .. } => serde_json::from_str(&text).expect("json"),
        ToolResult::Error { message, .. } => panic!("{args}: {message}"),
    }
}

#[tokio::test]
async fn the_tool_returns_arrival_margin_and_verdict() {
    let a =
        tool_ok(json!({ "leave": "10:53", "travel_minutes": 24, "appointment": "11:12" })).await;
    assert_eq!(
        (a["arrival"].as_str(), a["margin_minutes"].as_i64()),
        (Some("11:17"), Some(-5))
    );
    assert_eq!(a["verdict"], "late");
    let b = tool_ok(json!({ "leave": "2:47", "travel_minutes": 21, "appointment": "3:14" })).await;
    assert_eq!(
        (b["arrival"].as_str(), b["margin_minutes"].as_i64()),
        (Some("3:08"), Some(6))
    );
    assert_eq!(b["verdict"], "early");
    let c = tool_ok(json!({
        "leave": "11:50 pm", "travel_minutes": 15, "appointment": "12:05 am",
        "leave_day": 0, "appointment_day": 1
    }))
    .await;
    assert_eq!(c["arrival"], "12:05 am the next day");
    assert_eq!(c["verdict"], "on_time");
    let d = tool_ok(json!({
        "leave": "10:00", "travel_minutes": 10, "appointment": "10:20",
        "leave_day": 1, "appointment_day": 1
    }))
    .await;
    assert_eq!(d["margin_minutes"], 10);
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

/// A provisioned home for `id` with `role`'s template.
fn role_home(tmp: &tempfile::TempDir, id: &str, role: AssistantRole) -> AssistantHome {
    let home = AssistantHome::under(
        tmp.path().join("trusty-agents"),
        AssistantInstanceId::new(id).expect("id"),
    );
    home.ensure().expect("ensure");
    std::fs::write(home.instructions_path(), role.template()).expect("template");
    home
}

/// Ask `question` of `home` with the model scripted to `replies`; the answer
/// and every request the model received.
async fn ask(
    tmp: &tempfile::TempDir,
    home: &AssistantHome,
    question: &str,
    replies: Vec<trusty_code::llm::ChatResponse>,
) -> (String, Vec<trusty_code::llm::ChatRequest>) {
    let llm = Arc::new(Scripted::new(replies));
    let answer = AskEngine::new(home.clone(), llm.clone())
        .with_mcp_config(empty_servers(tmp))
        .with_origin(Some(AskOrigin::Cli))
        .ask(question)
        .await
        .expect("the ask answers");
    (answer, llm.requests())
}

/// The system message of `request`.
fn system_of(request: &trusty_code::llm::ChatRequest) -> String {
    request.messages[0].content.clone().unwrap_or_default()
}

/// #13994 criteria 2 and 3: both roles get the same computed facts, the model
/// writes the reply, and the time tool is offered.
#[tokio::test]
async fn both_roles_get_the_same_facts_and_write_the_reply() {
    for (id, role) in [
        ("izzie", AssistantRole::Personal),
        ("cto-assistant", AssistantRole::Cto),
    ] {
        for (facts_text, lines) in [
            (
                CASE_A,
                [
                    "- arrival: 11:17\n",
                    "- margin_minutes: -5\n",
                    "verdict: late (5 minutes late)",
                ],
            ),
            (
                CASE_B,
                [
                    "- arrival: 3:08\n",
                    "- margin_minutes: 6\n",
                    "verdict: early (6 minutes to spare)",
                ],
            ),
        ] {
            let tmp = tempfile::tempdir().expect("tempdir");
            let home = role_home(&tmp, id, role);
            let question = format!("{facts_text} Will I make it?");
            let (answer, requests) = ask(
                &tmp,
                &home,
                &question,
                vec![text("Reply written by the model.")],
            )
            .await;
            assert_eq!(answer, "Reply written by the model.", "{id}");
            let system = system_of(&requests[0]);
            assert!(system.contains(FACTS_HEADING), "{id}: {system}");
            for line in lines {
                assert!(system.contains(line), "{id} lacks {line:?}: {system}");
            }
            let offered: Vec<&str> = requests[0]
                .tools
                .iter()
                .flatten()
                .map(|t| t.function.name.as_str())
                .collect();
            assert!(
                offered.contains(&ARRIVAL_TIME_TOOL_NAME),
                "{id}: {offered:?}"
            );
        }
    }
}

/// #13994 critic finding 4: another request in the message reaches the model
/// beside the facts, and its reply is the answer, not a canned verdict.
#[tokio::test]
async fn a_time_question_and_a_text_request_keep_both() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = role_home(&tmp, "izzie", AssistantRole::Personal);
    let question =
        format!("{CASE_A} Will I make it? Text the host my ETA. Also, what's the weather?");
    let reply = "You'll be 5 minutes late. Host text: arriving 11:17. I have no weather tool.";
    let (answer, requests) = ask(&tmp, &home, &question, vec![text(reply)]).await;
    assert_eq!(answer, reply);
    assert!(system_of(&requests[0]).contains("- arrival: 11:17\n"));
    let user = requests[0]
        .messages
        .iter()
        .rev()
        .find(|m| m.role == "user")
        .and_then(|m| m.content.clone())
        .unwrap_or_default();
    assert!(user.contains("Text the host my ETA"), "{user}");
    assert!(user.contains("what's the weather?"), "{user}");
}

/// #13994 critic finding 3: this phrasing missed the matcher on 37736c7458.
#[tokio::test]
async fn am_i_going_to_be_late_gets_the_fact_block() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = role_home(&tmp, "izzie", AssistantRole::Personal);
    let question = "My train arrives at 10:53. It's a 24-minute walk to my 11:12 appointment. \
                    Am I going to be late?";
    let (_, requests) = ask(&tmp, &home, question, vec![text("Yes.")]).await;
    let system = system_of(&requests[0]);
    assert!(system.contains("- margin_minutes: -5\n"), "{system}");
}

/// The model's own `arrival_time` call reaches the calculation, and a bad
/// call reaches the model as an error it can relay.
#[tokio::test]
async fn the_model_calls_the_tool_and_sees_the_result_or_the_error() {
    for (args, says) in [
        (
            json!({ "leave": "2:47", "travel_minutes": 21, "appointment": "3:14" }),
            "\"arrival\":\"3:08\"",
        ),
        (
            json!({ "leave": "noon", "travel_minutes": 21, "appointment": "3:14" }),
            "is not a clock time",
        ),
    ] {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = role_home(&tmp, "izzie", AssistantRole::Personal);
        let replies = vec![tool_call(ARRIVAL_TIME_TOOL_NAME, args), text("done")];
        let (_, requests) = ask(&tmp, &home, "Will the shuttle get me there?", replies).await;
        assert!(!system_of(&requests[0]).contains(FACTS_HEADING));
        let shown: Vec<String> = requests[1]
            .messages
            .iter()
            .filter(|m| m.role == "tool")
            .filter_map(|m| m.content.clone())
            .collect();
        assert_eq!(shown.len(), 1, "{shown:?}");
        assert!(shown[0].contains(says), "{shown:?}");
    }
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
/// [`fact_block_for`], the path the production turn uses for the
/// `## Computed time facts` block, then each trip through the
/// `arrival_time` tool with both day hints at 1. Every case is recorded as
/// PASS or FAIL by name, and the test fails once at the end with the whole
/// list, so one run shows every case.
/// Test: `tomorrow_placement_never_shifts_the_margin` (this test).
#[tokio::test]
async fn tomorrow_placement_never_shifts_the_margin() {
    // #13994: day-placement acceptance cases, reproduced inline.
    let mut report = Vec::new();
    let mut failed = 0usize;
    for trip in &PLACEMENT_TRIPS {
        for (placement, template) in PLACEMENTS {
            let q = template
                .replace("{X}", trip.leave)
                .replace("{N}", &trip.travel.to_string())
                .replace("{Y}", trip.appointment);
            let block = fact_block_for(AskKind::Ask, Some(AskOrigin::Cli), &q);
            let want = [
                format!("- arrival: {}\n", trip.eta),
                format!("- margin_minutes: {}\n", trip.margin),
                format!("- verdict: {} (", trip.verdict),
            ];
            let missing: Vec<&String> = want.iter().filter(|w| !block.contains(*w)).collect();
            if missing.is_empty() && block.contains(FACTS_HEADING) {
                report.push(format!("PASS matcher {} {placement}", trip.name));
            } else {
                failed += 1;
                report.push(format!(
                    "FAIL matcher {} {placement}: missing {missing:?}; facts {:?}; block {block:?}",
                    trip.name,
                    facts(&q)
                ));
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
            ToolResult::Success { text, .. } => serde_json::from_str::<Value>(&text).ok(),
            ToolResult::Error { .. } => None,
        };
        let ok = got.as_ref().is_some_and(|v| {
            v["arrival"].as_str() == Some(trip.eta)
                && v["margin_minutes"].as_i64() == Some(trip.margin)
                && v["verdict"].as_str() == Some(trip.verdict)
        });
        if ok {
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

/// #13994 delta review: in one sentence, a "tomorrow" between the two clocks
/// is the appointment's day only; d94eefa40e read it as the leave day too.
#[test]
fn tomorrow_between_the_clocks_is_the_appointments_day() {
    let a = arrival_in(
        "i leave at 08:00 and drive 23 hours to my appointment tomorrow at 09:00. \
         will i make it?",
    );
    assert_eq!(
        (a.eta.as_str(), a.margin, a.verdict()),
        ("07:00 the next day", 120, "early")
    );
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

/// Why: #13994 criterion 2 — a reply that contradicts the computed arrival,
/// margin or verdict must not reach the owner as the model wrote it.
/// What: the real ask path, both roles, a scripted model that opposes the
/// computed facts: a wrong arrival time, a wrong margin, a wrong "you'll make
/// it" and a wrong "you're going to be late". Each answer is the reply
/// corrected from the computed facts, with the owner's own times untouched.
/// Test: `an_opposing_reply_is_corrected_from_the_computed_facts` (this test).
#[tokio::test]
async fn an_opposing_reply_is_corrected_from_the_computed_facts() {
    let late = "\n\nChecked against the computed times: arrival 11:17, 5 minutes late.";
    let early = "\n\nChecked against the computed times: arrival 3:08, 6 minutes to spare.";
    let cases = [
        (
            CASE_A,
            "You arrive at 11:09. Your appointment is at 11:12. Host text: running behind, ETA \
             11:09.",
            format!(
                "You arrive at 11:17. Your appointment is at 11:12. Host text: running behind, \
                 ETA 11:17.{late}"
            ),
        ),
        (
            CASE_A,
            "You'll arrive 3 minutes early.",
            format!("You'll arrive 5 minutes late.{late}"),
        ),
        (
            CASE_A,
            "Good news: you'll make it. Host text: see you at 11:12.",
            format!("You will arrive at 11:17, 5 minutes late. Host text: see you at 11:12.{late}"),
        ),
        (
            CASE_B,
            "You're going to be late. Tell them you'll be there at 3:20.",
            format!(
                "You will arrive at 3:08, with 6 minutes to spare. Tell them you'll be there at \
                 3:08.{early}"
            ),
        ),
    ];
    for (id, role) in [
        ("izzie", AssistantRole::Personal),
        ("cto-assistant", AssistantRole::Cto),
    ] {
        for (facts_text, reply, want) in &cases {
            let tmp = tempfile::tempdir().expect("tempdir");
            let home = role_home(&tmp, id, role);
            let question = format!("{facts_text} Will I make it? Text the host my ETA.");
            let (answer, _) = ask(&tmp, &home, &question, vec![text(reply)]).await;
            assert_eq!(&answer, want, "{id}: {reply}");
        }
    }
}

/// #13994 criterion 2: a reply that agrees with the computed facts, restates
/// the owner's own times or another party's delay, or states no time figure,
/// passes unchanged.
#[tokio::test]
async fn an_agreeing_reply_passes_unchanged() {
    for (facts_text, reply) in [
        (
            CASE_A,
            "Your train's confirmed arrival is 10:53, so you arrive at 11:17 for your 11:12 \
             appointment: 5 minutes late. Host text: running 5 minutes late, ETA 11:17.",
        ),
        (
            CASE_B,
            "You'll make it: you arrive at 3:08 with 6 minutes to spare. The shuttle is 15 \
             minutes late, not you.",
        ),
        (CASE_B, "Your appointment is at 3:14. Safe travels."),
    ] {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = role_home(&tmp, "izzie", AssistantRole::Personal);
        let question = format!("{facts_text} Will I make it?");
        let (answer, _) = ask(&tmp, &home, &question, vec![text(reply)]).await;
        assert_eq!(answer, reply);
    }
}
