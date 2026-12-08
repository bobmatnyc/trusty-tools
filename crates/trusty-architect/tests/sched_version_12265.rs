//! `trusty-architect-sched --version`, the line `tctl install` reads (#12265).
//!
//! Why: the installer health-gates the binary it placed with `<binary>
//! --version`, requires exit 0, and parses a semver token from stdout that
//! must equal the release version; its no-downgrade guard reads an installed
//! build the same way. Before #12265 the scheduler answered `--version` with a
//! usage error (exit 2), so every install of the release would have failed
//! its health gate.
//! What: runs the real binary with `--version` and `-V` and checks the exact
//! line; then checks a `--version` next to a verb is still a usage error.

use std::process::{Command, Stdio};

fn sched(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_trusty-architect-sched"))
        .args(args)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", "/nonexistent")
        .stdin(Stdio::null())
        .output()
        .expect("spawn trusty-architect-sched")
}

#[test]
fn sched_version_flag_prints_the_crate_version() {
    let want = format!("trusty-architect-sched {}\n", env!("CARGO_PKG_VERSION"));
    for flag in ["--version", "-V"] {
        let out = sched(&[flag]);
        assert!(out.status.success(), "{flag}: {:?}", out.status);
        assert_eq!(String::from_utf8_lossy(&out.stdout), want, "{flag}");
    }
    // Only a lone flag is the version query; with a verb it is an unknown flag.
    let out = sched(&["status", "--version"]);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
}
