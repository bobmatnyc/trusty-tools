//! The converter's `--version` flag and its no-argument worker start (#13430).
//!
//! Both run the real binary (`CARGO_BIN_EXE_*`) as a child process.

use std::io::Read;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use trusty_summarizer::worker::proto::Hello;

const REAL: &str = env!("CARGO_BIN_EXE_trusty-summarizer-convert");

/// How long `--version` may run before the test calls it hung.
const EXIT_BUDGET: Duration = Duration::from_secs(1);

/// How long the no-argument worker may take to start and exit; longer than
/// `EXIT_BUDGET` so a cold runner does not flake it.
const HELLO_BUDGET: Duration = Duration::from_secs(10);

/// Polls `child` until it exits or `budget` passes. On timeout it kills
/// and reaps this child only, and returns `None`.
fn wait_bounded(child: &mut Child, budget: Duration) -> Option<ExitStatus> {
    let deadline = Instant::now() + budget;
    loop {
        if let Some(status) = child.try_wait().expect("poll the converter") {
            return Some(status);
        }
        if Instant::now() >= deadline {
            // #13430: the child this test spawned is hung; end it so the
            // test fails instead of hanging the suite.
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        thread::sleep(Duration::from_millis(10));
    }
}

/// Reads everything the child wrote to stdout. Call after it has exited.
fn read_stdout(child: &mut Child) -> String {
    let mut out = String::new();
    child
        .stdout
        .take()
        .expect("piped stdout")
        .read_to_string(&mut out)
        .expect("read stdout");
    out
}

/// Why (#13430): `--version` printed the hello line and then served stdin, so
/// a health check calling it with an open stdin hung.
/// What: runs the binary with `--version` and with `-V`, stdin piped and
/// never closed; asserts exit 0 within `EXIT_BUDGET` and stdout
/// `trusty-summarizer-convert <CARGO_PKG_VERSION>` with no hello line.
/// Test: `version_flag_exits_without_reading_stdin`
#[test]
fn version_flag_exits_without_reading_stdin() {
    let expected = format!("trusty-summarizer-convert {}", env!("CARGO_PKG_VERSION"));
    for flag in ["--version", "-V"] {
        let mut child = Command::new(REAL)
            .arg(flag)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("start the converter");
        // #13430: hold stdin open for the whole run; a binary that reads it
        // blocks and times out.
        let stdin = child.stdin.take();
        let status = wait_bounded(&mut child, EXIT_BUDGET);
        let stdout = read_stdout(&mut child);
        drop(stdin);
        let status = status.unwrap_or_else(|| {
            panic!("`{flag}` did not exit within {EXIT_BUDGET:?}; stdout: {stdout:?}")
        });
        assert!(
            status.success(),
            "`{flag}` exited {status}; stdout: {stdout:?}"
        );
        assert_eq!(stdout.trim_end(), expected, "`{flag}` stdout");
        assert!(
            !stdout.contains("\"hello\""),
            "`{flag}` printed the worker hello: {stdout:?}"
        );
    }
}

/// Why (#13430): the host starts the worker with no arguments and reads the
/// hello line first; the `--version` fix must not change that path.
/// What: runs the binary with no arguments, closes stdin, and asserts exit 0
/// with the current `Hello` as the first stdout line.
/// Test: `no_argument_still_writes_hello_first`
#[test]
fn no_argument_still_writes_hello_first() {
    let mut child = Command::new(REAL)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("start the converter");
    // #13430: closing stdin ends the worker's request loop.
    drop(child.stdin.take());
    let status = wait_bounded(&mut child, HELLO_BUDGET);
    let stdout = read_stdout(&mut child);
    let status = status.unwrap_or_else(|| {
        panic!("the worker did not exit within {HELLO_BUDGET:?}; stdout: {stdout:?}")
    });
    assert!(
        status.success(),
        "the worker exited {status}; stdout: {stdout:?}"
    );
    let first = stdout.lines().next().expect("a hello line");
    let hello: Hello = serde_json::from_str(first).expect("the first line is a Hello");
    assert_eq!(hello, Hello::current());
}
