//! The real `trusty-secrets acl-check` binary (#12479, #12725).
//!
//! Why: only the built binary proves the one JSON stdout line, the exit
//! status and an empty stderr; no other test runs the subcommand.
//! What: the keychain is a path that does not exist inside a `TempDir`, so
//! no real Keychain is read. On macOS the run is `could_not_check`; off
//! macOS there are no Keychain ACLs, so it is `unsupported`.
//! Test: itself.

use std::process::Command;

use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_trusty-secrets");

/// Why: an `acl-check` with nothing to fix prints one report line, exits 0 and writes nothing to stderr.
/// Test: itself.
// #12725: kills the `acl_check` -> `Default::default()` mutant and the `>` -> `==` / `>=` mutants.
#[test]
fn acl_check_against_a_missing_keychain_prints_one_line_and_exits_zero() {
    let tmp = TempDir::new().unwrap();
    let keychain = tmp.path().join("absent").join("none.keychain-db");
    let out = Command::new(BIN)
        .args(["acl-check", "--binary", "/bin/ls", "--keychain"])
        .arg(&keychain)
        .env("HOME", tmp.path())
        .output()
        .unwrap();

    assert!(out.status.success(), "exit status: {:?}", out.status);
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(stderr.is_empty(), "stderr: {stderr}");
    let stdout = String::from_utf8(out.stdout).unwrap();
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 1, "stdout: {stdout}");
    let report: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
    let want = if cfg!(target_os = "macos") {
        "could_not_check"
    } else {
        "unsupported"
    };
    assert_eq!(report["outcome"], want, "{report}");
    assert_eq!(report["binary"], "/bin/ls", "{report}");
    assert_eq!(
        report["counts"],
        serde_json::json!({"matching": 0, "not_matching": 0, "could_not_check": 0}),
        "{report}"
    );
    assert_eq!(report["items"], serde_json::json!([]), "{report}");
    assert!(!keychain.exists(), "acl-check created the keychain");
}
