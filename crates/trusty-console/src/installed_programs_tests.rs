//! Proof that no console test calls an installed program (#14582).
//!
//! Why: the route tests spawned the `trusty-mpm` found on `PATH`, whose bridge
//! starts `tm daemon` and writes settings such as auto-resume.
//! What: [`console_tests_call_no_installed_program`] re-runs this test binary
//! with recorder programs first on `PATH`; the second test keeps every
//! integration target behind the same isolation.
//! Test: this file.

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Every installed program a console test could name.
const PROGRAMS: &[&str] = &[
    "ta",
    "tagent",
    "tcode",
    "tctl",
    "tm",
    "trusty-analyze",
    "trusty-assistants",
    "trusty-code",
    "trusty-console",
    "trusty-events",
    "trusty-memory",
    "trusty-mpm",
    "trusty-review",
    "trusty-search",
    "trusty-secrets",
    "trusty-summarizer",
];

/// Logs its own name and arguments beside itself; starts nothing.
const RECORDER: &str = "#!/bin/sh\necho \"${0##*/} $*\" >> \"${0%/*}/calls.log\"\nexit 1\n";

/// The modules whose tests build the real `AppState` or the real connectors.
const REACHING: &[&str] = &["routes::", "server::tests::", "detect::", "console_uds::"];

/// The test that posts auto-resume `enabled: true`.
const AUTO_RESUME: &str =
    "test routes::sessions::tests::auto_resume_absent_binary_does_not_500 ... ok";

/// Longest time for the inner run.
const INNER_LIMIT: Duration = Duration::from_secs(300);

/// Why: #14582 — a console test must leave installed programs and the caller's
/// home alone, whatever is on `PATH`.
/// What: runs the [`REACHING`] tests of this binary in a child whose `PATH`
/// starts with recorders and whose `HOME` is an empty directory. No recorder
/// may be called and nothing may appear in that home. One direct call first
/// shows that a call is recorded.
/// Test: this test.
#[test]
fn console_tests_call_no_installed_program() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (bin, home) = (dir.path().join("bin"), dir.path().join("home"));
    std::fs::create_dir(&bin).expect("bin");
    std::fs::create_dir(&home).expect("home");
    for name in PROGRAMS {
        trusty_common::exec_stub::write_executable(&bin.join(name), RECORDER).expect("recorder");
    }
    let calls = bin.join("calls.log");
    let control = Command::new(bin.join("tm")).arg("control").status();
    assert!(!control.expect("run a recorder").success());
    assert_eq!(
        std::fs::read_to_string(&calls).expect("the call is recorded"),
        "tm control\n"
    );
    std::fs::remove_file(&calls).expect("reset the record");

    let mut path = vec![bin];
    path.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    let output = dir.path().join("output");
    let log = std::fs::File::create(&output).expect("output file");
    let mut inner = Command::new(std::env::current_exe().expect("test binary"));
    inner.args(REACHING);
    // The child isolates itself again: `TRUSTY_CONSOLE_TEST_HOME` goes too.
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("TRUSTY_") {
            inner.env_remove(name);
        }
    }
    let mut child = inner
        .env("PATH", std::env::join_paths(path).expect("PATH"))
        .env("HOME", &home)
        .stdin(Stdio::null())
        .stdout(log)
        .stderr(Stdio::null())
        .spawn()
        .expect("start the inner run");
    let started = Instant::now();
    while child.try_wait().expect("inner run").is_none() {
        if started.elapsed() > INNER_LIMIT {
            let _ = child.kill();
            let _ = child.wait();
            panic!("the inner run took longer than {INNER_LIMIT:?}");
        }
        std::thread::sleep(Duration::from_millis(100));
    }

    let called = std::fs::read_to_string(&calls).unwrap_or_default();
    let mut called: Vec<&str> = called.lines().collect();
    called.sort_unstable();
    called.dedup();
    let left: Vec<_> = std::fs::read_dir(&home)
        .expect("read the caller's home")
        .map(|entry| entry.expect("entry").file_name())
        .collect();
    assert!(
        called.is_empty() && left.is_empty(),
        "console tests called installed programs {called:?} and wrote {left:?} in the caller's HOME"
    );
    let output = std::fs::read_to_string(&output).expect("inner output");
    assert!(
        output.contains(AUTO_RESUME),
        "the auto-resume test must run in the inner run:\n{output}"
    );
}

/// Why: an integration target is its own process, so each one must declare
/// the isolation; a new file without it would reach the installed programs.
/// Test: this test.
#[test]
fn every_integration_target_declares_the_isolation() {
    let tests = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let mut seen = 0;
    for entry in std::fs::read_dir(&tests).expect("tests directory") {
        let path = entry.expect("entry").path();
        if path.extension().is_none_or(|ext| ext != "rs") {
            continue;
        }
        let source = std::fs::read_to_string(&path).expect("source");
        assert!(
            source.contains("#[path = \"support/isolation.rs\"]\nmod isolation;"),
            "{} must declare `mod isolation` (#14582)",
            path.display()
        );
        seen += 1;
    }
    assert!(seen > 0, "no integration target found");
}
