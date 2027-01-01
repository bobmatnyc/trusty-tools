//! Unit tests for [`super`] — the per-turn ledger hook glue (#12897).

use super::*;
use serde_json::json;
use trusty_mpm::core::turn_ledger::{TurnKind, read_turn_state};
use trusty_mpm::core::turn_ledger_read::list_turns;

/// A Claude config dir holding one agent transcript with two messages, one
/// repeated across lines.
fn agent_transcript() -> (tempfile::TempDir, std::path::PathBuf) {
    let cfg = tempfile::tempdir().expect("config dir");
    let dir = cfg
        .path()
        .join("projects")
        .join("p")
        .join("s1")
        .join("subagents");
    std::fs::create_dir_all(&dir).expect("mkdir");
    let path = dir.join("agent-a1.jsonl");
    let line = |id: &str, stop: &str, out: u64| {
        format!(
            r#"{{"type":"assistant","isSidechain":true,"message":{{"id":"{id}","stop_reason":"{stop}","usage":{{"input_tokens":1,"output_tokens":{out}}}}}}}"#
        )
    };
    let body = [
        line("m-1", "tool_use", 3),
        line("m-1", "tool_use", 3),
        line("m-2", "end_turn", 4),
    ]
    .join("\n");
    std::fs::write(&path, format!("{body}\n")).expect("write");
    (cfg, path)
}

#[test]
fn a_prompt_stores_turn_offset_and_task() {
    let root = tempfile::tempdir().expect("root");
    let payload = json!({"hook_event_name": "UserPromptSubmit", "session_id": "s1"});
    let state = on_prompt_in(root.path(), None, &payload, Some("Task: zz-T00@0101")).expect("ok");
    assert_eq!(state.turn, 1);
    assert_eq!(state.offset, 0);
    assert_eq!(state.task.as_deref(), Some("zz-T00@0101"));
    let state = on_prompt_in(root.path(), None, &payload, None).expect("ok");
    assert_eq!(
        (state.turn, state.task),
        (2, None),
        "an owner prompt has no task"
    );
    assert_eq!(read_turn_state(root.path(), "s1").map(|s| s.turn), Some(2));
}

/// Fail-open: an unsafe session id is an error the caller reports, not a panic.
#[test]
fn a_prompt_with_an_unsafe_session_id_is_an_error() {
    let root = tempfile::tempdir().expect("root");
    let payload = json!({"session_id": "../escape"});
    assert!(on_prompt_in(root.path(), None, &payload, None).is_err());
}

/// Out of scope: a session whose turn-task hook never ran gets no row.
#[test]
fn a_pm_stop_without_a_prompt_writes_no_row() {
    let root = tempfile::tempdir().expect("root");
    let outcome = turn_ledger::record_pm_stop(root.path(), None, "s1", Some("/x.jsonl"));
    assert!(outcome.is_none());
    assert!(list_turns(root.path(), None, 0).rows.is_empty());
}

/// Criterion 3: the blocked first stop writes nothing; the next stop writes
/// the whole agent transcript's rows, one per request, with the bound task.
// #12897: gap — `on_stop` derives `blocked` from process-global state; passed literally here.
#[test]
fn a_blocked_subagent_stop_writes_no_row_and_the_next_writes_its_rows() {
    let root = tempfile::tempdir().expect("root");
    let (cfg, transcript) = agent_transcript();
    let prompt = json!({"session_id": "s1"});
    on_prompt_in(root.path(), None, &prompt, None).expect("turn 1");
    let stdin = json!({
        "hook_event_name": "SubagentStop",
        "session_id": "s1",
        "agent_id": "a1",
        "agent_transcript_path": transcript,
    });
    let blocked = agent_stop_in(
        root.path(),
        Some(cfg.path()),
        &stdin,
        Some("a1"),
        None,
        true,
    );
    assert!(blocked.is_none());
    assert!(list_turns(root.path(), None, 0).rows.is_empty());
    let task = Some("zz-T00@0101");
    let outcome = agent_stop_in(
        root.path(),
        Some(cfg.path()),
        &stdin,
        Some("a1"),
        task,
        false,
    )
    .expect("a row");
    assert!(outcome.written(), "{outcome:?}");
    // #14808: one row per request; these lines carry no requestId, so one per message.
    let rows = list_turns(root.path(), None, 0).rows;
    assert_eq!(rows.len(), 2, "{rows:?}");
    for row in &rows {
        assert_eq!(row.kind, TurnKind::Agent);
        assert_eq!(row.turn, 1, "the PM turn current at the stop");
        assert_eq!(row.agent_id.as_deref(), Some("a1"));
        assert_eq!(row.task.as_deref(), task);
        assert!(row.error.is_none() && !row.incomplete);
    }
    let output: u64 = rows.iter().map(|r| r.tokens.output_tokens).sum();
    assert_eq!(output, 7, "3 once, plus 4");
    assert_eq!(output, outcome.record.tokens.output_tokens);
}
