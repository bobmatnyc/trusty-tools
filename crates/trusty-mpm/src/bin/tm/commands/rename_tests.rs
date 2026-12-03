//! Unit tests for `commands::rename`'s pane-identity cross-check (issue #3600).
//!
//! Why: split from an inline `mod tests` (mirroring `managed.rs`/
//! `managed_tests.rs`, `prune.rs`/`prune_tests.rs`) to keep `rename.rs` well
//! under the 500-SLOC production cap.
//! What: `confirm_rename_target_pane_*` cover the pure decision directly
//! (no I/O); `resolve_in_session_rename_target_*` cover the async fetch +
//! decision composition against a one-shot mock daemon (mirrors
//! `pm_guard_deny_by_default.rs`'s `spawn_mock_daemon` pattern), proving:
//! (1) causality — a genuinely DIFFERENT pane than the session's own record
//! is refused, where pre-fix code would have proceeded unconditionally on the
//! bare env var; (2) the legitimate path — a matching pane still resolves
//! normally.
//! Test: this file IS the test.

use super::*;

// ── confirm_rename_target_pane (pure decision) ───────────────────────────────

#[test]
fn confirm_rename_target_pane_ok_when_confirmed() {
    // The legitimate path: this pane's own pane_id matches the session's own
    // captured pane_id — must proceed.
    assert!(confirm_rename_target_pane("sess-1", Some("%5"), Some("%5")).is_ok());
}

#[test]
fn confirm_rename_target_pane_refuses_on_mismatch() {
    // The #3600 hijack: a sibling pane inherited the SAME
    // `TM_MANAGED_SESSION_ID` via tmux's session-scoped env propagation, but
    // its own pane_id ("%9") differs from the session's captured pane_id
    // ("%5") — must refuse, naming both pane ids and the session id.
    let err = confirm_rename_target_pane("sess-1", Some("%9"), Some("%5"))
        .expect_err("mismatched pane ids must refuse");
    assert!(err.contains("sess-1"), "must name the session id: {err}");
    assert!(err.contains("%9"), "must name this pane's id: {err}");
    assert!(
        err.contains("%5"),
        "must name the session's own pane id: {err}"
    );
}

#[test]
fn confirm_rename_target_pane_refuses_when_unavailable() {
    // Not inside tmux (or the tmux query failed) — identity cannot be
    // verified at all. Must refuse, NOT silently trust the env var (the
    // exact regression this issue exists to prevent).
    let err = confirm_rename_target_pane("sess-1", None, Some("%5"))
        .expect_err("unresolvable current pane id must refuse");
    assert!(err.contains("sess-1"));

    // A legacy/unknown record with no captured pane_id — same treatment.
    let err = confirm_rename_target_pane("sess-1", Some("%5"), None)
        .expect_err("unresolvable record pane id must refuse");
    assert!(err.contains("sess-1"));
}

// ── resolve_in_session_rename_target (async fetch + decision) ───────────────

/// Spawn a one-shot HTTP mock daemon that replies to ANY request (the
/// `GET /api/v1/sessions/managed` list call `resolve_managed_summary` makes)
/// with a canned `{"sessions": [...]}` body, mirroring
/// `pm_guard_deny_by_default.rs`'s `spawn_mock_daemon`.
///
/// Test: used by `resolve_in_session_rename_target_confirmed`,
/// `resolve_in_session_rename_target_refuses_on_pane_mismatch`,
/// `resolve_in_session_rename_target_refuses_when_record_not_found`.
async fn spawn_mock_managed_list_daemon(sessions_json_array: &str) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let body = format!(r#"{{"sessions":{sessions_json_array}}}"#);
    tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.expect("accept");
        let mut buf = [0u8; 1024];
        let _ = sock.read(&mut buf).await;
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let _ = sock.write_all(resp.as_bytes()).await;
        let _ = sock.shutdown().await;
    });
    format!("http://{addr}")
}

#[tokio::test]
async fn resolve_in_session_rename_target_confirmed() {
    // The legitimate path: the daemon's record for "sess-1" carries pane_id
    // "%5", and this process's OWN current pane is also "%5" — must resolve
    // (proving the healthy path is not broken by the new guard).
    let url = spawn_mock_managed_list_daemon(
        r#"[{"id":"sess-1","name":"tm-test","state":"active","pane_id":"%5"}]"#,
    )
    .await;
    let client = reqwest::Client::new();
    let record = resolve_in_session_rename_target(
        &trusty_mpm::client::DaemonClient::with_client(client.clone(), url),
        "sess-1",
        Some("%5"),
    )
    .await
    .expect("matching pane id must resolve");
    assert_eq!(record.id, "sess-1");
}

#[tokio::test]
async fn resolve_in_session_rename_target_refuses_on_pane_mismatch() {
    // Causality proof: against PRE-FIX code (a bare `std::env::var` read with
    // no cross-check), this exact scenario — a sibling pane holding the same
    // inherited `TM_MANAGED_SESSION_ID` — would proceed to rename "sess-1"
    // unconditionally. With the fix, the record's own pane_id ("%5") does NOT
    // match this process's current pane ("%9"), so it must refuse.
    let url = spawn_mock_managed_list_daemon(
        r#"[{"id":"sess-1","name":"tm-test","state":"active","pane_id":"%5"}]"#,
    )
    .await;
    let client = reqwest::Client::new();
    let err = resolve_in_session_rename_target(
        &trusty_mpm::client::DaemonClient::with_client(client.clone(), url),
        "sess-1",
        Some("%9"),
    )
    .await
    .expect_err("mismatched pane must refuse, not rename the wrong session");
    assert!(err.contains("sess-1"));
    assert!(err.contains("%9"));
    assert!(err.contains("%5"));
}

#[tokio::test]
async fn resolve_in_session_rename_target_refuses_when_record_not_found() {
    // `session_id` is unknown to the daemon (e.g. a stale/deleted session) —
    // identity cannot be proven either, so this must also refuse rather than
    // fall through to a bare rename attempt.
    let url = spawn_mock_managed_list_daemon("[]").await;
    let client = reqwest::Client::new();
    let err = resolve_in_session_rename_target(
        &trusty_mpm::client::DaemonClient::with_client(client.clone(), url),
        "sess-1",
        Some("%5"),
    )
    .await
    .expect_err("an unresolvable record must refuse");
    assert!(err.contains("sess-1"));
}

// ── server-confirmed rename name (#3692 review HIGH-1) ──────────────────────

#[test]
fn rename_success_message_plain() {
    // The daemon confirmed exactly the requested name — plain success line.
    let msg = rename_success_message("sess-1", "tm-new", Some("tm-new"));
    assert_eq!(msg, "renamed sess-1 -> tm-new");
}

#[test]
fn rename_success_message_notes_suffix_on_collision() {
    // The daemon auto-suffixed a colliding name (#3692): the message must
    // carry the ACTUAL name and say the requested one was taken — pre-fix
    // code printed the requested name and the operator's next
    // attach/resume-by-name would target a session that doesn't exist.
    let msg = rename_success_message("sess-1", "tm-new", Some("tm-new-2"));
    assert!(
        msg.contains("tm-new-2"),
        "must print the applied name: {msg}"
    );
    assert!(
        msg.contains("was taken") && msg.contains("auto-suffixed"),
        "must explain the suffix: {msg}"
    );
}

#[test]
fn rename_success_message_falls_back_without_body() {
    // An older daemon whose response body carries no parseable `name` —
    // fall back to the requested name rather than printing nothing.
    let msg = rename_success_message("sess-1", "tm-new", None);
    assert_eq!(msg, "renamed sess-1 -> tm-new");
}

/// Spawn a one-shot mock daemon that answers the rename PATCH with `status`
/// and `body` — lets `do_rename_request` be tested end-to-end (HTTP → parse →
/// message) without a real daemon.
async fn spawn_mock_rename_daemon(status: &str, body: &str) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let resp = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.expect("accept");
        let mut buf = [0u8; 2048];
        let _ = sock.read(&mut buf).await;
        let _ = sock.write_all(resp.as_bytes()).await;
        let _ = sock.shutdown().await;
    });
    format!("http://{addr}")
}

#[tokio::test]
async fn do_rename_request_reports_server_confirmed_suffixed_name() {
    // Causality (#3692 review HIGH-1): the daemon applied `tm-new-2` (the
    // requested `tm-new` collided and was auto-suffixed). Pre-fix code never
    // read the body and reported `tm-new` — the message MUST carry the
    // daemon-confirmed name instead.
    let url = spawn_mock_rename_daemon(
        "200 OK",
        r#"{"id":"sess-1","name":"tm-new-2","state":"stopped"}"#,
    )
    .await;
    let client = reqwest::Client::new();
    let msg = do_rename_request(
        &trusty_mpm::client::DaemonClient::with_client(client.clone(), url),
        "sess-1",
        "sess-1",
        "tm-new".to_string(),
    )
    .await
    .expect("rename succeeds");
    assert!(
        msg.contains("tm-new-2"),
        "must report the daemon's applied name: {msg}"
    );
    assert!(
        msg.contains("was taken"),
        "must note the collision suffix: {msg}"
    );
}

#[tokio::test]
async fn do_rename_request_reports_plain_success() {
    // No collision: the daemon confirms exactly the requested name.
    let url = spawn_mock_rename_daemon(
        "200 OK",
        r#"{"id":"sess-1","name":"tm-new","state":"stopped"}"#,
    )
    .await;
    let client = reqwest::Client::new();
    let msg = do_rename_request(
        &trusty_mpm::client::DaemonClient::with_client(client.clone(), url),
        "sess-1",
        "sess-1",
        "tm-new".to_string(),
    )
    .await
    .expect("rename succeeds");
    assert_eq!(msg, "renamed sess-1 -> tm-new");
}

#[tokio::test]
async fn do_rename_request_surfaces_daemon_500_body() {
    // #5001, live repro: `sessions.json` was corrupt, so `SessionManager::rename`
    // failed at `store.all()` and the route's unmapped-error arm returned 500
    // with the reason IN THE BODY. The CLI called `error_for_status()`, which
    // DISCARDS the body, so the operator saw only:
    //   "HTTP status server error (500 Internal Server Error) for url (…)"
    // The body text — the only actionable part — must reach the error message.
    // This is the exact body the live daemon returned (verified by curl).
    let body = "store error: session store serialization error: \
                trailing characters at line 3755 column 2";
    let url = spawn_mock_rename_daemon("500 Internal Server Error", body).await;
    let client = reqwest::Client::new();
    let err = do_rename_request(
        &trusty_mpm::client::DaemonClient::with_client(client.clone(), url),
        "sess-1",
        "sess-1",
        "tm-code".to_string(),
    )
    .await
    .expect_err("a 500 must fail");
    let msg = err.to_string();
    // The load-bearing assertion: the DAEMON'S OWN text, not just "500".
    // `error_for_status()` can never satisfy this — it never reads the body.
    assert!(
        msg.contains("session store serialization error"),
        "the daemon's reason must reach the operator: {msg}"
    );
    assert!(
        msg.contains("line 3755 column 2"),
        "the full body must survive, not a truncated prefix: {msg}"
    );
}

#[tokio::test]
async fn do_rename_request_reports_bare_status_when_500_body_is_empty() {
    // Guard the fallback: a daemon that 500s with NO body must still produce a
    // message naming the status, never an empty/confusing error. This pins the
    // `detail.is_empty()` branch so a later refactor cannot silently drop it.
    let url = spawn_mock_rename_daemon("500 Internal Server Error", "").await;
    let client = reqwest::Client::new();
    let err = do_rename_request(
        &trusty_mpm::client::DaemonClient::with_client(client.clone(), url),
        "sess-1",
        "sess-1",
        "tm-code".to_string(),
    )
    .await
    .expect_err("a 500 must fail");
    let msg = err.to_string();
    assert!(msg.contains("500"), "must name the status: {msg}");
    assert!(
        msg.contains("no detail"),
        "must say the daemon sent nothing rather than print an empty reason: {msg}"
    );
}

/// Set in the child run of the test below, which makes it the probe.
const RENAME_CHILD_ENV: &str = "TM_TEST_10754_RENAME_CHILD";

/// #10754: De1 key map (Bob 11-06) — the tui's rename hook returns a 400's
/// text as its error, which the tui shows as a notice, and writes nothing to
/// stderr, where it would land on the tui's screen.
///
/// The probe runs in a child copy of this test binary, so the parent reads
/// the child's real stderr; libtest's capture would hide an `eprintln!`.
#[tokio::test]
async fn tui_rename_hook_returns_the_refusal_and_writes_no_stderr() {
    const REFUSAL: &str = "name 'x y' is not a valid session name";
    if std::env::var_os(RENAME_CHILD_ENV).is_some() {
        let url = spawn_mock_rename_daemon("400 Bad Request", REFUSAL).await;
        let client = trusty_mpm::client::DaemonClient::with_client(reqwest::Client::new(), url);
        let hook = crate::commands::tui_session_hooks::HOOKS.rename;
        let err = hook(client, "sess-1".to_string(), "x y".to_string())
            .await
            .expect_err("a 400 is a refusal");
        println!("HOOK-ERROR<{err:#}>");
        return;
    }
    let name = format!(
        "{}::tui_rename_hook_returns_the_refusal_and_writes_no_stderr",
        module_path!().split_once("::").map_or("", |(_, rest)| rest)
    );
    let out = std::process::Command::new(std::env::current_exe().expect("test binary"))
        .args([name.as_str(), "--exact", "--nocapture", "--test-threads=1"])
        .env(RENAME_CHILD_ENV, "1")
        .output()
        .expect("run the child probe");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "child failed:\n{stdout}\n{stderr}");
    assert!(
        stdout.contains(&format!("HOOK-ERROR<rename rejected: {REFUSAL}>")),
        "the refusal is the returned text: {stdout}"
    );
    assert!(
        !stderr.contains(REFUSAL),
        "the hook wrote to stderr: {stderr}"
    );
}

/// A one-shot mock daemon answering `status`/`body` that hands back the
/// request's first line (#11090).
async fn spawn_recording_daemon(
    status: &str,
    body: &str,
) -> (String, tokio::sync::oneshot::Receiver<String>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let resp = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let (tx, rx) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.expect("accept");
        let mut buf = [0u8; 4096];
        let n = sock.read(&mut buf).await.unwrap_or(0);
        let request = String::from_utf8_lossy(&buf[..n]).to_string();
        let _ = tx.send(request);
        let _ = sock.write_all(resp.as_bytes()).await;
        let _ = sock.shutdown().await;
    });
    (format!("http://{addr}"), rx)
}

/// #11090: a launch session renames through `PATCH /sessions/{id}/name`,
/// and the message names the name the daemon applied.
/// Test: this function IS the test.
#[tokio::test]
async fn legacy_rename_request_reports_the_applied_name_11090() {
    let (url, request) =
        spawn_recording_daemon("200 OK", r#"{"id":"u-1","name":"tm-new-02"}"#).await;
    let daemon = trusty_mpm::client::DaemonClient::with_client(reqwest::Client::new(), url);
    let msg = legacy_rename_request(&daemon, "tm-repoa", "tm-new".to_string())
        .await
        .expect("rename succeeds");
    assert_eq!(
        msg,
        "renamed tm-repoa -> tm-new-02 (requested name 'tm-new' was taken; auto-suffixed)"
    );
    let request = request.await.expect("request seen");
    assert!(
        request.starts_with("PATCH /sessions/tm-repoa/name "),
        "{request}"
    );
    assert!(request.contains(r#""name":"tm-new""#), "{request}");
}

/// #11090: an unknown target is named, not reported as a managed miss only.
/// Test: this function IS the test.
#[tokio::test]
async fn legacy_rename_request_404_names_the_session_11090() {
    let (url, _request) = spawn_recording_daemon("404 Not Found", "{}").await;
    let daemon = trusty_mpm::client::DaemonClient::with_client(reqwest::Client::new(), url);
    let err = legacy_rename_request(&daemon, "tm-nope", "tm-x".to_string())
        .await
        .expect_err("404 fails");
    assert!(
        err.to_string().contains("session 'tm-nope' not found"),
        "{err}"
    );
}
