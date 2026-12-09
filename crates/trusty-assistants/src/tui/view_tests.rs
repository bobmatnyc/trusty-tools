//! Tests of the terminal view model (#12453 I6). The fixture-driven ones live
//! in `tests/tui_contract.rs`.

use super::*;
use crate::tui::model::{Turn, WorkStep};

fn texts(lines: &[ViewLine]) -> Vec<String> {
    lines.iter().map(|l| l.text.clone()).collect()
}

#[test]
fn durations_read_as_the_page_writes_them() {
    assert_eq!(took(0.0), "1s");
    assert_eq!(took(1499.0), "1s");
    assert_eq!(took(1500.0), "2s");
    assert_eq!(took(59_000.0), "59s");
    assert_eq!(took(60_000.0), "1m 00s");
    assert_eq!(took(125_400.0), "2m 05s");
}

#[test]
fn control_characters_never_reach_the_terminal() {
    assert_eq!(clean("a\x1b]8;;x\x07b\tc"), "a ]8;;x b    c");
    let turn = Turn {
        turn_id: "t".into(),
        text: "hi".into(),
        result: Some("ok\x1b[2J".into()),
        worked_ms: Some(10.0),
        state: "done".into(),
        ..Turn::default()
    };
    assert!(
        turn_lines(&turn, "A\x1b", false)
            .iter()
            .all(|l| !l.text.contains('\x1b'))
    );
}

#[test]
fn a_streaming_turn_shows_working_and_its_running_step() {
    let turn = Turn {
        turn_id: "t".into(),
        text: "hi".into(),
        state: "open".into(),
        work: vec![
            WorkStep {
                kind: "text".into(),
                text: Some("Looking.".into()),
                ms: None,
            },
            WorkStep {
                kind: "running".into(),
                ..WorkStep::default()
            },
        ],
        result: Some(String::new()),
        ..Turn::default()
    };
    let lines = texts(&turn_lines(&turn, "A", true));
    assert_eq!(
        lines,
        [
            "hi",
            "A",
            "▾ Working…",
            "    Looking.",
            "    Tool step 1 · running (content hidden)",
            ""
        ]
    );
}

#[test]
fn a_failed_turn_says_why_and_an_old_turn_shows_its_reply() {
    let turn = Turn {
        turn_id: "t".into(),
        text: "hi".into(),
        reply: "the whole reply".into(),
        state: "failed".into(),
        error: Some("console down".into()),
        ..Turn::default()
    };
    let lines = texts(&turn_lines(&turn, "A", true));
    assert_eq!(
        lines,
        [
            "hi",
            "A",
            "▾ Worked",
            "    No tool steps reported",
            "the whole reply",
            "failed: console down",
            ""
        ]
    );
}

#[test]
fn only_same_origin_api_paths_become_links() {
    assert_eq!(safe_path("/api/x"), Some("/api/x"));
    assert_eq!(safe_path("https://elsewhere.example/x"), None);
    assert_eq!(safe_path("/api/x\x1b"), None);
}
