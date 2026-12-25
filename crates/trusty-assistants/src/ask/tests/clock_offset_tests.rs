//! An offset from a clock time is calculated in code, with its day (#14110).
//!
//! What: whole asks show the calculated answer and no model request, or, for
//! each near miss, the model's own answer. The grammar and the calculation
//! have their own tables.
//! Test: this module IS the test surface.

use std::sync::Arc;

use super::attachments_input_tests::{SESSION, upload};
use super::{Scripted, empty_servers, instance, text};
use crate::ask::code_command::clock_offset::answer;
use crate::ask::owner_turns::{WINDOW_FORMAT_NOTE, WINDOW_NAME_REQUEST};
use crate::ask::{AskEngine, FilesSession};
use crate::assistants::AssistantHome;

const MODEL: &str = "Answer of the model.";

fn engine(home: &AssistantHome, tmp: &tempfile::TempDir, llm: &Arc<Scripted>) -> AskEngine {
    AskEngine::new(home.clone(), llm.clone()).with_mcp_config(empty_servers(tmp))
}

/// Ask `question` in a new home: the answer and the number of model requests.
async fn asked(question: &str) -> (String, usize) {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let llm = Arc::new(Scripted::new(vec![text(MODEL)]));
    let answer = engine(&home, &tmp, &llm).ask(question).await.unwrap();
    (answer, llm.requests().len())
}

/// Criterion 1, bare and as the chat window sends it.
#[tokio::test]
async fn before_midnight_is_answered_without_the_model() {
    let window = format!("30 minutes before 00:10{WINDOW_FORMAT_NOTE}{WINDOW_NAME_REQUEST}");
    for question in ["30 minutes before 00:10", window.as_str()] {
        let (answer, requests) = asked(question).await;
        assert_eq!(
            answer,
            "23:40 on the previous day. That is 30 minutes before 00:10."
        );
        assert_eq!(requests, 0);
    }
}

/// Criterion 2.
#[tokio::test]
async fn after_midnight_is_answered_without_the_model() {
    for question in [
        "What time is 30 minutes after 23:50?",
        "What is 23:50 plus 30 minutes, and which day?",
    ] {
        let (answer, requests) = asked(question).await;
        assert!(
            answer.starts_with("00:20 on the next day. That is 30 minutes after 23:50."),
            "{question}: {answer}"
        );
        assert_eq!(requests, 0, "{question}");
    }
}

/// A near miss reaches the model, and its answer stands unchanged.
#[tokio::test]
async fn an_unclear_message_is_left_to_the_model() {
    for question in [
        "What time is it in 20 minutes?",
        "Is the train 30 minutes before 00:10?",
        "30 minutes before 25:10",
    ] {
        let (answer, requests) = asked(question).await;
        assert_eq!(answer, MODEL, "{question}");
        assert_eq!(requests, 1, "{question}");
    }
}

/// After the assistant's own question a bare offset is the owner's reply to
/// it; the same offset asked as a question is still calculated.
#[tokio::test]
async fn a_bare_reply_to_a_question_is_left_to_the_model() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let llm = Arc::new(Scripted::new(vec![
        text("When should I remind you?"),
        text("For which day?"),
    ]));
    let engine = engine(&home, &tmp, &llm);
    engine.ask("The launch is tonight.").await.unwrap();
    let answer = engine.ask("30 minutes before 00:10").await.unwrap();
    assert!(!answer.contains("23:40"), "{answer}");
    assert_eq!(llm.requests().len(), 2);
    let answer = engine
        .ask("What is 30 minutes before 00:10?")
        .await
        .unwrap();
    assert!(answer.starts_with("23:40 on the previous day."), "{answer}");
    // A calculated answer asks nothing, so the bare form is calculated now.
    let answer = engine.ask("45 minutes before 00:10").await.unwrap();
    assert!(answer.starts_with("23:25 on the previous day."), "{answer}");
    assert_eq!(llm.requests().len(), 2);
}

/// Only the model reads an attached file.
#[tokio::test]
async fn a_turn_with_a_file_is_left_to_the_model() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let file = upload(&home, "a.txt", b"hi");
    let llm = Arc::new(Scripted::new(vec![text(MODEL)]));
    let answer = engine(&home, &tmp, &llm)
        .with_files_session(Some(FilesSession::parse(SESSION).unwrap()))
        .with_attachments(vec![file])
        .ask("30 minutes before 00:10")
        .await
        .unwrap();
    assert!(!answer.contains("23:40"), "{answer}");
    assert_eq!(llm.requests().len(), 1);
}

#[test]
fn the_time_and_the_day_are_calculated() {
    for (question, expected) in [
        ("30 minutes before 00:10", "23:40 on the previous day."),
        ("10 minutes before 00:10", "00:00 on the same day."),
        ("10 minutes after 23:50", "00:00 on the next day."),
        ("9 minutes after 23:50", "23:59 on the same day."),
        ("25 hours before 00:10", "23:10 2 days earlier."),
        ("48 hours after 13:00", "13:00 2 days later."),
        ("30 min before 08:05", "07:35 on the same day."),
        // 12-hour times: 12 am is midnight, 12 pm is noon.
        (
            "30 minutes before 12:10 am",
            "11:40 pm on the previous day.",
        ),
        ("30 Minutes before 12:10 PM", "11:40 am on the same day."),
        ("45 minutes after 11:30 p.m.", "12:15 am on the next day."),
        (
            "1 hour and 30 minutes later than 11 pm",
            "12:30 am on the next day.",
        ),
        // No am/pm, but the same answer in both halves of the day.
        ("30 minutes before 5:00", "4:30 on the same day."),
        ("What’s 23:50 + 2 hours?", "01:50 on the next day."),
        (
            "Calculate 00:10 minus 30 minutes.",
            "23:40 on the previous day.",
        ),
        (
            "When is 30 minutes earlier than 00:10",
            "23:40 on the previous day.",
        ),
    ] {
        let got = answer(question, false).unwrap_or_default();
        assert!(got.starts_with(expected), "{question}: {got}");
    }
    let got = answer("45 minutes after 11:30 p.m.", false).unwrap_or_default();
    assert!(got.contains("That is 45 minutes after 11:30 pm."), "{got}");
}

/// Whether the answer to `question` says that no clock change is counted.
fn notes_clock_change(question: &str) -> bool {
    let got = answer(question, false).unwrap_or_else(|| panic!("{question}: not taken"));
    got.ends_with(" This counts clock time only, not a daylight saving change.")
}

#[test]
fn a_span_that_ends_in_the_change_hours_says_so() {
    for question in [
        "2 hours after 23:30",
        "2 hours before 03:30",
        "30 minutes after 02:15",
        // The first and the last minute.
        "30 minutes after 00:30",
        "30 minutes before 03:30",
        // No am/pm: it can be 3:30 at night.
        "1 hour before 3:30",
    ] {
        assert!(notes_clock_change(question), "{question}");
    }
}

#[test]
fn a_span_through_the_change_hours_says_so() {
    for question in [
        "6 hours after 23:00",
        "4 hours before 04:30",
        "24 hours after 12:00 pm",
    ] {
        assert!(notes_clock_change(question), "{question}");
    }
}

#[test]
fn a_span_outside_the_change_hours_says_nothing() {
    for question in [
        "30 minutes before 00:10",
        "30 minutes after 23:50",
        "29 minutes after 00:30",
        "29 minutes before 03:30",
        "30 minutes after 2:15 pm",
        "20 hours after 03:30",
    ] {
        assert!(!notes_clock_change(question), "{question}");
    }
}

#[test]
fn unclear_messages_are_not_taken() {
    for question in [
        // No clock time, or two.
        "in 20 minutes",
        "30 minutes before the meeting",
        "30 minutes before 5",
        "30 minutes before 00:10 or 00:20",
        "30 minutes between 23:50 and 00:20",
        "23:50 - 30 minutes",
        // Quoted, or part of another request.
        "\"30 minutes before 00:10\"",
        "What does \"30 minutes before 00:10\" mean?",
        "Set an alarm 30 minutes before 00:10",
        "Add 30 minutes to 23:50",
        "I leave 30 minutes before 00:10. Will I make it?",
        // A date or a zone: daylight saving could change the time.
        "30 minutes before 00:10 UTC",
        "30 minutes before 00:10 tomorrow",
        "3 hours after 00:30 on March 8",
        // The day or the hour depends on am or pm.
        "30 minutes before 12:10",
        "2 hours after 11:30",
        "3 hours after 10:00",
        // No such time.
        "30 minutes before 24:10",
        "30 minutes before 10:75",
        "30 minutes before 13:10 pm",
        "30 minutes before 0:10 am",
        "99999 minutes before 00:10",
    ] {
        assert_eq!(answer(question, false), None, "{question}");
    }
}
