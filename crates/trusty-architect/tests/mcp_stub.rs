//! #12300 W4c AC3: `stubs/architect-mcp.py` execs the shipped
//! `trusty-architect-mcp` with stdio and the exit code passed through, and
//! fails loudly (exit 127, nothing on stdout) when the binary is missing.
//!
//! Each run copies the stub to `<tmp>/scripts/architect-mcp.py`, as it is
//! installed in a checkout, and starts it from a foreign working directory,
//! so the checkout the binary reads can only come from the stub.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const BIN: &str = env!("CARGO_BIN_EXE_trusty-architect-mcp");

/// A checkout holding the stub and an inbox with one stored message body.
fn checkout() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let scripts = dir.path().join("scripts");
    std::fs::create_dir_all(&scripts).unwrap();
    let stub = scripts.join("architect-mcp.py");
    std::fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("stubs/architect-mcp.py"),
        &stub,
    )
    .unwrap();
    std::fs::create_dir_all(dir.path().join("inbox")).unwrap();
    std::fs::write(
        dir.path().join("inbox/mcp-messages.jsonl"),
        "{\"id\": \"0123456789ab\", \"ts\": \"2026-11-27T13:00:00Z\", \"sender\": \"codex\", \"kind\": \"fyi\", \"text\": \"stored body\"}\n",
    )
    .unwrap();
    (dir, stub)
}

/// `python3` on the test's own `PATH`, so a run with a narrowed `PATH` still finds it.
fn python3() -> PathBuf {
    std::env::var_os("PATH")
        .and_then(|p| {
            std::env::split_paths(&p)
                .map(|d| d.join("python3"))
                .find(|f| f.is_file())
        })
        .expect("python3 on PATH")
}

/// Runs `python3 <stub> args` from a foreign directory with `bin` (or no override) and `stdin`.
fn run_stub(
    stub: &Path,
    bin: Option<&str>,
    path: Option<&str>,
    args: &[&str],
    stdin: &[u8],
) -> Output {
    let elsewhere = tempfile::tempdir().unwrap();
    let mut c = Command::new(python3());
    c.arg(stub)
        .args(args)
        .current_dir(elsewhere.path())
        .env_remove("ARCHITECT_PROJECT_DIR")
        .env_remove("ARCHITECT_INBOX_DIR")
        .env_remove("SUPERVISOR_INBOX_DIR")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    match bin {
        Some(b) => c.env("ARCHITECT_MCP_BIN", b),
        None => c.env_remove("ARCHITECT_MCP_BIN"),
    };
    if let Some(p) = path {
        c.env("PATH", p);
    }
    let mut child = c.spawn().unwrap();
    child.stdin.take().unwrap().write_all(stdin).unwrap();
    child.wait_with_output().unwrap()
}

#[test]
fn the_stub_passes_stdio_and_the_exit_code_through() {
    let (dir, stub) = checkout();
    let input = b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n{oops\n";
    let via_stub = run_stub(&stub, Some(BIN), None, &["serve"], input);
    let mut direct = Command::new(BIN)
        .arg("serve")
        .env("ARCHITECT_PROJECT_DIR", dir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    direct.stdin.take().unwrap().write_all(input).unwrap();
    let direct = direct.wait_with_output().unwrap();
    assert_eq!(via_stub.stdout, direct.stdout);
    assert_eq!(via_stub.stderr, direct.stderr);
    assert_eq!(via_stub.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&via_stub.stdout),
        "{\"jsonrpc\": \"2.0\", \"id\": 1, \"result\": {}}\n{\"jsonrpc\": \"2.0\", \"id\": null, \"error\": {\"code\": -32700, \"message\": \"parse error\"}}\n"
    );

    // The checkout comes from the stub's location: `show` reads its inbox.
    let shown = run_stub(&stub, Some(BIN), None, &["show", "0123456789ab"], b"");
    assert_eq!(
        String::from_utf8_lossy(&shown.stdout),
        "id=0123456789ab ts=2026-11-27T13:00:00Z sender=codex kind=fyi\nstored body\n"
    );
    // A non-zero exit passes through unchanged.
    let unknown = run_stub(&stub, Some(BIN), None, &["show", "ffffffffffff"], b"");
    assert_eq!(unknown.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&unknown.stderr),
        "architect-mcp: unknown message id ffffffffffff\n"
    );
    let usage = run_stub(&stub, Some(BIN), None, &["bogus"], b"");
    assert_eq!(usage.status.code(), Some(2));
}

#[test]
fn the_stub_without_the_binary_exits_127_and_runs_nothing() {
    let (_dir, stub) = checkout();
    let out = run_stub(&stub, None, Some("/nonexistent-w4c-bin"), &["serve"], b"");
    assert_eq!(out.status.code(), Some(127));
    assert!(out.stdout.is_empty());
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "architect-mcp.py: trusty-architect-mcp not found (set ARCHITECT_MCP_BIN or put it on PATH); nothing was run\n"
    );
}

#[test]
fn the_stub_reports_an_exec_failure() {
    let (_dir, stub) = checkout();
    let out = run_stub(
        &stub,
        Some("/nonexistent-w4c-bin/trusty-architect-mcp"),
        None,
        &["serve"],
        b"",
    );
    assert_eq!(out.status.code(), Some(127));
    assert!(out.stdout.is_empty());
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "architect-mcp.py: cannot exec /nonexistent-w4c-bin/trusty-architect-mcp: FileNotFoundError: [Errno 2] No such file or directory\n"
    );
}
