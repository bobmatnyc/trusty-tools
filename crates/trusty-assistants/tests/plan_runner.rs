//! `ta plan tick|run|install-agent` against the built binary (#12836).
//!
//! Why: the exit status on SIGTERM, the files a run leaves and the plist an
//! install writes are only visible on the real binary. Every run is under a
//! temporary `$HOME`; nothing is loaded into launchd.
//! Test: this file IS the test.

mod common;

use std::io::{BufRead as _, BufReader};
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::Stdio;

use tempfile::TempDir;

/// A home whose `trusty-agents` holds `demo-a`.
fn home() -> TempDir {
    let home = tempfile::tempdir().expect("home");
    let dir = home.path().join("trusty-agents").join("demo-a");
    std::fs::create_dir_all(&dir).expect("instance");
    std::fs::write(dir.join("instructions.md"), "You help.\n").expect("md");
    home
}

/// The top-level entries of `dir`, sorted.
fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .expect("list")
        .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn tick_with_nothing_due_posts_nothing() {
    let home = home();
    let add = common::ta(&home)
        .args(["plan", "add", "--assistant", "demo-a", "--instruction", "x"])
        .args(["--daily", "09:00", "--tz", "UTC"])
        .output()
        .expect("add");
    assert_eq!(add.status.code(), Some(0));
    let out = common::ta(&home)
        .args(["plan", "tick", "--json"])
        .output()
        .expect("tick");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report: serde_json::Value = serde_json::from_str(&stdout).expect("json");
    assert_eq!(report, serde_json::json!({ "runs": [], "errors": [] }));
}

#[test]
fn plan_run_exits_zero_on_sigterm() {
    let home = home();
    let before = entries(home.path());
    let mut child = common::ta(&home)
        .args(["plan", "run"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn");
    let mut ready = String::new();
    // Kept open until the child exits: its last stderr line must not hit a
    // closed pipe.
    let mut stderr = BufReader::new(child.stderr.take().expect("stderr"));
    stderr.read_line(&mut ready).expect("readiness line");
    assert!(ready.contains("plan run: watching"), "{ready}");
    let pid = i32::try_from(child.id()).expect("pid");
    // SAFETY: `pid` is our own live child; SIGTERM is the signal under test.
    assert_eq!(unsafe { libc::kill(pid, libc::SIGTERM) }, 0);
    let status = child.wait().expect("wait");
    assert_eq!(status.code(), Some(0), "SIGTERM exits 0");
    assert_eq!(
        entries(home.path()),
        before,
        "no state outside the assistant home"
    );
}

#[test]
fn install_agent_writes_the_plist_under_home_only() {
    let home = home();
    let bins = tempfile::tempdir().expect("bins");
    let (first, console) = (bins.path().join("first"), bins.path().join("console"));
    for (dir, names) in [
        (&first, &["ta"][..]),
        (&console, &["ta", "trusty-console"][..]),
    ] {
        std::fs::create_dir_all(dir).expect("dir");
        for name in names {
            let path = dir.join(name);
            std::fs::write(&path, "#!/bin/sh\n").expect("stub");
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        }
    }
    let path = std::env::join_paths([&first, &console]).expect("PATH");

    let dry = common::ta(&home)
        .args(["plan", "install-agent", "--dry-run"])
        .env("PATH", &path)
        .output()
        .expect("dry run");
    assert_eq!(dry.status.code(), Some(0));
    assert!(
        !home.path().join("Library").exists(),
        "--dry-run writes nothing"
    );
    let plist = String::from_utf8_lossy(&dry.stdout).into_owned();
    let want = format!("<string>{}</string>", console.join("ta").display());
    assert!(plist.contains(&want), "the ta beside the console: {plist}");

    let out = common::ta(&home)
        .args(["plan", "install-agent"])
        .env("PATH", &path)
        .output()
        .expect("install");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let file = home
        .path()
        .join("Library/LaunchAgents/com.trusty.assistants.plan.plist");
    assert!(
        stdout.contains(&format!("wrote {}", file.display())),
        "{stdout}"
    );
    assert!(stdout.contains("not loaded"), "{stdout}");
    assert_eq!(std::fs::read_to_string(&file).expect("plist"), plist);
}
