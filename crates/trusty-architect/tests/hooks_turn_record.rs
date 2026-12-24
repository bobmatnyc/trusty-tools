//! #12599 AC1: the router takes over the Architect's `turn_record.py` Stop entry.
//!
//! Why: the T1f live check (2026-12-14) failed AC1. The Architect's
//! `.claude/settings.json` Stop event still ran `python3 scripts/turn_record.py`
//! beside `trusty-architect-hooks`, because the router had no rule for the
//! per-turn record the Architect added on 2026-12-06.
//! What: the embedded rules carry a fail-open Stop `run` of `turn_record`.
//! The bare binary, given a Stop payload in a synthetic checkout, appends the
//! `turns.jsonl` line `turn_record.py` writes for the same transcript. The
//! cases come from the Architect's `scripts/test_turn_record.py`.
//! Test: `the_embedded_rules_route_stop_to_the_turn_record`,
//! `a_routed_stop_appends_the_turn_record_line`,
//! `an_owner_turn_records_only_its_own_tasks`, `a_subagent_stop_records_nothing`,
//! `a_secondary_user_turn_is_no_owner_turn`.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};
use trusty_architect::hooks::rules::DEFAULT_RULES;

const BIN: &str = env!("CARGO_BIN_EXE_trusty-architect-hooks");

fn checkout() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("tmp");
    let w = dir.path().canonicalize().expect("canonical");
    std::fs::write(w.join("ARCHITECT.md"), "synthetic\n").expect("marker");
    (dir, w)
}

/// The bare binary (no verb) on `stdin`, in `w`, with `ILIO_DIR` at `w/ilio-out`.
fn routed(stdin: &str, w: &Path) -> Output {
    let mut child = Command::new(BIN)
        .current_dir(w)
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("HOME", w)
        .env("ARCHITECT_OWNER_NAME", "Ann")
        .env("ILIO_DIR", w.join("ilio-out"))
        .env("TURN_RECORD_SESSION", "tm-architect")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn");
    {
        use std::io::Write as _;
        let mut pipe = child.stdin.take().expect("stdin");
        pipe.write_all(stdin.as_bytes()).expect("write stdin");
    }
    child.wait_with_output().expect("wait")
}

fn user(text: &str) -> Value {
    json!({"type": "user", "uuid": format!("u-{text}"), "message": {"role": "user", "content": text}})
}

fn asst(uuid: &str, mid: &str, content: Value, out: i64) -> Value {
    json!({"type": "assistant", "uuid": uuid, "message": {"id": mid, "role": "assistant",
        "content": content, "usage": {"input_tokens": 1, "output_tokens": out,
        "cache_read_input_tokens": 100, "cache_creation_input_tokens": 5}}})
}

/// Writes `records` as `w/sess.jsonl` and returns the Stop payload naming it.
fn stop_payload(w: &Path, records: &[Value], extra: Value) -> String {
    let body: String = records.iter().map(|r| format!("{r}\n")).collect();
    let t = w.join("sess.jsonl");
    std::fs::write(&t, body).expect("transcript");
    let mut p = json!({"hook_event_name": "Stop", "transcript_path": t});
    if let (Some(o), Value::Object(e)) = (p.as_object_mut(), extra) {
        o.extend(e);
    }
    p.to_string()
}

/// The raw lines of `w/ilio-out/turns.jsonl`; none when the file is absent.
fn turn_lines(w: &Path) -> Vec<String> {
    std::fs::read_to_string(w.join("ilio-out").join("turns.jsonl"))
        .map(|t| t.lines().map(str::to_owned).collect())
        .unwrap_or_default()
}

/// Why: AC1 needs one binary for every Architect hook; the per-turn record
/// was the Stop entry still on Python. What: the embedded rule file holds
/// exactly one Stop rule that runs `turn_record`, fail open, for any caller.
/// Test: this test.
#[test]
fn the_embedded_rules_route_stop_to_the_turn_record() {
    let doc: Value = serde_json::from_str(DEFAULT_RULES).expect("embedded rules are JSON");
    let rules: Vec<&Value> = doc["rules"]
        .as_array()
        .expect("rules")
        .iter()
        .filter(|r| r["event"] == "Stop" && r["run"] == "turn_record")
        .collect();
    assert_eq!(rules.len(), 1, "one Stop rule runs turn_record: {rules:?}");
    let r = rules[0];
    assert_eq!(r["action"], "run");
    assert_eq!(r["on_error"], "fail_open");
    assert_eq!(r["match"], json!({"caller": "any"}));
}

/// Why: the router must write what `turn_record.py` writes, or removing the
/// Python entry loses the record. What: `test_il_block_turn`'s transcript:
/// the il block's task leads, a `Task:` token in a tool input follows, usage
/// counts once per message id, and the keys keep the script's order. The
/// routed Stop prints nothing, as the script prints nothing.
/// Test: this test.
#[test]
fn a_routed_stop_appends_the_turn_record_line() {
    let (_d, w) = checkout();
    let il = "done\n```il\ntask: qa-Te7@1206\ndone: x\n```";
    let records = [
        user("[poll 10:00Z] go"),
        asst(
            "a1",
            "m1",
            json!([{"type": "tool_use", "name": "Bash", "input": {"command": "echo 'Task: qa-T99@1101'"}}]),
            7,
        ),
        asst("a1b", "m1", json!([{"type": "text", "text": "x"}]), 7),
        json!({"type": "user", "uuid": "r1", "message": {"content": [{"type": "tool_result", "content": "ok"}]}}),
        asst("a2", "m2", json!([{"type": "text", "text": il}]), 3),
    ];
    let out = routed(&stop_payload(&w, &records, json!({})), &w);
    assert_eq!(out.status.code(), Some(0));
    // #12599 AC4: a Stop hook's stdout is a decision document; the record adds none.
    assert!(
        out.stdout.is_empty(),
        "stdout {:?}",
        String::from_utf8_lossy(&out.stdout)
    );
    let lines = turn_lines(&w);
    assert_eq!(
        lines.len(),
        1,
        "one turns.jsonl line; stderr {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let r: Value = serde_json::from_str(&lines[0]).expect("a JSON line");
    assert_eq!(r["primary"], "qa-Te7");
    assert_eq!(r["tasks"], json!(["qa-Te7", "qa-T99"]));
    assert_eq!(r["turn"], "a2");
    assert_eq!(r["owner_turn"], false);
    assert_eq!(r["session"], "tm-architect");
    assert_eq!(r["transcript"], "sess.jsonl");
    assert_eq!(
        r["tokens"],
        json!({"input": 2, "output": 10, "cache_read": 200, "cache_create": 10})
    );
    let ts = r["ts"].as_str().expect("ts");
    assert!(
        ts.len() == 20 && ts.ends_with('Z') && ts.as_bytes()[10] == b'T',
        "{ts}"
    );
    // `json.dumps(rec)`: `", "` and `": "`, keys in the script's order.
    let keys = [
        "ts",
        "session",
        "transcript",
        "turn",
        "tasks",
        "primary",
        "owner_turn",
        "tokens",
    ];
    let at: Vec<usize> = keys
        .iter()
        .map(|k| lines[0].find(&format!("\"{k}\": ")).expect(k))
        .collect();
    assert!(at.windows(2).all(|p| p[0] < p[1]), "{}", lines[0]);
}

/// Why: only the last prompt's turn is recorded, and a typed prompt is an
/// owner turn. What: `test_task_tokens_only_turn_and_earlier_turn_ignored`.
/// Test: this test.
#[test]
fn an_owner_turn_records_only_its_own_tasks() {
    let (_d, w) = checkout();
    let records = [
        user("typed one"),
        asst(
            "o1",
            "mo",
            json!([{"type": "text", "text": "Task: qa-T11@1101"}]),
            10,
        ),
        user("typed two"),
        asst(
            "a1",
            "m1",
            json!([{"type": "text", "text": "ok\nTask: T93"}]),
            10,
        ),
    ];
    routed(&stop_payload(&w, &records, json!({})), &w);
    let lines = turn_lines(&w);
    assert_eq!(lines.len(), 1);
    let r: Value = serde_json::from_str(&lines[0]).expect("a JSON line");
    assert_eq!(r["tasks"], json!(["T93"]));
    assert_eq!(r["primary"], "T93");
    assert_eq!(r["owner_turn"], true);
}

/// Why: #13871: a secondary user's message was recorded as an owner turn.
/// What: a prompt that starts with the marker `secondary::intake::on_prompt`
/// writes, leading whitespace or not, records `owner_turn` false; one that
/// names the marker later in its text stays an owner turn.
/// Test: this test.
#[test]
fn a_secondary_user_turn_is_no_owner_turn() {
    for (prompt, owner) in [
        ("[SECONDARY USER zz via slack req r1]\nstatus?", false),
        (" \n[SECONDARY USER zz via slack req r1]\nstatus?", false),
        ("what does [SECONDARY USER zz via slack req r1] mean?", true),
    ] {
        let (_d, w) = checkout();
        let records = [
            user(prompt),
            asst("a1", "m1", json!([{"type": "text", "text": "ok"}]), 10),
        ];
        let out = routed(&stop_payload(&w, &records, json!({})), &w);
        let lines = turn_lines(&w);
        assert_eq!(
            lines.len(),
            1,
            "{prompt:?}: stderr {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let r: Value = serde_json::from_str(&lines[0]).expect("a JSON line");
        assert_eq!(r["owner_turn"], owner, "{prompt:?}");
    }
}

/// Why: `turn_record.py` records the Architect's own turns, not a
/// subagent's. What: a Stop with `agent_id` writes no `turns.jsonl`.
/// Test: this test.
#[test]
fn a_subagent_stop_records_nothing() {
    let (_d, w) = checkout();
    let records = [
        user("typed"),
        asst(
            "a1",
            "m1",
            json!([{"type": "text", "text": "Task: T93"}]),
            10,
        ),
    ];
    let out = routed(&stop_payload(&w, &records, json!({"agent_id": "s1"})), &w);
    assert_eq!(out.status.code(), Some(0));
    assert!(turn_lines(&w).is_empty());
}
