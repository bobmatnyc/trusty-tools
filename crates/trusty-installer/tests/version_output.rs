//! Output of `trusty-installer version`, the capability-discovery entry point.
//!
//! Why: `version::run` prints straight to stdout, so a unit test can only call
//! it and check it returns. Running the real binary is the way to assert what
//! a caller actually reads (#11268).
//!
//! What: runs the binary in human and `--json` mode and asserts the version
//! line and the DOC-5 discovery object.
//!
//! Test: `version_human_line_names_tool_and_stack_version`,
//! `version_json_is_the_capability_discovery_object`.

use std::process::Command;

use trusty_installer::commands::stable_set::STACK_VERSION;

/// The Phase-0 placeholder `tctl version` printed before #12477.
const SCAFFOLD: &str = "0.0.0-scaffold";

/// Run `trusty-installer <args>` and return its stdout, asserting exit 0.
fn run_version(args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_trusty-installer"))
        .args(args)
        .output()
        .expect("spawn trusty-installer");
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{args:?}: stdout: {stdout} stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    stdout
}

/// Why: the human line is what an operator pastes into a bug report.
/// What: asserts it names the crate version and the stack release from
/// `stable_set::STACK_VERSION`, never the scaffold placeholder (#12477).
/// Test: This is the test.
#[test]
fn version_human_line_names_tool_and_stack_version() {
    let stdout = run_version(&["version"]);
    assert!(!stdout.contains(SCAFFOLD), "{stdout}");
    let want = format!(
        "trusty-installer v{}  stack_version: {STACK_VERSION}",
        env!("CARGO_PKG_VERSION")
    );
    assert!(stdout.contains(&want), "{stdout}");
}

/// Why: `--json` is the machine contract (DOC-5 §4.2); callers parse it.
/// What: parses stdout as JSON and asserts every field of the object.
/// Test: This is the test.
#[test]
fn version_json_is_the_capability_discovery_object() {
    let stdout = run_version(&["--json", "version"]);
    let v: serde_json::Value = serde_json::from_str(&stdout).expect("stdout is JSON");
    assert_eq!(v["tool"], "trusty-installer");
    assert_eq!(v["tool_version"], env!("CARGO_PKG_VERSION"));
    // #12477: the stack release, from one named constant.
    assert_ne!(v["stack_version"], SCAFFOLD);
    assert_eq!(v["stack_version"], STACK_VERSION);
    assert_eq!(v["contract_floor"], 1);
    assert_eq!(v["contract_target"], 1);
}
