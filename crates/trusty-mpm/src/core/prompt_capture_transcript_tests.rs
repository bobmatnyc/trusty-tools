//! Tests for [`super`]: the bounded preceding-question read (#9389).

use std::io::Write as _;

use serde_json::json;

use super::*;

fn assistant(blocks: serde_json::Value) -> String {
    json!({ "type": "assistant", "message": { "role": "assistant", "content": blocks } })
        .to_string()
}

fn user(content: serde_json::Value) -> String {
    json!({ "type": "user", "message": { "role": "user", "content": content } }).to_string()
}

fn transcript(lines: &[String]) -> tempfile::NamedTempFile {
    let mut file = tempfile::NamedTempFile::new().expect("temp transcript");
    for line in lines {
        writeln!(file, "{line}").expect("write line");
    }
    file
}

#[test]
fn the_last_assistant_question_is_found() {
    let file = transcript(&[
        user(json!("first prompt")),
        assistant(json!([{ "type": "text", "text": "Old question?" }])),
        user(json!("second prompt")),
        assistant(json!([{ "type": "tool_use", "name": "Bash", "input": {} }])),
        user(json!([{ "type": "tool_result", "content": "ok" }])),
        assistant(json!([{ "type": "text", "text": "Done.\n\nShip it now, or wait?\n\nNotes." }])),
        json!({ "type": "system", "content": "x" }).to_string(),
    ]);
    let tail = preceding_question(file.path(), "the current prompt").expect("read");
    assert_eq!(tail.question.as_deref(), Some("Ship it now, or wait?"));
    assert!(tail.len > 0);
}

#[test]
fn an_ask_user_question_call_is_the_question() {
    let ask = json!([{ "type": "tool_use", "name": "AskUserQuestion",
        "input": { "questions": [{ "question": "Which option?" }] } }]);
    let file = transcript(&[user(json!("p")), assistant(ask)]);
    let tail = preceding_question(file.path(), "the current prompt").expect("read");
    assert_eq!(tail.question.as_deref(), Some("Which option?"));
}

#[test]
fn a_statement_or_an_earlier_prompt_is_no_question() {
    let file = transcript(&[assistant(json!([{ "type": "text", "text": "All done." }]))]);
    assert_eq!(
        preceding_question(file.path(), "the current prompt")
            .expect("read")
            .question,
        None
    );
    let file = transcript(&[
        assistant(json!([{ "type": "text", "text": "Old?" }])),
        user(json!([{ "type": "text", "text": "typed" }])),
    ]);
    assert_eq!(
        preceding_question(file.path(), "the current prompt")
            .expect("read")
            .question,
        None
    );
}

#[test]
fn the_question_is_cut_to_its_cap() {
    let long = format!("{}?", "é".repeat(QUESTION_MAX_CHARS * 2));
    let file = transcript(&[assistant(json!([{ "type": "text", "text": long }]))]);
    let question = preceding_question(file.path(), "the current prompt")
        .expect("read")
        .question;
    assert_eq!(
        question.map(|q| q.chars().count()),
        Some(QUESTION_MAX_CHARS)
    );
}

/// A question older than the tail window is not seen: the read is bounded.
#[test]
fn the_read_is_bounded_to_the_tail() {
    let filler = assistant(json!([{ "type": "tool_use", "name": "Bash", "input": {
        "pad": "x".repeat(1024) } }]));
    let count = (TRANSCRIPT_TAIL_BYTES / 1024) as usize + 8;
    let mut lines = vec![assistant(json!([{ "type": "text", "text": "Far back?" }]))];
    lines.extend(std::iter::repeat_n(filler, count));
    let file = transcript(&lines);
    let tail = preceding_question(file.path(), "the current prompt").expect("read");
    assert!(tail.len > TRANSCRIPT_TAIL_BYTES);
    assert_eq!(tail.question, None);
    // The same question inside the window is found.
    let file = transcript(&lines[..2]);
    let near = preceding_question(file.path(), "the current prompt")
        .expect("read")
        .question;
    assert_eq!(near.as_deref(), Some("Far back?"));
}

#[test]
fn a_missing_transcript_is_an_error() {
    let dir = tempfile::tempdir().expect("dir");
    assert!(preceding_question(&dir.path().join("gone.jsonl"), "p").is_err());
}

/// Claude Code may write the submitted prompt before the hook runs; the
/// question before it is still found (#9389 critic round).
#[test]
fn the_current_prompt_already_in_the_transcript_is_passed_over() {
    let file = transcript(&[
        user(json!("earlier prompt")),
        assistant(json!([{ "type": "text", "text": "Merge now or wait?" }])),
        user(json!("merge now")),
    ]);
    let tail = preceding_question(file.path(), "merge now").expect("read");
    assert_eq!(tail.question.as_deref(), Some("Merge now or wait?"));
    // A text-block prompt is matched too.
    let file = transcript(&[
        assistant(json!([{ "type": "text", "text": "Which one?" }])),
        user(json!([{ "type": "text", "text": "the second" }])),
    ]);
    let tail = preceding_question(file.path(), "the second").expect("read");
    assert_eq!(tail.question.as_deref(), Some("Which one?"));
    // A different trailing prompt still ends the walk.
    let tail = preceding_question(file.path(), "something else").expect("read");
    assert_eq!(tail.question, None);
}
