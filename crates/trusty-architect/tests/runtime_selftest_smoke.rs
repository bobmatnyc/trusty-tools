//! #12087: the shipped `trusty-architect-il-jobs runtime-selftest`.
//!
//! The recordings run the library through `examples/replay_port.rs`; this
//! proves the shipped verb finds the checkout from a directory below it,
//! starts the sibling ports, writes the state file and never runs the canary
//! unless told where. The dashboard port is the live one by design, so the
//! full run leaves out the `http` line.

use std::path::Path;
use std::process::{Command, Output};

// #12153: stubs go through the crate's one ETXTBSY-safe writer.
mod exec_stub;

const BIN: &str = env!("CARGO_BIN_EXE_trusty-architect-il-jobs");
// Built with the binary above: the verb starts them as siblings.
const IL: &str = env!("CARGO_BIN_EXE_trusty-architect-il");
const DB: &str = env!("CARGO_BIN_EXE_trusty-architect-dashboard-db");

const LEDGER: &str = r#"{"code":"ar","v":1,"config":{},"goals":[],"items":[],"tasks":[],"next":{"G":"01","D":"01","A":"01","T":"01"},"session":{"written_at":"2026-11-27T12:30Z","written_epoch":1795782600}}"#;

const REFUSED: &str = "canary: not run: no --canary-root names the stores it may write";

/// A checkout with an empty ledger and a `sub/` directory to run from, and a
/// `ps` stub that lists no poller.
fn setup() -> tempfile::TempDir {
    let co = tempfile::tempdir().expect("tmp");
    let root = co.path();
    for d in ["sub", "stubs", "home", "local/il/.trusty-mpm/datg"] {
        std::fs::create_dir_all(root.join(d)).expect("dirs");
    }
    std::fs::write(root.join("ARCHITECT.md"), "# Architect\n").expect("marker");
    std::fs::write(root.join("local/il/.trusty-mpm/datg/state.json"), LEDGER).expect("ledger");
    exec_stub::write_executable(&root.join("stubs/ps"), "#!/bin/sh\necho COMMAND\n").expect("ps");
    co
}

fn run_bin(root: &Path, cwd: &Path, args: &[&str]) -> Output {
    Command::new(BIN)
        .arg("runtime-selftest")
        .args(args)
        .current_dir(cwd)
        .env_clear()
        .env("HOME", root.join("home"))
        .env("TMPDIR", root.join("home"))
        .env(
            "PATH",
            format!("{}:/usr/bin:/bin", root.join("stubs").display()),
        )
        .output()
        .expect("the binary runs")
}

#[test]
fn shipped_runtime_selftest_reports_and_writes_state() {
    assert_eq!(
        (Path::new(IL).parent(), Path::new(DB).parent()),
        (Path::new(BIN).parent(), Path::new(BIN).parent()),
        "the ports are siblings"
    );
    let co = setup();
    let root = co.path();
    let out = run_bin(root, &root.join("sub"), &[]);
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert_eq!(out.status.code(), Some(1), "{text}");
    let lines: Vec<&str> = text.lines().filter(|l| !l.starts_with("http: ")).collect();
    // `sync` and `inbox` pass: the sibling ports read the empty stores.
    let names: Vec<&str> = lines.iter().filter_map(|l| l.split(':').next()).collect();
    assert_eq!(
        names,
        [
            "canary",
            "poller",
            "tasks_db",
            "hooks",
            "factory",
            "events",
            "ledger_spec"
        ],
        "{text}"
    );
    assert_eq!(lines[0], REFUSED);
    let state = std::fs::read_to_string(root.join("inbox/selftest-state.json")).expect("state");
    assert!(state.contains(REFUSED), "{state}");
    let ledger = std::fs::read_to_string(root.join("local/il/.trusty-mpm/datg/state.json"));
    assert_eq!(ledger.expect("ledger"), LEDGER, "the canary wrote nothing");

    let out = run_bin(root, root, &["--only", "sync,inbox"]);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "runtime_selftest: 10 checks ok\n"
    );
    assert_eq!(out.status.code(), Some(0));
}

#[test]
fn shipped_runtime_selftest_without_a_checkout_exits_1() {
    let dir = tempfile::tempdir().expect("tmp");
    let out = run_bin(dir.path(), dir.path(), &[]);
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("no Architect checkout"), "{err}");
}

// #12087: 3.51 and 3.54 print these for one fault (3.53.4 prints the first two as 3.54 does);
// the operator reads SQLite's own message, as from Python's `sqlite3.Error`.
#[test]
fn both_sqlite3_wordings_give_the_same_failure_line() {
    let arg = "in 9th command line argument:";
    let co = setup();
    let root = co.path();
    std::fs::create_dir_all(root.join("local/cache")).expect("dirs");
    std::fs::write(root.join("local/cache/tasks.db"), "").expect("db");
    for (old, new, want) in [
        (
            "Error: in prepare, file is not a database (26)".to_owned(),
            format!("Parse error {arg} file is not a database (26)"),
            "file is not a database",
        ),
        (
            "Error: in prepare, no such table: events".to_owned(),
            format!("Parse error {arg} no such table: events"),
            "no such table: events",
        ),
        (
            "Error: stepping, disk I/O error (10)".to_owned(),
            format!("Error {arg} disk I/O error (10)"),
            "disk I/O error",
        ),
    ] {
        for wording in [old, new] {
            let stub = format!("#!/bin/sh\necho '{wording}' >&2\nexit 1\n");
            exec_stub::write_executable(&root.join("stubs/sqlite3"), stub).expect("sqlite3");
            let out = run_bin(root, root, &["--only", "tasks_db,events"]);
            assert_eq!(
                String::from_utf8_lossy(&out.stdout),
                format!("tasks_db: {want}\nevents: tasks.db events table unreadable: {want}\n"),
                "{wording}"
            );
            assert_eq!(out.status.code(), Some(1), "{wording}");
        }
    }
}
