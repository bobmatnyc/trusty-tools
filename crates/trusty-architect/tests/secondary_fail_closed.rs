//! #12286 rule 2: every persisted write of the secondary guard, failing.
//!
//! Each test makes one write target unwritable and checks that the failure
//! surfaces (a deny, exit 1, or the prompt hook's stderr line the script
//! keeps on purpose) and that no later state is written as if it succeeded.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use trusty_architect::secondary::cli::{Options, run};

const NOW: &str = "2026-11-30T12:00:00Z";
const REGISTRY: &str = r#"{"version": 1, "enabled": true, "users": [{"name": "zz", "status": "active",
  "channels": [{"kind": "g", "id": "sp"}], "sessions": ["tm-a"], "classes": ["research"]}]}"#;
const CONTEXT: &str = r#"{"request_id": "r1", "user": "zz", "channel": "g", "space": "sp",
  "received": "2026-11-30T11:59:00Z", "expires": "2026-11-30T12:14:00Z"}"#;

fn world() -> tempfile::TempDir {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir(tmp.path().join("users")).unwrap();
    std::fs::write(tmp.path().join("users/registry.json"), REGISTRY).unwrap();
    tmp
}

fn opts(w: &Path) -> Options {
    Options {
        environ: vec![
            (
                "SECONDARY_USERS_DIR".into(),
                w.join("users").to_string_lossy().into_owned(),
            ),
            ("SECONDARY_GUARD_NOW".into(), NOW.into()),
        ],
        checkout: Some(w.to_path_buf()),
        owner: "Pat".into(),
    }
}

fn go(w: &Path, args: &[&str], stdin: &str) -> trusty_architect::writers::Outcome {
    let argv: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
    let input = stdin.as_bytes().to_vec();
    let mut read = || Ok(input.clone());
    run(&argv, &mut read, &opts(w))
}

fn chmod(p: &Path, mode: u32) {
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).unwrap();
}

const DENIED: &str = r#""permissionDecision": "deny""#;

/// Why: an unwritable audit log must deny the call, never allow it (SU-18, SU-20).
/// What: `audit.jsonl` read-only; an allowed tool call prints a fault deny.
/// Test: this test.
#[test]
fn unwritable_audit_log_denies() {
    let tmp = world();
    let w = tmp.path();
    std::fs::write(w.join("users/current.json"), CONTEXT).unwrap();
    std::fs::write(w.join("users/audit.jsonl"), "").unwrap();
    chmod(&w.join("users/audit.jsonl"), 0o444);
    let out = go(
        w,
        &["pre-tool"],
        r#"{"tool_name": "TodoWrite", "tool_input": {}}"#,
    );
    assert!(
        out.stdout.contains(DENIED) && out.stdout.contains("fault, denied (PermissionError"),
        "{}",
        out.stdout
    );
    assert_eq!(
        std::fs::read_to_string(w.join("users/audit.jsonl")).unwrap(),
        ""
    );
}

/// Why: a burst flag that cannot be written must not let the fifth denial pass quietly.
/// What: four recent denials, users/ read-only; the fifth deny prints a fault
/// deny and no `escalate` row is appended.
/// Test: this test.
#[test]
fn unwritable_burst_flag_denies_and_writes_no_escalation() {
    let tmp = world();
    let w = tmp.path();
    std::fs::write(w.join("users/current.json"), CONTEXT).unwrap();
    let row = |m: u32| {
        format!(
            r#"{{"decision": "deny", "rule": "SU-19", "ts": "2026-11-30T11:5{m}:00Z", "user": "zz"}}"#
        ) + "\n"
    };
    let rows: String = (1..5).map(row).collect();
    std::fs::write(w.join("users/audit.jsonl"), &rows).unwrap();
    chmod(&w.join("users"), 0o555);
    let out = go(
        w,
        &["pre-tool"],
        r#"{"tool_name": "WebFetch", "tool_input": {}}"#,
    );
    chmod(&w.join("users"), 0o755);
    assert!(
        out.stdout.contains("fault, denied (PermissionError"),
        "{}",
        out.stdout
    );
    let log = std::fs::read_to_string(w.join("users/audit.jsonl")).unwrap();
    assert_eq!(log.lines().count(), 5, "{log}");
    assert!(!log.contains("escalate") && !w.join("users/burst.json").exists());
}

/// Why: the prompt hook does not block an unmarked prompt, but a failed promotion must
/// say so and must not inject context (rule 1 keeps this warning on purpose).
/// What: `current.json` is a directory; the hook prints no context, stderr names
/// the error, and the staged message is kept: the limits go first (#13886).
/// Test: this test.
#[test]
fn unwritable_context_reports_and_injects_nothing() {
    let tmp = world();
    let w = tmp.path();
    let pending =
        r#"{"request_id": "r1", "user": "zz", "channel": "g", "space": "sp", "text": "hi"}"#;
    std::fs::write(w.join("users/pending.json"), pending).unwrap();
    std::fs::create_dir(w.join("users/current.json")).unwrap();
    let out = go(w, &["prompt"], "{}");
    assert_eq!((out.stdout.as_str(), out.code), ("", 0));
    assert_eq!(
        out.stderr,
        "secondary-guard prompt: IsADirectoryError(21, 'Is a directory')\n"
    );
    assert!(w.join("users/pending.json").exists());
    assert!(!w.join("users/current.json.tmp").exists());
}

/// Why: an inbound row that cannot be appended to the thread log must not
/// pass as a promoted message.
/// What: `users/zz` is a file; the hook prints no context and stderr names
/// `FileExistsError`; `current.json` stays live, so the guard stays active.
/// Test: this test.
#[test]
fn unwritable_thread_log_reports_and_injects_nothing() {
    let tmp = world();
    let w = tmp.path();
    let pending =
        r#"{"request_id": "r1", "user": "zz", "channel": "g", "space": "sp", "text": "hi"}"#;
    std::fs::write(w.join("users/pending.json"), pending).unwrap();
    std::fs::write(w.join("users/zz"), "").unwrap();
    let out = go(w, &["prompt"], "{}");
    assert_eq!(out.stdout, "");
    assert_eq!(
        out.stderr,
        "secondary-guard prompt: FileExistsError(17, 'File exists')\n"
    );
    assert!(w.join("users/current.json").exists());
}

/// Why: a staged message that cannot be written must fail the intake, not report success.
/// What: users/ read-only; `begin` exits 1 with the error and leaves no `pending.json`.
/// Test: this test.
#[test]
fn unwritable_pending_fails_begin() {
    let tmp = world();
    let w = tmp.path();
    chmod(&w.join("users"), 0o555);
    let args = [
        "begin",
        "--user",
        "zz",
        "--channel",
        "g",
        "--space",
        "sp",
        "--request-id",
        "r1",
        "--text",
        "hi",
    ];
    let out = go(w, &args, "");
    chmod(&w.join("users"), 0o755);
    assert_eq!(out.code, 1);
    assert!(
        out.stderr
            .starts_with("PermissionError: [Errno 13] Permission denied: '"),
        "{}",
        out.stderr
    );
    assert!(!w.join("users/pending.json").exists());
}

/// Why: a retention sweep that cannot rewrite the log must fail, not report counts.
/// What: `audit.jsonl` read-only with an expired row; `sweep` exits 1 and the
/// file is unchanged.
/// Test: this test.
#[test]
fn unwritable_audit_log_fails_sweep() {
    let tmp = world();
    let w = tmp.path();
    let old = "{\"decision\": \"allow\", \"ts\": \"2026-01-01T00:00:00Z\"}\n";
    std::fs::write(w.join("users/audit.jsonl"), old).unwrap();
    chmod(&w.join("users/audit.jsonl"), 0o444);
    let out = go(w, &["sweep"], "");
    assert_eq!((out.stdout.as_str(), out.code), ("", 1));
    assert!(
        out.stderr.starts_with("PermissionError: "),
        "{}",
        out.stderr
    );
    assert_eq!(
        std::fs::read_to_string(w.join("users/audit.jsonl")).unwrap(),
        old
    );
}

/// Why: rule 2, line appends: a torn last line is terminated before the next
/// row, so the new row stays readable for the burst count.
/// What: `audit.jsonl` ends mid-row; one allowed call appends a whole row on
/// its own line.
/// Test: this test.
#[test]
fn torn_audit_tail_is_terminated_before_append() {
    let tmp = world();
    let w = tmp.path();
    std::fs::write(w.join("users/current.json"), CONTEXT).unwrap();
    std::fs::write(w.join("users/audit.jsonl"), "{\"torn\": ").unwrap();
    let out = go(
        w,
        &["pre-tool"],
        r#"{"tool_name": "TodoWrite", "tool_input": {}}"#,
    );
    assert_eq!(out.stdout, "");
    let log = std::fs::read_to_string(w.join("users/audit.jsonl")).unwrap();
    let last = log.lines().last().unwrap();
    assert!(
        log.starts_with("{\"torn\": \n") && serde_json::from_str::<serde_json::Value>(last).is_ok(),
        "{log}"
    );
}
