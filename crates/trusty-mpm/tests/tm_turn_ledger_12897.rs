//! End-to-end proof of the per-turn ledger (#12897).
//!
//! Why: only the built binary proves that `tm hook --turn-task` and the bare
//! `tm hook` `Stop` path write under the same root `tm turns` reads — the
//! `TRUSTY_MPM_ROOT` override included — and that a failed write leaves the
//! hook exit 0 with stdout untouched.
//! What: a scratch `$HOME`, a temp `TRUSTY_MPM_ROOT`, a temp `CLAUDE_CONFIG_DIR`
//! holding the transcript, an unreachable daemon URL; every variable is set on
//! the child only.
//! Test: `cargo test -p trusty-mpm --test integration tm_turn_ledger_12897::`.

use crate::common;

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

const SESSION: &str = "s-12897";

/// The directories one run needs; dropping it removes them.
struct Fixture {
    home: tempfile::TempDir,
    root: tempfile::TempDir,
    cfg: tempfile::TempDir,
    project: tempfile::TempDir,
    transcript: PathBuf,
}

fn assistant(id: &str, stop: &str, output: u64) -> String {
    format!(
        r#"{{"type":"assistant","isSidechain":false,"message":{{"id":"{id}","role":"assistant","stop_reason":"{stop}","usage":{{"input_tokens":1,"output_tokens":{output}}}}}}}"#
    )
}

/// A fixture whose transcript already holds one finished earlier turn.
fn fixture() -> Fixture {
    let cfg = tempfile::tempdir().expect("config dir");
    let dir = cfg.path().join("projects").join("p");
    std::fs::create_dir_all(&dir).expect("mkdir projects");
    let transcript = dir.join(format!("{SESSION}.jsonl"));
    std::fs::write(
        &transcript,
        format!("{}\n", assistant("m-0", "end_turn", 1000)),
    )
    .expect("write transcript");
    Fixture {
        home: tempfile::tempdir().expect("home"),
        root: tempfile::tempdir().expect("root"),
        cfg,
        project: tempfile::tempdir().expect("project"),
        transcript,
    }
}

/// `tm <args>` confined to the fixture.
fn tm(f: &Fixture, args: &[&str]) -> Command {
    let mut cmd = common::tm_command_in(f.home.path());
    cmd.args(args)
        .current_dir(f.project.path())
        .env("TRUSTY_MPM_ROOT", f.root.path())
        .env("CLAUDE_CONFIG_DIR", f.cfg.path())
        .env("CLAUDE_PROJECT_DIR", f.project.path())
        .env_remove("TRUSTY_MPM_DISABLE_HOOKS")
        .env_remove("CLAUDE_MPM_SUB_AGENT")
        .env_remove("TRUSTY_MPM_SESSION_PROFILE")
        .env_remove("DATG_SESSION")
        .env_remove("DBATG_SESSION")
        .env_remove("TMUX_PANE");
    cmd
}

fn run(mut cmd: Command, stdin: &str) -> Output {
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn tm");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(stdin.as_bytes())
        .expect("write stdin");
    child.wait_with_output().expect("wait")
}

fn payload(event: &str, f: &Fixture) -> String {
    serde_json::json!({
        "hook_event_name": event,
        "session_id": SESSION,
        "transcript_path": f.transcript,
        "prompt": "next step",
    })
    .to_string()
}

/// `UserPromptSubmit` through `tm hook --turn-task`; asserts exit 0, no stdout.
fn prompt(f: &Fixture) {
    let out = run(
        tm(f, &["hook", "--turn-task"]),
        &payload("UserPromptSubmit", f),
    );
    assert!(out.status.success(), "{out:?}");
    assert!(out.stdout.is_empty(), "no task, no stamp: {out:?}");
}

/// One bare `tm hook` `Stop`; asserts exit 0 and empty stdout, returns stderr.
fn stop(f: &Fixture) -> String {
    let out = run(
        tm(f, &["--url", "http://127.0.0.1:1", "hook"]),
        &payload("Stop", f),
    );
    assert!(out.status.success(), "the Stop hook exits 0: {out:?}");
    assert!(
        out.stdout.is_empty(),
        "recording never writes stdout: {out:?}"
    );
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// `tm turns --json --session <SESSION>` rows.
fn turns(f: &Fixture) -> Vec<serde_json::Value> {
    let out = run(tm(f, &["turns", "--json", "--session", SESSION]), "");
    assert!(out.status.success(), "{out:?}");
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).expect("turns json");
    v["rows"].as_array().cloned().unwrap_or_default()
}

/// Re-run `attempt` until `done` holds or 30 s pass.
///
/// Why: the bare hook reads stdin under a 500 ms bound and, under suite load,
/// can exit 0 having read nothing (see `tm_hook_idle_parking`). A run that read
/// nothing writes no row, so a retry is safe.
fn until(mut attempt: impl FnMut() -> bool, what: &str) {
    let start = std::time::Instant::now();
    while !attempt() {
        assert!(
            start.elapsed() < std::time::Duration::from_secs(30),
            "{what} never happened"
        );
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// Criterion 7: with `TRUSTY_MPM_ROOT` set, the hooks write under it and
/// `tm turns` reads the same file; one PM turn is one row per request.
#[test]
fn the_hooks_write_under_trusty_mpm_root_and_tm_turns_reads_it() {
    let f = fixture();
    prompt(&f);
    let state = f.root.path().join("usage/turn-state").join(SESSION);
    assert!(state.is_file(), "turn state under TRUSTY_MPM_ROOT");
    let mut t = std::fs::OpenOptions::new()
        .append(true)
        .open(&f.transcript)
        .expect("open transcript");
    let (a1, a2) = (
        assistant("m-1", "tool_use", 5),
        assistant("m-2", "end_turn", 7),
    );
    let tool_result = r#"{"type":"user","message":{"role":"user","content":[{"tool_use_id":"t-1","type":"tool_result","content":"ok"}]}}"#;
    for line in [a1.as_str(), a1.as_str(), tool_result, a2.as_str()] {
        writeln!(t, "{line}").expect("append");
    }
    drop(t);
    until(
        || {
            stop(&f);
            !turns(&f).is_empty()
        },
        "a PM row",
    );
    // #14808: one row per request; no requestId here, so one per message.
    let rows = turns(&f);
    assert_eq!(rows.len(), 2, "{rows:?}");
    for row in &rows {
        assert_eq!(row["turn"], 1);
        assert_eq!(row["kind"], "pm");
        assert_eq!(row["task"], serde_json::Value::Null);
        assert_eq!(
            row["gap"],
            serde_json::json!(["attempt_ids_not_exposed", "request_id_missing"])
        );
    }
    let output: u64 = rows
        .iter()
        .filter_map(|row| row["output_tokens"].as_u64())
        .sum();
    assert_eq!(output, 12, "5 once, plus 7; not the earlier turn");
    let day = rows[0]["ts"].as_str().expect("ts")[..10].to_string();
    assert!(
        f.root
            .path()
            .join(format!("usage/turns/{day}.jsonl"))
            .is_file()
    );
}

/// Criterion 4: an unwritable turns directory leaves the Stop hook exit 0 with
/// stdout empty, and the row is reported as not written.
#[test]
fn an_unwritable_turns_dir_leaves_the_stop_hook_exit_zero_and_silent() {
    let f = fixture();
    prompt(&f);
    std::fs::create_dir_all(f.root.path().join("usage")).expect("mkdir usage");
    std::fs::write(f.root.path().join("usage/turns"), "not a directory").expect("blocker");
    until(
        || stop(&f).contains("#12897 turn row not written"),
        "the not-written report",
    );
    assert!(
        f.root.path().join("usage/turns").is_file(),
        "blocker untouched"
    );
}

/// The hook's day-full arm: a day file at its cap leaves the Stop hook exit 0
/// with stdout empty, reports the row as not stored, and writes no row.
#[test]
fn a_full_day_leaves_the_stop_hook_silent_and_reports_not_stored() {
    let f = fixture();
    prompt(&f);
    let dir = f.root.path().join("usage/turns");
    std::fs::create_dir_all(&dir).expect("mkdir turns");
    let cap = trusty_mpm::core::turn_ledger::TURNS_DAY_CAP_BYTES;
    // Today and, across a UTC midnight, tomorrow: both at the cap (sparse).
    let today = chrono::Utc::now();
    let days = [today, today + chrono::Duration::days(1)];
    let full: Vec<PathBuf> = days
        .iter()
        .map(|d| dir.join(format!("{}.jsonl", d.format("%Y-%m-%d"))))
        .collect();
    for path in &full {
        std::fs::File::create(path)
            .and_then(|file| file.set_len(cap))
            .expect("a day at its cap");
    }
    until(
        || stop(&f).contains("#12897 turn row not stored"),
        "the not-stored report",
    );
    assert!(turns(&f).is_empty(), "a dropped row is never read back");
}

/// `SubagentStop` stdout is the #11674 verdict alone: byte-identical whether
/// the stop writes an agent row or not.
#[test]
fn a_subagent_stop_prints_the_same_stdout_with_and_without_an_agent_row() {
    let f = fixture();
    let dir = f
        .cfg
        .path()
        .join("projects/p")
        .join(SESSION)
        .join("subagents");
    std::fs::create_dir_all(&dir).expect("mkdir subagents");
    let agent = dir.join("agent-a1.jsonl");
    std::fs::write(&agent, format!("{}\n", assistant("m-1", "end_turn", 3))).expect("agent");
    let (url, _frames) = common::socket::spawn_mock(|_| {
        common::socket::Reply::Frame(common::socket::result_frame("{}"))
    });
    let stdin = serde_json::json!({
        "hook_event_name": "SubagentStop",
        "session_id": SESSION,
        "agent_id": "a1",
        "agent_transcript_path": agent,
        "last_assistant_message": "done",
    })
    .to_string();
    let subagent_stop = || {
        let mut cmd = tm(&f, &["hook"]);
        common::socket::aim(&mut cmd, &url);
        let out = run(cmd, &stdin);
        assert!(
            out.status.success(),
            "the SubagentStop hook exits 0: {out:?}"
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    // No turn state yet: the stop writes no row.
    let mut without = String::new();
    until(
        || {
            without = subagent_stop();
            !without.is_empty()
        },
        "SubagentStop stdout without a row",
    );
    assert!(turns(&f).is_empty(), "no turn state, no row");
    prompt(&f);
    let mut with = String::new();
    until(
        || {
            with = subagent_stop();
            !with.is_empty()
        },
        "SubagentStop stdout with a row",
    );
    let rows = turns(&f);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["kind"], "agent");
    assert_eq!(rows[0]["output_tokens"], 3);
    assert_eq!(with, without, "the agent row leaves stdout unchanged");
}
