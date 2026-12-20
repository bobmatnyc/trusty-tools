//! Binary stdio smoke test (#950, #13723): `serve --stdio` lists its tools.
//!
//! Why: validates the end-to-end `serve --stdio` path (subprocess spawn,
//! JSON-RPC framing, tool registration) without credentials or a daemon.
//! #13723: this was an `#[ignore]` lib unit test. Cargo sets
//! `CARGO_BIN_EXE_*` only for integration tests, so the lib test fell back to
//! `trusty-review` on `PATH` and failed to spawn under `--include-ignored`.
//! What: spawns the freshly built binary (`env!`, compile-time, no `PATH`
//! fallback) with a cleared environment and an empty HOME, sends `initialize`
//! then `tools/list`, closes stdin, and asserts four tools come back
//! (`review_pr`, `review_diff`, `review_health`, `console_metrics`). It is not
//! `#[ignore]`: the binary is built for every integration target, as in
//! `connector_gate_cli.rs`, and the test needs no network or credential.
//! Test: this file IS the test.

use std::io::Write as _;
use std::process::{Command, Stdio};

const BIN: &str = env!("CARGO_BIN_EXE_trusty-review");

#[test]
fn stdio_serve_tools_list_returns_four_tools() {
    let home = tempfile::tempdir().expect("tempdir");
    let mut child = Command::new(BIN)
        .args(["serve", "--stdio"])
        .env_clear()
        .env("HOME", home.path())
        .env("XDG_CONFIG_HOME", home.path().join(".config"))
        .env("HTTPS_PROXY", "http://127.0.0.1:9")
        .env("HTTP_PROXY", "http://127.0.0.1:9")
        .env("RUST_LOG", "off")
        .current_dir(home.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn serve --stdio");
    {
        let mut stdin = child.stdin.take().expect("stdin");
        let init = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#;
        let list = r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#;
        writeln!(stdin, "{init}\n{list}").expect("write requests");
    } // stdin closed: the loop answers both lines, then exits on EOF.
    let out = child.wait_with_output().expect("serve output");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let replies: Vec<serde_json::Value> = stdout
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("JSON-RPC line"))
        .collect();
    assert_eq!(replies.len(), 2, "stdout:\n{stdout}");
    let tools = replies[1]["result"]["tools"]
        .as_array()
        .unwrap_or_else(|| panic!("tools/list result must carry a tools array: {}", replies[1]));
    assert_eq!(
        tools.len(),
        4,
        "serve --stdio tools/list must return 4 tools (review_pr, review_diff, review_health, console_metrics): {}",
        replies[1]
    );
}
