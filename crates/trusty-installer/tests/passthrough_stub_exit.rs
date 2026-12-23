//! The unsupported member passthrough must exit non-zero and name the real
//! command (#10585, #12476).
//!
//! Why: `trusty-installer health <members...>` parses as the generic
//! passthrough, whose Phase-0 stub printed "not yet implemented" and exited 0,
//! so fresh-install validation read the stub as a passing health check
//! (#10585). The refusal then named no command to run instead (#12476).
//!
//! What: runs the real binary with the issues' argv, in human and JSON mode,
//! and asserts a non-zero exit plus a refusal naming the member binary and the
//! tctl checks.
//!
//! Test: `health_passthrough_stub_exits_non_zero`,
//! `member_doctor_passthrough_names_the_real_command`.

use std::process::{Command, Output};

/// Run `trusty-installer [--json] <args>` with a short probe timeout.
fn run(json: bool, args: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_trusty-installer"));
    cmd.args(["--timeout", "5"]);
    if json {
        cmd.arg("--json");
    }
    cmd.args(args);
    cmd.output().expect("spawn trusty-installer")
}

/// Why: #10585 — a refusal must never read as a passing check.
/// What: human and JSON runs exit non-zero and state the form is unimplemented.
/// Test: This is the test.
#[test]
fn health_passthrough_stub_exits_non_zero() {
    for json in [false, true] {
        let out = run(
            json,
            &["health", "trusty-memory", "trusty-search", "trusty-mpm"],
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_ne!(
            out.status.code(),
            Some(0),
            "json={json}: unimplemented passthrough must not report success; stdout: {stdout}"
        );
        let shown = if json { &stdout } else { &stderr };
        assert!(
            shown.contains("not implemented"),
            "json={json}: output must state the command is unimplemented; stdout: {stdout} stderr: {stderr}"
        );
    }
}

/// Why: #12476 — `tctl trusty-memory doctor` must point at a command that works.
/// What: the human refusal on stderr names `trusty-memory doctor` and
/// `tctl doctor --self-check trusty-memory`; the JSON form lists both too.
/// Test: This is the test.
#[test]
fn member_doctor_passthrough_names_the_real_command() {
    let out = run(false, &["trusty-memory", "doctor"]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains("`trusty-memory doctor`"), "{stderr}");
    assert!(
        stderr.contains("`tctl doctor --self-check trusty-memory`"),
        "{stderr}"
    );

    let out = run(true, &["trusty-memory", "doctor"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(2), "{stdout}");
    let v: serde_json::Value = serde_json::from_str(&stdout).expect("stdout is JSON");
    assert_eq!(v["status"], "unsupported");
    let alts: Vec<&str> = v["use_instead"]
        .as_array()
        .expect("use_instead is an array")
        .iter()
        .filter_map(|a| a.as_str())
        .collect();
    assert!(alts.contains(&"trusty-memory doctor"), "{stdout}");
    assert!(
        alts.contains(&"tctl doctor --self-check trusty-memory"),
        "{stdout}"
    );
}
