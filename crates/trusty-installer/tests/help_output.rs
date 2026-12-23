//! `trusty-installer --help` advertises no command that only refuses (#12476).
//!
//! Why: the member passthrough `tctl <member> <verb>` forwards nothing, yet
//! `--help` described it and said commands may be Phase-0 stubs, so an
//! operator ran `tctl trusty-memory doctor` and got "not yet implemented".
//!
//! What: runs the real binary with `--help` and `-h` and asserts neither
//! output mentions the passthrough or an unimplemented stub.
//!
//! Test: `help_lists_no_unimplemented_passthrough`.

use std::process::Command;

/// Why: #12476 — `--help` must not list the unimplemented passthrough.
/// What: both help forms exit 0 and carry none of the stub markers.
/// Test: This is the test.
#[test]
fn help_lists_no_unimplemented_passthrough() {
    for flag in ["--help", "-h"] {
        let out = Command::new(env!("CARGO_BIN_EXE_trusty-installer"))
            .arg(flag)
            .output()
            .expect("spawn trusty-installer");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert_eq!(out.status.code(), Some(0), "{flag}: {stdout}");
        assert!(stdout.contains("Commands:"), "{flag}: {stdout}");
        let lower = stdout.to_lowercase();
        for marker in [
            "passthrough",
            "not-yet-implemented",
            "not yet implemented",
            "phase 0",
            "phase-0",
            "<tool> <verb>",
            "<member> <verb>",
        ] {
            assert!(
                !lower.contains(marker),
                "{flag}: help still mentions `{marker}`:\n{stdout}"
            );
        }
    }
}
