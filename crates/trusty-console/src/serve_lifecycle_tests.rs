//! End-to-end regression tests for #12849: `serve` against a held port, and
//! the metrics poller and MCP handle against a failing service.
//!
//! Why: the defect was a process-lifecycle loop (exit 1, relaunch every 10 s)
//! and a log loop (two WARN lines per failed poll). Each test drives the real
//! entry point — `run_serve`, `metrics_poller::start`, the handle's call path —
//! and reads the shared log capture, so it fails on the pre-fix code.
//! What: the bind tests hold a real socket on 127.0.0.1:0; the poller test
//! spawns a throwaway script that exits before answering `initialize`; the
//! handle test primes a connection over `sleep`, which never answers.
//! Test: `serve_exits_ok_when_a_live_console_holds_the_port_12849`,
//! `serve_reports_a_foreign_holder_once_and_waits_12849`,
//! `poller_backs_off_and_warns_once_for_a_failing_service_12849`,
//! `handle_call_timeouts_warn_once_per_run_12849`.

// #14582: declared in a test file, so no product file changes.
#[path = "installed_programs_tests.rs"]
mod installed_programs_tests;

// #14582: own HOME and PATH, set before any test runs.
#[path = "../tests/support/isolation.rs"]
mod isolation;

use std::collections::HashSet;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use crate::test_log_capture::{capture_logs, logged};

/// Lines of the shared capture that contain every one of `needles`.
fn lines_with(needles: &[&str]) -> Vec<String> {
    logged()
        .lines()
        .filter(|l| needles.iter().all(|n| l.contains(n)))
        .map(str::to_owned)
        .collect()
}

/// Run `serve --http <addr>` for at most `budget` inside a credential sandbox
/// whose console discovery file names `addr`; `None` when it was still running.
fn serve_for(addr: SocketAddr, budget: Duration) -> Option<anyhow::Result<()>> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime");
    let _env = crate::detect::ENV_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _sandbox = trusty_common::credentials::test_sandbox::CredentialSandbox::enter();
    trusty_common::write_daemon_addr("trusty-console", &addr.to_string())
        .expect("write the discovery file");
    let args = <crate::ServeArgs as clap::Parser>::parse_from([
        "serve".to_owned(),
        "--http".to_owned(),
        addr.to_string(),
    ]);
    runtime
        .block_on(async { tokio::time::timeout(budget, crate::run_serve(args)).await })
        .ok()
}

/// Why: #12849 — a hand-started console held 7788 and the LaunchAgent's
/// `serve` exited 1 every 10 s. With a live console on the port, `serve`
/// must say so once and exit successfully.
/// What: a real `/health` server on 127.0.0.1:0, named by the discovery file,
/// answering like a console; `run_serve` on that address returns `Ok` within
/// 20 s and logs exactly one line naming the address and holder.
/// Test: this test.
#[test]
#[serial_test::serial]
fn serve_exits_ok_when_a_live_console_holds_the_port_12849() {
    capture_logs();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    listener.set_nonblocking(true).expect("nonblocking");
    let addr = listener.local_addr().expect("addr");
    let holder = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("holder runtime");
        rt.block_on(async move {
            let listener = tokio::net::TcpListener::from_std(listener).expect("from_std");
            let app = axum::Router::new().route(
                "/health",
                axum::routing::get(|| async {
                    axum::Json(serde_json::json!({
                        "status": "ok",
                        "version": "0.0.0-12849",
                        "uptime_secs": 7,
                    }))
                }),
            );
            let _ = axum::serve(listener, app).await;
        });
    });
    drop(holder);

    let outcome = serve_for(addr, Duration::from_secs(20));
    match outcome {
        Some(Ok(())) => {}
        Some(Err(e)) => panic!("serve must exit successfully, got {e:#}"),
        None => panic!("serve must exit, it was still running after 20 s"),
    }
    let said = lines_with(&[&addr.to_string(), "already served by a live trusty-console"]);
    assert_eq!(said.len(), 1, "one line naming port and holder: {said:#?}");
}

/// Why: #12849 — a foreign holder must be reported once and waited out, not
/// answered with a fresh process and log line every 10 s.
/// What: a real socket on 127.0.0.1:0 that accepts and drops every
/// connection, with a stale discovery file naming it. `run_serve` is still
/// running after 3.5 s (attempts at 0, 1 and 3 s), with exactly one WARN
/// naming the address and at least one DEBUG re-check.
/// Test: this test.
#[test]
#[serial_test::serial]
fn serve_reports_a_foreign_holder_once_and_waits_12849() {
    capture_logs();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    drop(std::thread::spawn(move || {
        for conn in listener.incoming() {
            drop(conn);
        }
    }));

    let outcome = serve_for(addr, Duration::from_millis(3_500));
    if let Some(result) = outcome {
        panic!("serve must keep waiting for a foreign holder, it returned {result:?}");
    }
    let held = "is held by another process";
    let warns = lines_with(&[&addr.to_string(), held, " WARN "]);
    let debugs = lines_with(&[&addr.to_string(), held, "DEBUG"]);
    assert_eq!(warns.len(), 1, "one WARN for the holder: {warns:#?}");
    assert!(!debugs.is_empty(), "re-checks log at DEBUG");
}

/// Why: #12849 — a service whose poll fails was re-polled on a fixed cadence
/// with a WARN from the poller and the handle on every attempt.
/// What: a script that exits before `initialize` answers, polled every 50 ms
/// for 1.5 s. Every attempt logs one handle line (`initialize failed` or
/// `spawn is in backoff`); with backoff there are 2 to 8 attempts, not ~30;
/// the handle and the poller each log exactly one WARN for the service.
/// Test: this test.
#[tokio::test]
async fn poller_backs_off_and_warns_once_for_a_failing_service_12849() {
    capture_logs();
    let dir = tempfile::tempdir().expect("tempdir");
    let script = dir.path().join("fake-mcp-12849");
    std::fs::write(&script, "#!/bin/sh\nexit 0\n").expect("write script");
    std::fs::set_permissions(
        &script,
        <std::fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o755),
    )
    .expect("chmod");
    let path = script.display().to_string();

    let handle = crate::mcp_handle::McpServiceHandle::new(path.clone(), vec![]);
    crate::metrics_poller::start(
        Arc::new(handle),
        crate::metrics_poller::MetricsCache::new(),
        Duration::from_millis(50),
    );
    tokio::time::sleep(Duration::from_millis(1_500)).await;

    // Filter on the target: the poller's line quotes the handle's error text.
    let handle_target = "trusty_console::mcp_handle:";
    let attempts = lines_with(&[&path, handle_target, "initialize failed"]).len()
        + lines_with(&[&path, handle_target, "spawn is in backoff"]).len();
    assert!(
        (2..=8).contains(&attempts),
        "polls must back off: {attempts} attempts in 1.5 s at a 50 ms interval"
    );
    let handle_warns = lines_with(&[&path, " WARN ", handle_target]);
    assert_eq!(handle_warns.len(), 1, "handle WARN once: {handle_warns:#?}");
    let poll_warns = lines_with(&[&path, " WARN ", "trusty_console::metrics_poller:"]);
    assert_eq!(poll_warns.len(), 1, "poller WARN once: {poll_warns:#?}");
}

/// Why: #12849 — "McpServiceHandle: tool call/respawn failed" repeated on every
/// 30 s timeout against a slow service.
/// What: three calls on a handle primed over `sleep` (never answers), each
/// timing out at 100 ms; exactly one WARN and two DEBUG lines follow.
/// Test: this test.
#[tokio::test]
async fn handle_call_timeouts_warn_once_per_run_12849() {
    capture_logs();
    let name = "trusty-12849-timeout-probe";
    let handle = crate::mcp_handle::McpServiceHandle::new(name, vec![]);
    let tools: HashSet<String> = ["console_metrics".to_owned()].into_iter().collect();
    for _ in 0..3 {
        handle
            .prime_connected_for_test("sleep", &["30"], tools.clone())
            .await;
        let result = handle
            .call_tool_enveloped(
                "console_metrics",
                serde_json::json!({}),
                Some(Duration::from_millis(100)),
            )
            .await;
        assert!(result.is_err(), "a call to `sleep` must time out");
    }
    let failed = "tool call/respawn failed";
    let warns = lines_with(&[name, failed, " WARN "]);
    let debugs = lines_with(&[name, failed, "DEBUG"]);
    assert_eq!(warns.len(), 1, "WARN once per failing run: {warns:#?}");
    assert_eq!(debugs.len(), 2, "repeats at DEBUG: {debugs:#?}");
}
