//! Coverage for the transcript filter and the redaction pass (#12739).

use super::super::test_secrets::{SEEDED, prompt_log_with_secrets, transcript_with_secrets};
use super::*;

/// Synthetic transcript with one record of every shape a real one carries.
const FIXTURE: &str = include_str!("testdata/transcript.jsonl");

#[test]
fn transcript_keeps_only_user_and_assistant_text() {
    let body = transcript_body(FIXTURE);
    for kept in [
        "USER_PROMPT_MARKER",
        "ASSISTANT_TEXT_MARKER",
        "USER_ARRAY_TEXT_MARKER",
    ] {
        assert!(body.contains(kept), "{kept} missing from:\n{body}");
    }
    for dropped in [
        "QUEUE_MARKER",
        "ATTACHMENT_MARKER",
        "ATTACHMENT_STDOUT_MARKER",
        "THINKING_MARKER",
        "TOOL_INPUT_MARKER",
        "TOOL_RESULT_MARKER",
        "TOOL_USE_RESULT_MARKER",
        "SNAPSHOT_MARKER",
        "SYSTEM_MARKER",
        "NONJSON_MARKER",
        "/work",
        // M2: synthetic records and command echo.
        "META_MARKER",
        "COMPACT_SUMMARY_MARKER",
        "LOCAL_STDOUT_MARKER",
        "BASH_STDOUT_MARKER",
        "COMMAND_NAME_MARKER",
        "BASH_BLOCK_MARKER",
    ] {
        assert!(!body.contains(dropped), "{dropped} leaked into:\n{body}");
    }
    let lines: Vec<serde_json::Value> = body
        .lines()
        .map(|l| serde_json::from_str(l).expect("each output line is JSON"))
        .collect();
    assert_eq!(lines.len(), 3, "three records carry text");
    assert_eq!(lines[1]["type"], "assistant");
    assert_eq!(lines[1]["model"], "claude-opus-5-5");
    assert_eq!(lines[1]["content"][0]["type"], "text");
    assert_eq!(lines[0]["uuid"], "u-1");
    assert!(lines[0].get("toolUseResult").is_none());
}

#[test]
fn seeded_secret_never_reaches_the_body() {
    let body = transcript_body(&transcript_with_secrets());
    for (kind, _, needle) in SEEDED {
        assert!(!body.contains(needle), "{kind} survived:\n{body}");
    }
    assert!(body.contains("[REDACTED:"), "markers replace the secrets");
    // Both the user and the assistant record of each pair are still there.
    assert_eq!(body.lines().count(), SEEDED.len() * 2);
}

#[test]
fn prompt_log_secret_never_reaches_the_body() {
    let body = prompt_log_with_secrets();
    let out = prompt_log_body(&format!("{body}raw line password=hunter3hunter3\n"));
    for (kind, _, needle) in SEEDED {
        assert!(!out.contains(needle), "{kind} survived:\n{out}");
    }
    assert!(
        !out.contains("hunter3hunter3"),
        "a non-JSON line is redacted too"
    );
    assert_eq!(out.lines().count(), SEEDED.len() + 1);
}

#[test]
fn first_timestamp_skips_records_without_one() {
    assert_eq!(
        first_timestamp("{\"type\":\"x\"}\nnot json\n{\"timestamp\":\"2026-12-03T10:00:00Z\"}\n"),
        Some("2026-12-03T10:00:00Z".to_string())
    );
    assert_eq!(first_timestamp("{}\n"), None);
}
