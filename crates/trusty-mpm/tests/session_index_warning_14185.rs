//! `tm` prints why a started session's search index is not refreshed (#14185).
//!
//! Why: a warning in the daemon log reaches nobody who starts a session.
//! What: runs the built `tm` against a socket daemon whose every answer is one
//! session, with and without `search_index_warning`, and reads its stderr.
//! Test: `cargo test -p trusty-mpm --test integration session_index_warning_14185`.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};

use crate::common::tm_command_in;

const ID: &str = "11111111-2222-4333-8444-555555555555";

/// Answer every call on a socket under `dir` with one session.
fn session_daemon(dir: &Path, warning: Option<&str>) -> PathBuf {
    // The client refuses a socket whose directory is not 0700 or which is not
    // itself 0600 (`trusty_common::uds`).
    let mode = std::fs::Permissions::from_mode;
    std::fs::set_permissions(dir, mode(0o700)).expect("chmod dir");
    let socket = dir.join("tm.sock");
    let listener = UnixListener::bind(&socket).expect("bind");
    std::fs::set_permissions(&socket, mode(0o600)).expect("chmod socket");
    let mut session = serde_json::json!({
        "id": ID, "name": "tm-14185", "state": "active",
        "runtime": "claude-code", "attach_cmd": "tmux attach",
    });
    if let Some(warning) = warning {
        session["search_index_warning"] = warning.into();
    }
    session["sessions"] = serde_json::json!([session.clone()]);
    let reply = serde_json::json!({ "jsonrpc": "2.0", "id": 1, "result": session });
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut line = String::new();
            if BufReader::new(&stream).read_line(&mut line).is_ok() {
                let _ = (&stream).write_all(format!("{reply}\n").as_bytes());
            }
        }
    });
    socket
}

/// Why: see the module doc; both commands go through the one printing point.
/// Test: this test.
#[test]
fn tm_session_new_and_resume_print_the_index_warning_14185() {
    let checkout = tempfile::tempdir().expect("checkout");
    let repo = checkout.path().to_str().expect("utf8");
    let new = ["sessions", "new", repo, "--task", "t"];
    let resume = ["sessions", "managed-resume", ID];
    for warning in [Some("the index still loads"), None] {
        // Short on purpose: a socket path is bounded at about 104 bytes.
        let dir = tempfile::tempdir_in("/tmp").expect("socket dir");
        let home = tempfile::tempdir().expect("home");
        let socket = session_daemon(dir.path(), warning);
        for args in [&new[..], &resume[..]] {
            let out = tm_command_in(home.path())
                .args(args)
                .env("TRUSTY_MPM_SOCKET", &socket)
                .output()
                .expect("spawn tm");
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(out.status.success(), "{args:?}: {stderr}");
            assert_eq!(
                stderr.contains("the index still loads"),
                warning.is_some(),
                "{args:?}: {stderr}"
            );
        }
    }
}
