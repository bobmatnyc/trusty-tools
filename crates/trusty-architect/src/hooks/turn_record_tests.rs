//! Unit tests for the `turn_record.py` port (#12599): the il-block and id
//! grammar, and the fail-open arms.

use std::path::Path;

use super::{Context, il_task, run};

fn ctx<'a>(
    dir: &'a Path,
    env: &'a dyn Fn(&str) -> Option<String>,
    pane: &'a dyn Fn(&str) -> Option<String>,
) -> Context<'a> {
    Context {
        env,
        cwd: dir,
        dir,
        now: 1_796_574_600.5,
        pane_session: pane,
    }
}

/// Why: the il block's `task:` names the turn's primary task. What: the last
/// block wins, its first `task:` line decides, the id is cut at its grammar,
/// and an unclosed or unspaced fence is no block. Test: this test.
#[test]
fn il_task_reads_the_last_closed_block() {
    let cases = [
        ("```il\ntask: qa-Te7@1206\n```", Some("qa-Te7")),
        ("```il \t\ntask:  T93x\n```", Some("T93x")),
        ("```il\ntask: T9a7bc\n```", Some("T9a7b")),
        ("```il\ntask: qa-T1\n```", None),
        ("```il\nnext: x\ntask: zz\ntask: qa-Te7\n```", None),
        (
            "```il\ntask: qa-Te7\n```\n```il\ntask: T93\n```",
            Some("T93"),
        ),
        ("```il\ntask: qa-Te7\n", None),
        ("```ilx\ntask: qa-Te7\n```", None),
        ("```il task: qa-Te7```", None),
        ("no block", None),
    ];
    for (text, want) in cases {
        assert_eq!(il_task(text).as_deref(), want, "{text:?}");
    }
}

/// Why: the script fails open: any error writes nothing and exits 0. What:
/// stdin that is not JSON, a missing transcript, and a transcript with no
/// assistant record each write no `turns.jsonl`; the first two keep their
/// error. Test: this test.
#[test]
fn errors_and_empty_turns_write_nothing() {
    let dir = tempfile::tempdir().expect("tmp");
    let d = dir.path();
    let env = |_: &str| None::<String>;
    let pane = |_: &str| None::<String>;
    let c = ctx(d, &env, &pane);
    let out = run(b"not json", &c);
    assert!(out.error.is_some() && out.stdout.is_empty());
    let out = run(br#"{"transcript_path": "absent.jsonl"}"#, &c);
    assert!(out.error.is_some());
    std::fs::write(d.join("t.jsonl"), "not json\n{broken\n").expect("write");
    let out = run(br#"{"transcript_path": "t.jsonl"}"#, &c);
    assert_eq!(out.error, None);
    assert!(!d.join("turns.jsonl").exists());
}

/// Why: with no `TURN_RECORD_SESSION`, the session is the pane's tmux
/// session, else `tm-architect`. What: both arms, on a one-turn transcript.
/// Test: this test.
#[test]
fn the_session_comes_from_the_pane_else_the_default() {
    let dir = tempfile::tempdir().expect("tmp");
    let d = dir.path();
    let turn = concat!(
        r#"{"type": "user", "message": {"content": "hi"}}"#,
        "\n",
        r#"{"type": "assistant", "uuid": "a1", "message": {"id": "m1", "content": "ok"}}"#,
        "\n"
    );
    std::fs::write(d.join("t.jsonl"), turn).expect("write");
    let payload = br#"{"transcript_path": "t.jsonl"}"#;
    let pane_env = |k: &str| (k == "TMUX_PANE").then(|| "%3".to_owned());
    let pane = |p: &str| (p == "%3").then(|| "tm-other\n".to_owned());
    assert_eq!(run(payload, &ctx(d, &pane_env, &pane)).error, None);
    let no_env = |_: &str| None::<String>;
    assert_eq!(run(payload, &ctx(d, &no_env, &pane)).error, None);
    let text = std::fs::read_to_string(d.join("turns.jsonl")).expect("turns");
    let sessions: Vec<String> = text
        .lines()
        .map(|l| {
            let v: serde_json::Value = serde_json::from_str(l).expect("json");
            v["session"].as_str().unwrap_or_default().to_owned()
        })
        .collect();
    assert_eq!(sessions, ["tm-other", "tm-architect"]);
    assert!(text.starts_with("{\"ts\": \"2026-12-06T"), "{text}");
}
