//! The dialog code stays out of band (#12942, acceptance criterion 3) and
//! the dialog keeps its safeguards (criterion 4).
//!
//! The code may appear only in the consent dialog and on the operator's
//! keyboard. Each test names one channel it must never reach: the dialog
//! helper's process arguments, the audit log and every file under the state
//! directory, and the replies an agent session (or anyone on
//! `operator.sock`) can read. The terminal read gives up at its limit.

mod common;

use std::path::Path;
use std::time::{Duration, Instant};

use common::pty::{Pty, has_token};
use common::rig::{Conn, Rig, grant_req};
use serde_json::{Value, json};
use std::io::Write;
use trusty_computer::consent::{Prompt, PromptKind, osascript_command};
use trusty_computer::operator_cli::read_line_within;

fn prompt(code: &str) -> Prompt {
    Prompt {
        kind: PromptKind::Grant,
        bundle_id: "com.example.app".into(),
        app_name: "Example".into(),
        pid: 4242,
        tools: vec!["click".into()],
        ttl_secs: 1800,
        code: code.into(),
        session: String::new(),
        window_id: 1,
    }
}

#[test]
fn dialog_code_stays_out_of_process_args() {
    let (cmd, script) = osascript_command(&prompt("493817"), Duration::from_secs(60));
    assert_eq!(cmd.get_program(), "/usr/bin/osascript");
    let args: Vec<String> = cmd
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert!(
        args.iter().all(|a| !a.contains("493817")),
        "argv is readable by any same-user process: {args:?}"
    );
    assert!(script.contains("Code: 493817"), "the dialog still shows it");
}

#[test]
fn dialog_keeps_deny_default_and_cancel() {
    let (_, script) = osascript_command(&prompt("000111"), Duration::from_secs(60));
    assert!(
        script.contains(r#"buttons {"Deny", "Allow"} default button "Deny" cancel button "Deny""#),
        "{script}"
    );
    assert!(script.contains("giving up after 60"), "{script}");
}

#[test]
fn tty_read_returns_a_typed_line() {
    let mut pty = Pty::open();
    pty.master.write_all(b" 123456 \n").expect("type");
    let line = read_line_within(&pty.slave, Duration::from_secs(5)).expect("read");
    assert_eq!(line.as_deref(), Some("123456"));
}

#[test]
fn tty_read_gives_up_at_the_limit() {
    let mut pty = Pty::open();
    // A half-typed code, never finished with Enter.
    pty.master.write_all(b"12").expect("type");
    let started = Instant::now();
    let line = read_line_within(&pty.slave, Duration::from_millis(200)).expect("read");
    assert_eq!(line, None, "no line before the limit");
    assert!(started.elapsed() < Duration::from_secs(2));
    // The half-typed input was discarded, so it never reaches the shell.
    pty.master.write_all(b"\n").expect("enter");
    let next = read_line_within(&pty.slave, Duration::from_secs(5)).expect("read");
    assert_eq!(next.as_deref(), Some(""));
}

/// Every code any dialog showed so far.
fn shown_codes(rig: &Rig) -> Vec<String> {
    let prompts = rig.dialog.prompts.lock().expect("prompts");
    prompts.iter().map(|p| p.code.clone()).collect()
}

/// Every regular file under `dir`, as text.
fn files_under(dir: &Path, out: &mut Vec<(String, String)>) {
    for entry in std::fs::read_dir(dir).expect("read dir").flatten() {
        let path = entry.path();
        let kind = entry.file_type().expect("file type");
        if kind.is_dir() {
            files_under(&path, out);
        } else if kind.is_file() {
            let bytes = std::fs::read(&path).expect("read file");
            let text = String::from_utf8_lossy(&bytes).into_owned();
            out.push((path.display().to_string(), text));
        }
    }
}

#[test]
fn dialog_code_stays_out_of_the_audit_log_and_state_files() {
    let rig = Rig::new();
    let mut op = Conn::open(&rig.server.operator);
    // A wrong code, then the right one, then a code left to expire.
    let asked = op.send(&grant_req(&[], 1));
    let ch = &asked["result"]["challenge"];
    let right = rig.dialog.last_code();
    let wrong = if right == "000000" {
        "000001"
    } else {
        "000000"
    };
    op.send(&json!({"op": "grant_confirm", "challenge": ch, "code": wrong}));
    let ok = op.send(&json!({"op": "grant_confirm", "challenge": ch, "code": right}));
    assert_eq!(ok["ok"], true, "{ok}");
    let late = op.send(&grant_req(&[], 1));
    rig.advance(121.0);
    let expired = op.send(&json!({"op": "grant_confirm",
        "challenge": late["result"]["challenge"], "code": rig.dialog.last_code()}));
    assert_eq!(expired["code"], "code_expired");
    let mut files = Vec::new();
    files_under(rig.dir.path(), &mut files);
    assert!(
        files.iter().any(|(p, _)| p.ends_with("audit.jsonl")),
        "the audit log was scanned"
    );
    for code in shown_codes(&rig) {
        for (path, text) in &files {
            assert!(!has_token(text, &code), "dialog code in {path}");
        }
    }
}

#[test]
fn dialog_code_never_reaches_an_agent_session() {
    let mut rig = Rig::new();
    // A confirmed dialog whose code is still pending.
    let asked = rig.op(&grant_req(&[], 1));
    let code = rig.dialog.last_code();
    let mut seen: Vec<Value> = vec![asked.clone()];
    assert!(asked["result"]["challenge"].is_string(), "{asked}");
    for req in [
        json!({"op": "status"}),
        json!({"op": "grants"}),
        json!({"op": "wait", "grant_id": rig.grant.id, "seconds": 0}),
    ] {
        seen.push(rig.conn.send(&req));
    }
    seen.push(rig.call("list_apps", "r-12942", json!({})));
    let mut other = Conn::open(&rig.server.agent);
    seen.push(other.send(&json!({"op": "status"})));
    for op in ["grants", "lease", "status"] {
        seen.push(rig.op(&json!({"op": op})));
    }
    for reply in seen {
        assert!(!has_token(&reply.to_string(), &code), "code in {reply}");
    }
}
