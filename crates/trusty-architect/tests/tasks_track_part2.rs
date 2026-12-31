//! Parity of `tasks::track` part 2 with the frozen scripts (#12292, W3d1).
//!
//! Every expected value was printed by Python 3 running `task_events.py`,
//! `task_tokens.py`, `task_movement.py`, `task_progress.py`, `track_gh.py`,
//! `track_events.py`, `dashboard_tasks.py` and `task_ingest.py` on the same
//! synthetic fixtures; no real task text. Large expectations live in
//! `tests/fixtures/tasks_track/`. `sqlite3` and `git` come from the host.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use trusty_architect::tasks::timeline::Timeline;
use trusty_architect::tasks::track::annotate::{Movement, MovementInputs, OnAdjust};
use trusty_architect::tasks::track::dash_ctx::{Ctx, DashDocs, enc, tm_workspaces};
use trusty_architect::tasks::track::event_store::{EventStore, parse_message};
use trusty_architect::tasks::track::events::Event;
use trusty_architect::tasks::track::gh_run;
use trusty_architect::tasks::track::resolve::{Message, Resolver};
use trusty_architect::tasks::track::shadow::{EventRow, ShadowRoot, record};
use trusty_architect::tasks::track::token_ledger::TokenLedger;

// See #10248: stubs go through the crate's one ETXTBSY-safe writer.
mod exec_stub;

type Clock = Arc<Mutex<f64>>;

fn clock_fn(c: &Clock) -> Box<dyn Fn() -> f64 + Send + Sync> {
    let c = Arc::clone(c);
    Box::new(move || *c.lock().expect("clock"))
}

fn w(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, text).expect("write");
}

fn append(path: &Path, text: &str) {
    use std::io::Write as _;
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(path)
        .expect("open");
    f.write_all(text.as_bytes()).expect("append");
}

/// Pin a file's write time to `t` epoch seconds.
fn set_mtime(path: &Path, t: u64) {
    let when = std::time::UNIX_EPOCH + std::time::Duration::from_secs(t);
    std::fs::File::options()
        .write(true)
        .open(path)
        .and_then(|f| f.set_modified(when))
        .expect("set mtime");
}

fn fixture(name: &str) -> Value {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/tasks_track")
        .join(name);
    serde_json::from_slice(&std::fs::read(p).expect("fixture")).expect("fixture json")
}

fn evs(list: &[Event]) -> Value {
    Value::Array(
        list.iter()
            .map(|e| json!([e.at, e.kind, e.src, e.text, e.pct]))
            .collect(),
    )
}

fn parse(s: &str) -> Value {
    serde_json::from_str(s).expect("expected json")
}

fn sh(sql_db: &Path, sql: &str) {
    let ok = Command::new("sqlite3")
        .arg(sql_db)
        .arg(sql)
        .status()
        .expect("sqlite3");
    assert!(ok.success(), "sqlite3 {sql}");
}

#[test]
fn parse_message_matches_python() {
    let cases: [(&str, &str, &str); 9] = [
        (
            r#"{"ts":"2026-11-20T10:00:00Z","text":"relay Task: aq-T0b@1120 go"}"#,
            "relay",
            r#"[["aq-T0b", 1795168800, "relay", "relay", "relay Task: aq-T0b@1120 go", null]]"#,
        ),
        (
            r#"{"ts":"2026-11-20T11:00:00Z","text":"working\nTask: aq-T0b@1120 | done: opened PR #45 | pct: 40"}"#,
            "report",
            r#"[["aq-T0b", 1795172400, "handback", "pm", "opened PR #45", 40]]"#,
        ),
        (
            r#"{"ts":"2026-11-20T11:00:00Z","text":"Task: aq-T0b and Task: T93 and Task: aq-T0b"}"#,
            "report",
            r#"[["aq-T0b", 1795172400, "report", "pm", "Task: aq-T0b and Task: T93 and Task: aq-T0b", null], ["T93", 1795172400, "report", "pm", "Task: aq-T0b and Task: T93 and Task: aq-T0b", null]]"#,
        ),
        (
            r#"{"ts":"2026-11-20T11:00:00Z","text":"Task: T93 | pct: 7"}"#,
            "report",
            r#"[["T93", 1795172400, "handback", "pm", "Task: T93 | pct: 7", 7]]"#,
        ),
        (
            r#"{"ts":"2026-11-20T11:00:00Z","text":"Task: T93 | pct: 7"}"#,
            "relay",
            r#"[["T93", 1795172400, "relay", "relay", "Task: T93 | pct: 7", null]]"#,
        ),
        (r#"{"ts":"bad","text":"Task: T93"}"#, "report", "[]"),
        (
            r#"{"ts":"2026-11-20T11:00:00Z","text":5,"x":"Task:"}"#,
            "report",
            "[]",
        ),
        (
            r#"{"ts":"2026-11-20T11:00:00Z","text":"no tag"}"#,
            "report",
            "[]",
        ),
        (r#"["Task:"]"#, "relay", "[]"),
    ];
    for (line, kind, want) in cases {
        let got: Vec<Value> = parse_message(line.as_bytes(), kind)
            .into_iter()
            .map(|(id, e)| json!([id, e.at, e.kind, e.src, e.text, e.pct]))
            .collect();
        assert_eq!(Value::Array(got), parse(want), "{line}");
    }
}

#[test]
fn event_store_matches_python() {
    let tmp = tempfile::tempdir().expect("tmp");
    let (inbox, led) = (tmp.path().join("inbox"), tmp.path().join("led"));
    w(
        &inbox.join("relays.jsonl"),
        "{\"ts\":\"2026-11-20T10:00:00Z\",\"text\":\"relay Task: aq-T0b@1120 go\"}\n{\"ts\":\"2026-11-01T10:00:00Z\",\"text\":\"Task: aq-T0b old\"}\n",
    );
    w(
        &inbox.join("mcp-replies.jsonl"),
        "{\"ts\":\"2026-11-20T10:05:00Z\",\"text\":\"Task: T93 reply\"}\n",
    );
    let hb = "{\"ts\":\"2026-11-20T11:00:00Z\",\"text\":\"working\\nTask: aq-T0b@1120 | done: opened PR #45 | pct: 40\"}\n";
    w(&inbox.join("pm-messages.jsonl"), hb);
    w(
        &inbox.join("mcp-messages.jsonl"),
        &format!(
            "{hb}{{\"ts\":\"2026-11-20T11:30:00Z\",\"text\":\"Task: aq-T0b and Task: T93\"}}\n{{\"ts\":\"2026-11-20T11:40:00Z\",\"te"
        ),
    );
    w(
        &led.join("log.jsonl"),
        "{\"ev\":\"open\",\"id\":\"aq-T0b\",\"t\":\"2026-11-19T12:00Z\",\"note\":\"start\"}\n{\"ev\":\"update\",\"id\":\"aq-T0b\",\"t\":\"2026-11-20T09:00Z\",\"note\":\"PR #45 merged\"}\n",
    );
    w(
        &led.join("log-20261101.jsonl"),
        "{\"ev\":\"update\",\"id\":\"aq-T0b\",\"t\":\"2026-11-19T13:00Z\",\"note\":\"aged\"}\n",
    );
    w(
        &led.join("log-20261119.jsonl"),
        "{\"ev\":\"done\",\"id\":\"aq-T0b\",\"t\":\"2026-11-19T20:00Z\"}\n{\"ev\":\"open\",\"id\":\"aq-T0b\",\"t\":\"2026-11-19T21:00Z\"}\n",
    );
    w(
        &led.join("notes.jsonl"),
        "{\"ev\":\"open\",\"id\":\"aq-T0b\",\"t\":\"2026-11-19T21:00Z\"}\n",
    );
    let clock: Clock = Arc::new(Mutex::new(1_795_176_000.0));
    let led2 = led.clone();
    let mut store = EventStore::new(
        &inbox,
        Box::new(move || vec![("s1".to_owned(), led2.clone())]),
        clock_fn(&clock),
    );
    assert_eq!(store.refresh(), 1);
    assert_eq!(
        evs(&store.events_for("aq-T0b")),
        parse(
            r#"[[1795089600, "ledger_open", "ledger:s1", "start", null], [1795118400, "ledger_done", "ledger:s1", "", null], [1795122000, "ledger_open", "ledger:s1", "", null], [1795165200, "ledger_update", "ledger:s1", "PR #45 merged", null], [1795168800, "relay", "relay", "relay Task: aq-T0b@1120 go", null], [1795172400, "handback", "pm", "opened PR #45", 40], [1795174200, "report", "pm", "Task: aq-T0b and Task: T93", null]]"#
        )
    );
    let t93 = r#"[[1795169100, "relay", "relay", "Task: T93 reply", null], [1795174200, "report", "pm", "Task: aq-T0b and Task: T93", null]]"#;
    assert_eq!(evs(&store.events_for("T93")), parse(t93));
    assert_eq!(
        trusty_architect::tasks::track::events::incarnation_floor(&store.events_for("aq-T0b")),
        Some(1_795_122_000)
    );
    append(
        &inbox.join("mcp-messages.jsonl"),
        "xt\":\"Task: T93 late\"}\n",
    );
    assert_eq!(store.refresh(), 1, "re-stat is throttled for CHECK_S");
    *clock.lock().expect("clock") += 10.0;
    assert_eq!(store.refresh(), 2);
    assert_eq!(
        evs(&store.events_for("T93")),
        parse(
            r#"[[1795169100, "relay", "relay", "Task: T93 reply", null], [1795174200, "report", "pm", "Task: aq-T0b and Task: T93", null], [1795174800, "report", "pm", "Task: T93 late", null]]"#
        )
    );
}

const MAIN: [&str; 9] = [
    r#"{"type":"user","timestamp":"2026-11-20T10:00:00Z","message":{"role":"user","content":"Task: aq-T0b@1120 do it"}}"#,
    r#"{"type":"assistant","timestamp":"2026-11-20T10:01:00Z","effort":"high","message":{"id":"m1","usage":{"input_tokens":10,"output_tokens":20,"cache_creation_input_tokens":100,"cache_read_input_tokens":1000,"output_tokens_details":{"thinking_tokens":5}}}}"#,
    r#"{"type":"assistant","timestamp":"2026-11-20T10:01:00Z","effort":"high","message":{"id":"m1","usage":{"input_tokens":10,"output_tokens":20,"cache_creation_input_tokens":100,"cache_read_input_tokens":1000}}}"#,
    r#"{"type":"user","timestamp":"2026-11-20T10:02:00Z","message":{"role":"user","content":[{"type":"tool_result","content":"Task: T93"}]}}"#,
    r#"{"type":"assistant","timestamp":"2026-11-20T23:30:00Z","message":{"id":"m2","usage":{"input_tokens":3,"output_tokens":4,"cache_creation":{"ephemeral_1h_input_tokens":50,"ephemeral_5m_input_tokens":7},"cache_read_input_tokens":9}}}"#,
    r#"{"type":"assistant","timestamp":"2026-11-20T10:05:00Z","uuid":"u1","message":{"usage":{"input_tokens":1,"output_tokens":1}}}"#,
    r#"{"type":"assistant","timestamp":"2026-11-20T10:05:00Z","uuid":"u1","message":{"usage":{"input_tokens":1,"output_tokens":1}}}"#,
    r#"{"type":"assistant","timestamp":"2026-10-01T10:05:00Z","message":{"id":"old","usage":{"input_tokens":1}}}"#,
    r#"not json "type":"assistant" "usage""#,
];

const SNAP: &str = r#"{"files":{"B/proj-\u00e9/sess1.jsonl":{"cur":[1795168800,"aq-T0b"],"hi":1795217400.0,"ino":0,"kind":"main","last":["u1"],"mtime":1795219000.0,"off":1328,"tl":[[1795168800,"aq-T0b"]]},"B/proj-\u00e9/sess1/subagents/agent-a.jsonl":{"bind":"aq-T0b","bound":true,"hi":1795170660.0,"ino":0,"kind":"sub","last":["a1"],"mtime":1795219000.0,"off":272},"B/proj-\u00e9/sess1/subagents/agent-b.jsonl":{"bind":"T93","bound":true,"hi":1795171260.0,"ino":0,"kind":"sub","last":["b1"],"mtime":1795219000.0,"off":251}},"rows":{"2026-11-20T10|sess1|T93|unknown":[2,2,0,0,0,1,0],"2026-11-20T10|sess1|aq-T0b|high":[10,20,100,0,1000,1,5],"2026-11-20T10|sess1|aq-T0b|lo/w":[5,6,8,0,0,1,0],"2026-11-20T10|sess1|aq-T0b|unknown":[1,1,0,0,0,1,0],"2026-11-20T23|sess1|unattributed|unknown":[3,4,7,50,9,1,0]},"v":1}"#;

#[test]
fn token_ledger_matches_python() {
    use std::os::unix::fs::MetadataExt as _;
    let tmp = tempfile::tempdir().expect("tmp");
    let base = tmp.path().join("tx");
    let p = base.join("proj-\u{e9}");
    w(&p.join("sess1.jsonl"), &(MAIN.join("\n") + "\n"));
    w(
        &p.join("sess1/subagents/agent-a.jsonl"),
        "{\"type\":\"user\",\"timestamp\":\"2026-11-20T10:30:00Z\",\"message\":{\"role\":\"user\",\"content\":\"please work\"}}\n{\"type\":\"assistant\",\"timestamp\":\"2026-11-20T10:31:00Z\",\"effort\":\"lo|w\",\"message\":{\"id\":\"a1\",\"usage\":{\"input_tokens\":5,\"output_tokens\":6,\"cache_creation_input_tokens\":8}}}\n",
    );
    w(
        &p.join("sess1/subagents/agent-b.jsonl"),
        "{\"type\":\"user\",\"timestamp\":\"2026-11-20T10:40:00Z\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"Task: T93 sub\"}]}}\n{\"type\":\"assistant\",\"timestamp\":\"2026-11-20T10:41:00Z\",\"message\":{\"id\":\"b1\",\"usage\":{\"input_tokens\":2,\"output_tokens\":2}}}\n",
    );
    w(&p.join("sess1/subagents/notes.txt"), "x\n");
    let files = [
        "sess1.jsonl",
        "sess1/subagents/agent-a.jsonl",
        "sess1/subagents/agent-b.jsonl",
    ];
    // Architect 9222f6e13b: the state keeps each write time; pin it.
    for f in files {
        set_mtime(&p.join(f), 1_795_219_000);
    }
    let inos: Vec<u64> = files
        .iter()
        .map(|f| std::fs::metadata(p.join(f)).expect("stat").ino())
        .collect();
    let b = base.to_string_lossy().into_owned();
    let norm = |s: &str| {
        let mut s = s.replace(&b, "B");
        for i in &inos {
            s = s.replace(&format!("\"ino\":{i}"), "\"ino\":0");
        }
        s
    };
    let clock: Clock = Arc::new(Mutex::new(1_795_219_200.0));
    let shadow = ShadowRoot::new(tmp.path());
    let mut led = TokenLedger::new(&base, Some(shadow.clone()), clock_fn(&clock));
    assert!(led.refresh(None));
    assert_eq!(norm(&led.snapshot()), SNAP);
    let rows: Vec<Value> = led
        .task_rows("aq-T0b")
        .into_iter()
        .map(|r| json!([r.0, r.1, r.2]))
        .collect();
    assert_eq!(
        Value::Array(rows),
        parse(
            r#"[["2026-11-20T10", "sess1", [10, 20, 100, 0, 1000, 1, 5]], ["2026-11-20T10", "sess1", [1, 1, 0, 0, 0, 1, 0]], ["2026-11-20T10", "sess1", [5, 6, 8, 0, 0, 1, 0]]]"#
        ),
        "ties keep the script's dict order"
    );
    let share = led.session_share(2.0 * 86400.0, None);
    assert_eq!(share.get("sess1"), Some(&(530.65, 132.65, 5)));
    assert_eq!(led.generation, 1);
    let main = p.join("sess1.jsonl");
    append(
        &main,
        r#"{"type":"assistant","timestamp":"2026-11-20T23:40:00Z","message":{"id":"m3","usage":{"output_tokens":100}}}"#,
    );
    assert!(!led.refresh(None), "a partial line is not consumed");
    append(&main, "\n");
    assert!(led.refresh(None));
    assert_eq!(led.generation, 2);
    // Saved once: the second change falls inside SAVE_S.
    let saved = std::fs::read_to_string(shadow.token_state()).expect("saved state");
    assert_eq!(norm(&saved), SNAP);
    let led2 = TokenLedger::new(&base, Some(shadow), clock_fn(&clock));
    assert_eq!(norm(&led2.snapshot()), SNAP);
}

/// One transcript turn, with an optional tagged prompt before it.
fn turn(ts: &str, mid: &str, inp: i64, out: i64, tag: Option<&str>) -> String {
    let mut s = String::new();
    if let Some(t) = tag {
        s += &format!(
            "{{\"type\":\"user\",\"timestamp\":\"{ts}\",\"message\":{{\"role\":\"user\",\"content\":\"Task: {t} go\"}}}}\n"
        );
    }
    s + &format!(
        "{{\"type\":\"assistant\",\"timestamp\":\"{ts}\",\"message\":{{\"id\":\"{mid}\",\"usage\":{{\"input_tokens\":{inp},\"output_tokens\":{out}}}}}}}\n"
    )
}

const EVENTS_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS events (eid INTEGER PRIMARY KEY, ts REAL NOT NULL, ingested REAL NOT NULL, kind TEXT NOT NULL, real INTEGER NOT NULL, task TEXT, parent_task TEXT, session TEXT, claude_session TEXT, turn TEXT, msg_id TEXT NOT NULL DEFAULT '', agent_id TEXT, ref TEXT NOT NULL DEFAULT '', model TEXT, account TEXT, tokens_in INT, tokens_out INT, saved_pct REAL, src TEXT NOT NULL, UNIQUE(kind, ref, msg_id, ts));";

/// The `Movement` fixture both annotate tests share: the temp dir, the
/// annotator wired to `on_adjust`, its token ledger, docs and steps.
struct AnnotateFixture {
    _tmp: tempfile::TempDir,
    mv: Movement,
    tok: TokenLedger,
    docs: Vec<Value>,
    steps: BTreeMap<String, Value>,
}

fn annotate_fixture(on_adjust: OnAdjust) -> AnnotateFixture {
    let tmp = tempfile::tempdir().expect("tmp");
    let a = tmp.path();
    w(
        &a.join("inbox/pm-messages.jsonl"),
        "{\"ts\":\"2026-11-20T09:50:00Z\",\"text\":\"Task: aq-T0b@1120 | done: opened PR #45 | pct: 40\"}\n{\"ts\":\"2026-11-20T09:55:00Z\",\"text\":\"Task: T1a progress\"}\n",
    );
    w(
        &a.join("led/log.jsonl"),
        "{\"ev\":\"open\",\"id\":\"aq-T0b\",\"t\":\"2026-11-19T12:00Z\",\"note\":\"start\"}\n{\"ev\":\"update\",\"id\":\"aq-T0b\",\"t\":\"2026-11-20T09:00Z\",\"note\":\"working on it\"}\n",
    );
    let txa = [
        turn("2026-11-15T10:00:00Z", "h1", 1000, 200, Some("T3c")),
        turn("2026-11-16T10:00:00Z", "h2", 3000, 200, Some("T4d")),
        turn("2026-11-17T10:00:00Z", "h3", 5000, 200, Some("T5e")),
        turn("2026-11-19T11:00:00Z", "e1", 900, 10, Some("aq-T0b")),
        turn("2026-11-20T09:00:00Z", "a1", 1500, 100, Some("aq-T0b")),
        turn("2026-11-20T10:00:00Z", "a2", 1600, 100, None),
        turn("2026-11-20T11:00:00Z", "a3", 2500, 300, None),
    ]
    .concat();
    w(&a.join("tx/p/sessA.jsonl"), &txa);
    w(
        &a.join("tx/p/sessB.jsonl"),
        &(turn("2026-11-20T08:00:00Z", "b1", 700, 20, None)
            + &turn("2026-11-19T22:00:00Z", "b0", 50, 1, None)),
    );
    let db = a.join("tasks.db");
    let mut sql = EVENTS_SCHEMA.to_owned();
    for (ts, task) in [
        ("1795175900.5", "aq-T0b@1120"),
        ("1795003200.25", "T2b"),
        ("1795175000.0", "T9z@1101"),
    ] {
        sql += &format!(
            "INSERT INTO events (ts, ingested, kind, real, task, msg_id, ref, src) VALUES ({ts}, 0, 'commit', 1, '{task}', '', 'r{ts}', 'stamp');"
        );
    }
    sh(&db, &sql);
    let clock: Clock = Arc::new(Mutex::new(1_795_176_000.0));
    let mut tok = TokenLedger::new(&a.join("tx"), None, clock_fn(&clock));
    tok.refresh(None);
    let led = a.join("led");
    let events = EventStore::new(
        &a.join("inbox"),
        Box::new(move || vec![("arch".to_owned(), led.clone())]),
        clock_fn(&clock),
    );
    let inputs = MovementInputs {
        events_db: db,
        shares: Box::new(|| BTreeMap::from([("tm-alpha".to_owned(), (1000.0, 250.0))])),
        names: Box::new(|| {
            BTreeMap::from([
                ("sessB".to_owned(), "tm-beta".to_owned()),
                ("sessA".to_owned(), "tm-alpha".to_owned()),
            ])
        }),
        on_adjust: Some(on_adjust),
    };
    let mv = Movement::new(events, inputs, clock_fn(&clock));
    let docs: Vec<Value> = serde_json::from_value(fixture("annotate_docs.json")).expect("docs");
    let steps: BTreeMap<String, Value> =
        serde_json::from_value(fixture("annotate_steps.json")).expect("steps");
    AnnotateFixture {
        _tmp: tmp,
        mv,
        tok,
        docs,
        steps,
    }
}

#[test]
fn movement_annotate_matches_python() {
    let adj: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&adj);
    let mut f = annotate_fixture(Box::new(move |rows| {
        let call: Vec<Value> = rows.iter().map(|r| parse(&r.to_json())).collect();
        sink.lock().expect("sink").push(Value::Array(call));
        Ok(())
    }));
    let out =
        f.mv.annotate(&f.docs, &f.steps, None, Some(&f.tok))
            .expect("annotate");
    assert_eq!(Value::Array(out), fixture("annotate_expected.json"));
    assert_eq!(
        Value::Array(adj.lock().expect("adj").clone()),
        fixture("annotate_adjustments_expected.json")
    );
    f.mv.annotate(&f.docs, &f.steps, None, Some(&f.tok))
        .expect("annotate");
    assert_eq!(
        adj.lock().expect("adj").len(),
        1,
        "a cache hit adjusts nothing"
    );
}

#[test]
fn annotate_failed_adjust_stays_unlogged_and_retries() {
    // #12292: a failed budget append must not mark its rows logged; the
    // error reaches the caller and the next call offers the same rows.
    let calls: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&calls);
    let mut f = annotate_fixture(Box::new(move |rows| {
        let call: Vec<Value> = rows.iter().map(|r| parse(&r.to_json())).collect();
        let mut seen = sink.lock().expect("sink");
        seen.push(Value::Array(call));
        if seen.len() == 1 {
            Err(std::io::Error::other("disk full"))
        } else {
            Ok(())
        }
    }));
    let err =
        f.mv.annotate(&f.docs, &f.steps, None, Some(&f.tok))
            .expect_err("the failed append reaches the caller");
    assert_eq!(err.to_string(), "disk full");
    f.mv.annotate(&f.docs, &f.steps, None, Some(&f.tok))
        .expect("the retry succeeds");
    let seen = calls.lock().expect("calls").clone();
    let want = fixture("annotate_adjustments_expected.json");
    assert_eq!(seen.len(), 2, "the unlogged rows are offered again");
    assert_eq!(Value::Array(vec![seen[0].clone()]), want);
    assert_eq!(seen[1], seen[0], "the same rows, retried");
    f.mv.annotate(&f.docs, &f.steps, None, Some(&f.tok))
        .expect("annotate");
    assert_eq!(
        calls.lock().expect("calls").len(),
        2,
        "logged once it succeeds"
    );
}

#[test]
fn resolver_matches_python() {
    let tmp = tempfile::tempdir().expect("tmp");
    let r = std::fs::canonicalize(tmp.path()).expect("realpath");
    let il = r.join("il");
    let datg = il.join(".trusty-mpm/datg");
    w(
        &datg.join("state.json"),
        &json!({"tasks": [
            {"id": "aq-T0b", "status": "open", "title": "fix tm-alpha thing", "goal": "G07"},
            {"id": "aq-T1c", "status": "running", "title": "x", "to": "tm-gamma", "goal": "ab-G02", "note": "see tm-delta-two"},
            {"id": "aq-T2d", "status": "done", "title": "old"}]})
        .to_string(),
    );
    w(
        &datg.join("log-20261119.jsonl"),
        concat!(
            "{\"ev\":\"open\",\"id\":\"aq-T0b\",\"t\":\"2026-11-19T12:00:00Z\"}\n{\"ev\":\"open\",\"id\":\"aq-T1c\",\"t\":\"2026-11-18T12:00:00Z\"}\n",
            "{\"ev\":\"open\",\"id\":\"aq-T2d\",\"t\":\"2026-11-17T12:00:00Z\"}\n{\"ev\":\"done\",\"id\":\"aq-T2d\",\"t\":\"2026-11-17T13:00:00Z\"}\n",
            "{\"kind\":\"subagent_task\",\"tool_use_id\":\"tu1\",\"outcome\":\"ok\",\"bound\":\"aq-T0b@1119\"}\n",
            "{\"kind\":\"subagent_task\",\"tool_use_id\":\"tu2\",\"outcome\":\"missing\"}\n",
            "{\"kind\":\"subagent_task\",\"tool_use_id\":\"tu3\",\"outcome\":\"ok\",\"returned\":\"aq-T1c@1118\"}\n",
            "{\"kind\":\"subagent_task\",\"tool_use_id\":\"tu4\",\"outcome\":\"unbound\"}\n"
        ),
    );
    let repos = r.join("repos");
    let repo_a = repos.join("repoA");
    w(
        &repo_a.join(".trusty-mpm/datg/log.jsonl"),
        concat!(
            "{\"ev\":\"open\",\"id\":\"aq-T5k\",\"t\":\"2026-11-20T00:00:00Z\"}\n{\"ev\":\"update\",\"id\":\"aq-T5k\",\"t\":\"2026-11-20T01:00:00Z\"}\n",
            "{\"kind\":\"subagent_task\",\"tool_use_id\":\"tu5\",\"outcome\":\"ok\",\"bound\":\"aq-T9z@1101\"}\n"
        ),
    );
    let repo_b = repos.join("org/repoB");
    w(
        &repo_b.join(".trusty-mpm/datg/pm1/log.jsonl"),
        "{\"kind\":\"subagent_task\",\"tool_use_id\":\"tu1\",\"outcome\":\"mismatch\"}\n",
    );
    w(
        &repos.join(".hidden/.trusty-mpm/datg/log.jsonl"),
        "{\"kind\":\"subagent_task\",\"tool_use_id\":\"tu6\",\"outcome\":\"missing\"}\n",
    );
    let tmroot = r.join("tmroot");
    let ra = repo_a.to_string_lossy().into_owned();
    w(
        &tmroot.join("session-manager/sessions.json"),
        &json!({"sessions": {
            "a": {"workspace_path": ra, "tmux_name": "tm-alpha", "last_activity_at": "2026-11-20"},
            "b": {"cwd": ra, "tmux_name": "tm-older", "last_activity_at": "2026-11-19"}}})
        .to_string(),
    );
    let arch = "-arch";
    let pa = enc(&ra);
    let dirs: BTreeMap<String, PathBuf> = BTreeMap::from([
        (pa.clone(), repo_a.join(".trusty-mpm/datg")),
        (
            enc(&repo_b.to_string_lossy()),
            repo_b.join(".trusty-mpm/datg"),
        ),
        (arch.to_owned(), datg.clone()),
    ]);
    let tl = Timeline::load(&dirs).expect("timeline");
    let dash = fixture("resolver_dash_docs.json");
    let list = |k: &str| dash[k].as_array().cloned().unwrap_or_default();
    let docs = DashDocs {
        items: list("items"),
        goals: list("goals"),
        sessions: list("sessions"),
    };
    let ctx = Ctx::new(&docs, &il, tl);
    let mut res = Resolver::new(ctx, &il, &repos, tm_workspaces(&tmroot), arch);
    assert_eq!(res.tm(&pa), "tm-alpha");
    assert_eq!(res.tm(&format!("{pa}-wt")), "tm-alpha");
    assert_eq!(res.tm(arch), "tm-architect");
    assert_eq!(res.tm("zz"), "");
    let t20 = 1_795_176_000.0;
    type Row<'a> = (
        &'a str,
        Option<&'a str>,
        &'a str,
        f64,
        &'a str,
        Option<&'a str>,
        Option<&'a str>,
        Option<&'a str>,
        &'a str,
        &'a str,
    );
    let p = pa.as_str();
    let cases: [Row<'_>; 18] = [
        (
            p,
            Some("aq-T0b"),
            "line",
            t20,
            "main",
            None,
            None,
            None,
            "",
            r#"["tm-alpha", "aq-T0b", "aq-T0b", "task:line"]"#,
        ),
        (
            p,
            Some("T9a"),
            "sticky",
            t20,
            "main",
            None,
            None,
            None,
            "",
            r#"["tm-alpha", "T9a", "aq-T1c", "task:sticky"]"#,
        ),
        (
            p,
            Some("T9b"),
            "",
            t20,
            "main",
            None,
            None,
            None,
            "",
            r#"["tm-alpha", "T9b", "G03:unassigned", "task:line"]"#,
        ),
        (
            p,
            None,
            "",
            t20,
            "main",
            None,
            None,
            None,
            "",
            r#"["tm-alpha", "aq-T5k", "aq-T0b", "session"]"#,
        ),
        (
            "other",
            None,
            "",
            t20,
            "main",
            None,
            None,
            None,
            "tm-zeta",
            r#"["tm-zeta", "(no task id)", "G04:unassigned", "goal"]"#,
        ),
        (
            "other",
            None,
            "",
            t20,
            "main",
            None,
            None,
            None,
            "",
            r#"["", "(no task id)", null, "none"]"#,
        ),
        (
            p,
            Some("zz-T99"),
            "prompt",
            t20,
            "agent",
            None,
            None,
            None,
            "",
            r#"["tm-alpha", "unverified", null, "unverified"]"#,
        ),
        (
            p,
            Some("aq-T0b"),
            "prompt",
            t20,
            "agent",
            None,
            Some("tu1"),
            Some("@1119"),
            "",
            r#"["tm-alpha", "mismatch", null, "mismatch"]"#,
        ),
        (
            p,
            Some("aq-T0b"),
            "prompt",
            t20,
            "agent",
            None,
            Some("tu2"),
            Some("@1119"),
            "",
            r#"["tm-alpha", "missing", null, "missing"]"#,
        ),
        (
            p,
            Some("aq-T0b"),
            "prompt",
            t20,
            "agent",
            None,
            Some("tu3"),
            None,
            "",
            r#"["tm-alpha", "mismatch", null, "mismatch"]"#,
        ),
        (
            p,
            Some("aq-T0b"),
            "prompt",
            t20,
            "agent",
            None,
            Some("tu4"),
            None,
            "",
            r#"["tm-alpha", "unverified", null, "unverified"]"#,
        ),
        (
            p,
            Some("aq-T0b"),
            "prompt",
            t20,
            "agent",
            Some("aq-T0b@1119"),
            None,
            Some("@1119"),
            "",
            r#"["tm-alpha", "aq-T0b", "aq-T0b", "task:prompt"]"#,
        ),
        (
            p,
            Some("aq-T0b"),
            "prompt",
            t20,
            "agent",
            Some("aq-T0b@1120"),
            None,
            Some("@1119"),
            "",
            r#"["tm-alpha", "mismatch", null, "mismatch"]"#,
        ),
        (
            p,
            Some("aq-T0b"),
            "prompt",
            t20,
            "agent",
            Some("~"),
            None,
            None,
            "",
            r#"["tm-alpha", "missing", null, "missing"]"#,
        ),
        (
            p,
            Some("aq-T5k"),
            "prompt",
            t20,
            "agent",
            None,
            Some("tu5"),
            None,
            "",
            r#"["tm-alpha", "mismatch", null, "mismatch"]"#,
        ),
        (
            p,
            Some("aq-T5k"),
            "line",
            t20,
            "main",
            None,
            None,
            None,
            "",
            r#"["tm-alpha", "aq-T5k", "aq-T0b", "session"]"#,
        ),
        (
            p,
            Some("T9c"),
            "line",
            t20,
            "main",
            None,
            None,
            None,
            "tm-eta",
            r#"["tm-eta", "aq-T5k", "G06:unassigned", "goal"]"#,
        ),
        (
            p,
            None,
            "",
            1_795_000_000.0,
            "main",
            None,
            None,
            None,
            "tm-gamma",
            r#"["tm-gamma", "(no task id)", "aq-T1c", "session"]"#,
        ),
    ];
    for (i, (project, raw, origin, ts, kind, ret, tuid, stamp, tm, want)) in
        cases.into_iter().enumerate()
    {
        let tmn = if tm.is_empty() {
            res.tm(project)
        } else {
            tm.to_owned()
        };
        let m = Message {
            project,
            tm: &tmn,
            raw,
            origin: Some(origin),
            ts,
            kind,
            ret,
            tuid,
            stamp,
        };
        let (task, col, src) = res.resolve(&m);
        assert_eq!(json!([tmn, task, col, src]), parse(want), "message {i}");
    }
    let stops: Vec<String> = res.stops().keys().cloned().collect();
    assert_eq!(
        stops,
        ["tu1", "tu2", "tu3", "tu4", "tu5"],
        "hidden checkouts are not read"
    );
}

#[test]
fn commit_tasks_matches_python() {
    let tmp = tempfile::tempdir().expect("tmp");
    let shadow = ShadowRoot::new(tmp.path());
    let rows = [
        (1.0, Some("aq-T0b@1120"), "stamp", "commit", "s1"),
        (2.0, Some("aq-T1c"), "inferred", "commit", "s2"),
        (3.0, None, "stamp", "commit", "s3"),
        (4.0, Some("T9z@1101"), "stamp", "pr", "s4"),
        (5.0, Some("T8y@1102"), "stamp", "commit", "s1"),
    ];
    for (ts, task, src, kind, reference) in rows {
        let row = EventRow {
            kind,
            ts,
            real: true,
            task,
            src,
            reference,
            msg_id: "",
            session: None,
        };
        assert_eq!(record(&shadow, &row, 9.0), Ok(true));
    }
    let got = gh_run::commit_tasks(&shadow.tasks_db()).expect("readable");
    assert_eq!(
        got,
        BTreeMap::from([("s1".to_owned(), (Some("T8y@1102".to_owned()), "stamp"))])
    );
    assert_eq!(
        gh_run::commit_tasks(&tmp.path().join("none.db")),
        Ok(BTreeMap::new())
    );
}

#[test]
fn gh_json_reads_a_list_and_words_a_failure() {
    let tmp = tempfile::tempdir().expect("tmp");
    let gh = tmp.path().join("gh.sh");
    // See #10248
    exec_stub::write_executable(
        &gh,
        "#!/bin/sh\ncase \"$1\" in\n ok) echo '[{\"n\":1}]';;\n empty) ;;\n boom) echo \"  boom  \" >&2; exit 1;;\n quiet) exit 3;;\n dict) echo '{\"a\":1}';;\nesac\n",
    )
    .expect("write stub");
    let dirs = BTreeMap::new();
    let run = |a: &str| gh_run::gh_json(gh.as_os_str(), "acme/app", &[a.to_owned()], &dirs);
    assert_eq!(run("ok"), Ok(vec![json!({"n": 1})]));
    assert_eq!(run("empty"), Ok(vec![]));
    assert_eq!(run("boom"), Err("boom".to_owned()));
    assert_eq!(run("quiet"), Err("gh exit 3".to_owned()));
    // Python iterates a dict's keys and fails later; the port refuses it here.
    assert!(run("dict").is_err());
}

#[test]
fn gh_command_drops_tokens_and_sets_the_owner_config() {
    let dirs = BTreeMap::from([("acme".to_owned(), PathBuf::from("/cfg/acme"))]);
    let args = ["pr".to_owned(), "list".to_owned()];
    let cmd = gh_run::gh_command(OsStr::new("gh"), "acme/app", &args, &dirs);
    let a: Vec<&OsStr> = cmd.get_args().collect();
    assert_eq!(a, ["pr", "list", "--repo", "acme/app"].map(OsStr::new));
    let envs: BTreeMap<&OsStr, Option<&OsStr>> = cmd.get_envs().collect();
    assert_eq!(envs.get(OsStr::new("GH_TOKEN")), Some(&None));
    assert_eq!(envs.get(OsStr::new("GITHUB_TOKEN")), Some(&None));
    assert_eq!(
        envs.get(OsStr::new("GH_CONFIG_DIR")),
        Some(&Some(OsStr::new("/cfg/acme")))
    );
    let other = gh_run::gh_command(OsStr::new("gh"), "else/app", &args, &dirs);
    assert!(other.get_envs().all(|(k, _)| k != "GH_CONFIG_DIR"));
}

// --- Token ledger reread, skip and prune (Architect df1e618b8c, 9222f6e13b) ---

/// A ledger snapshot with the temp base named `B` and every inode 0 (null
/// stays null), as `gen_token_reread.py` records it.
fn norm_snapshot(text: &str, base: &str) -> Value {
    let mut d: Value = serde_json::from_str(text).expect("snapshot json");
    let files = d["files"].as_object().cloned().unwrap_or_default();
    let mut out = serde_json::Map::new();
    for (k, mut v) in files {
        if v.get("ino").is_some_and(|i| !i.is_null()) {
            v["ino"] = json!(0);
        }
        let key = match k.strip_prefix(&format!("{base}/")) {
            Some(rest) => format!("B/{rest}"),
            None => k,
        };
        out.insert(key, v);
    }
    d["files"] = Value::Object(out);
    d
}

/// Replays one `token_reread.json` case and checks every sweep against the
/// snapshot Python recorded at the same step.
fn replay_token_case(case: &Value, now: f64) {
    let name = case["name"].as_str().expect("case name");
    let tmp = tempfile::tempdir().expect("tmp");
    let base = tmp.path().join("tx");
    let b = base.to_string_lossy().into_owned();
    let shadow = ShadowRoot::new(tmp.path());
    let clock: Clock = Arc::new(Mutex::new(now));
    let new = || TokenLedger::new(&base, Some(shadow.clone()), clock_fn(&clock));
    let mut led = new();
    for (i, s) in case["steps"].as_array().expect("steps").iter().enumerate() {
        let path = base.join(s["file"].as_str().unwrap_or_default());
        let text: String = s["lines"]
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|l| format!("{}\n", l.as_str().expect("line")))
                    .collect()
            })
            .unwrap_or_default();
        let op = s["op"].as_str().expect("op");
        match op {
            "write" => w(&path, &text),
            "append" => append(&path, &text),
            "replace" => {
                let new_file = PathBuf::from(format!("{}.new", path.display()));
                w(&new_file, &text);
                std::fs::rename(&new_file, &path).expect("replace");
            }
            "remove" => std::fs::remove_file(&path).expect("remove"),
            "utime" => {
                // A directory opens read-only; futimens needs no write access.
                let t = s["mtime"].as_u64().expect("mtime");
                let when = std::time::UNIX_EPOCH + std::time::Duration::from_secs(t);
                std::fs::File::open(&path)
                    .and_then(|f| f.set_modified(when))
                    .expect("utime");
            }
            "state" => {
                let mut st = s["state"].clone();
                let files = st["files"].as_object().cloned().unwrap_or_default();
                st["files"] = Value::Object(
                    files
                        .into_iter()
                        .map(|(k, v)| (k.replacen("B/", &format!("{b}/"), 1), v))
                        .collect(),
                );
                w(&shadow.token_state(), &st.to_string());
                led = new();
            }
            "restart" => {
                led.save_shadow(true);
                led = new();
            }
            "advance" => *clock.lock().expect("clock") += s["s"].as_f64().expect("advance"),
            "sweep" => {
                *clock.lock().expect("clock") += 121.0; // DISCOVER_S + 1
                let changed = led.refresh(None);
                let got = norm_snapshot(&led.snapshot(), &b);
                assert_eq!(got, s["expect"], "{name} step {i}: snapshot");
                assert_eq!(
                    Some(changed),
                    s["changed"].as_bool(),
                    "{name} step {i}: changed"
                );
            }
            other => panic!("{name}: unknown op {other}"),
        }
        if matches!(op, "write" | "append" | "replace") {
            set_mtime(&path, s["mtime"].as_u64().expect("mtime"));
        }
    }
}

/// Architect 9222f6e13b and df1e618b8c: a cut, replaced, returned, returned
/// shorter, or no-inode saved transcript is reread whole and counts each
/// turn once. Red before the fix: the cut case counts m1 and m2 twice, and
/// the no-inode state panics on `meta.len() - off` (a debug-build
/// subtraction overflow), since the old reset needed a stored inode.
#[test]
fn token_reread_matches_python() {
    let g = fixture("token_reread.json");
    let now = g["now"].as_f64().expect("now");
    let cases = g["cases"].as_array().expect("cases");
    let names: Vec<&str> = cases.iter().filter_map(|c| c["name"].as_str()).collect();
    assert_eq!(
        names,
        [
            "cut",
            "replaced",
            "returned",
            "returned_shorter",
            "no_inode_state"
        ]
    );
    for case in cases {
        replay_token_case(case, now);
    }
}

/// The 14-day file-state bound: a missing transcript keeps its entry
/// without its inode until its write time ages out; an old one is dropped;
/// an entry with no write time gets the sweep's time.
#[test]
fn token_prune_matches_python() {
    let g = fixture("token_reread.json");
    let now = g["now"].as_f64().expect("now");
    let cases = g["prune"].as_array().expect("prune cases");
    assert_eq!(cases.len(), 2);
    for case in cases {
        replay_token_case(case, now);
    }
}

/// A v1 state loaded and saved with no refresh keeps every `PERSIST` key,
/// entries without `mtime`, `hi` or `skip` included, byte for byte; an
/// entry with no `kind` is skipped.
#[test]
fn token_state_round_trip_matches_python() {
    let g = fixture("token_reread.json");
    let rt = &g["roundtrip"];
    let want = rt["snapshot"].as_str().expect("snapshot");
    let tmp = tempfile::tempdir().expect("tmp");
    let shadow = ShadowRoot::new(tmp.path());
    w(&shadow.token_state(), &rt["state"].to_string());
    let mut led = TokenLedger::new(
        &tmp.path().join("tx"),
        Some(shadow.clone()),
        Box::new(|| 1_795_219_200.0),
    );
    assert_eq!(led.snapshot(), want);
    led.save_shadow(true);
    let saved = std::fs::read_to_string(shadow.token_state()).expect("saved");
    assert_eq!(saved, want);
}

/// Python's discovery rule for a resumed subagent: its `subagents/`
/// directory is old but the parent transcript is fresh, so it is scanned.
/// After a restart (loaded entries carry no session) only discovery reads
/// it, and the prune keeps its entry; a subagent whose parent is old too is
/// not read. Red on 1353a2b533: its `discover` skipped any old
/// `subagents/` directory, so `x2` and `x3` were never counted.
#[test]
fn token_resumed_subagent_matches_python() {
    let g = fixture("token_reread.json");
    let now = g["now"].as_f64().expect("now");
    let cases = g["resumed"].as_array().expect("resumed cases");
    assert_eq!(cases.len(), 1);
    for case in cases {
        replay_token_case(case, now);
    }
}
