//! What the prompt hook prints when the memory search fails (#14232).
//!
//! Why: with exact lookup off the hook's output must stay byte for byte what
//! it was. With it on, a failed search must not look like "no memory".
//! What: the real `trusty-memory prompt-context` process, with the switch in
//! its environment as an operator sets it, against a stopped daemon, one that
//! never answers, and one that answers every call with an error.
//! Test: this IS the test module.

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use trusty_memory::engine::retrieval::EXACT_LOOKUP_ENV;

const LINE: &str = "Memory search did not answer this turn.\n";

/// The hook's stdout for one prompt, with the switch set to `switch`.
async fn hook_output(data: &Path, switch: Option<&str>) -> String {
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_trusty-memory"));
    command
        .arg("prompt-context")
        .current_dir(data)
        .env(trusty_common::DATA_DIR_OVERRIDE_ENV, data)
        .env(trusty_common::PALACE_OVERRIDE_ENV, "project-a")
        .env_remove(EXACT_LOOKUP_ENV)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    if let Some(value) = switch {
        command.env(EXACT_LOOKUP_ENV, value);
    }
    let mut child = command.spawn().expect("start the hook");
    let payload = json!({ "cwd": data.to_string_lossy(), "prompt": "what about #5290?" });
    let mut stdin = child.stdin.take().expect("stdin");
    stdin
        .write_all(payload.to_string().as_bytes())
        .await
        .expect("write the prompt");
    drop(stdin);
    let done = tokio::time::timeout(Duration::from_secs(60), child.wait_with_output()).await;
    let done = done.expect("the hook ends").expect("the hook runs");
    assert!(done.status.success(), "the hook never fails a prompt");
    String::from_utf8(done.stdout).expect("utf8")
}

async fn check(data: &Path, failure: &str) {
    for off in [None, Some(""), Some("off"), Some("maybe")] {
        assert_eq!(hook_output(data, off).await, "", "{failure}, {off:?}");
    }
    assert_eq!(hook_output(data, Some("on")).await, LINE, "{failure}, on");
}

#[tokio::test]
async fn a_failed_search_is_said_only_with_the_switch_on() {
    let tmp = tempfile::tempdir().expect("tempdir");
    // SAFETY: the only test of this binary, and no thread reads the
    // environment while it is written.
    unsafe { std::env::set_var(trusty_common::DATA_DIR_OVERRIDE_ENV, tmp.path()) };
    let socket = trusty_memory::transport::uds::socket_path().expect("socket path");

    check(tmp.path(), "a stopped daemon").await;

    let listener = trusty_common::uds::bind_hardened(&socket).expect("bind");
    let silent = tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((conn, _)) = listener.accept().await {
            held.push(conn);
        }
    });
    check(tmp.path(), "a daemon that never answers").await;
    silent.abort();
    // Wait until the task has dropped the listener.
    assert!(silent.await.is_err(), "aborted");

    let _ = std::fs::remove_file(&socket);
    let listener = trusty_common::uds::bind_hardened(&socket).expect("bind again");
    let refusing = tokio::spawn(async move {
        while let Ok((mut conn, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut request = vec![0_u8; 64 * 1024];
                let _ = conn.read(&mut request).await;
                let error = json!({ "code": -32603, "message": "the store is broken" });
                let answer = json!({ "jsonrpc": "2.0", "id": 1, "error": error });
                let _ = conn.write_all(format!("{answer}\n").as_bytes()).await;
                let _ = conn.shutdown().await;
            });
        }
    });
    check(tmp.path(), "a daemon that answers with an error").await;
    refusing.abort();
}
