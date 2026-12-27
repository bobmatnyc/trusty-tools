//! The one warm request `serve` sends at startup (#14194).
//!
//! Hermetic: each test serves its own daemon on a scratch socket.
//! Test: `cargo test -p trusty-search --bin trusty-search warm_tests`

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use trusty_common::uds::server::RpcError;
use trusty_search::service::daemon_client::DaemonClient;

use crate::commands::mock_socket::mock_daemon;
use crate::commands::serve_scope::{PinChoice, PinSource};
use crate::commands::serve_warm::spawn_session_warm;

fn pin() -> PinChoice {
    PinChoice {
        index_id: "mine".into(),
        source: PinSource::Flag,
    }
}

/// Why: the daemon must get exactly this session's id, once.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
async fn a_pinned_session_asks_once_with_its_id() {
    let calls: Arc<Mutex<Vec<(String, Value)>>> = Arc::default();
    let seen = Arc::clone(&calls);
    let daemon = mock_daemon(move |method, params| {
        seen.lock().unwrap().push((method.to_string(), params));
        Ok(json!({}))
    })
    .await;
    spawn_session_warm(&daemon.client, Some(&pin()))
        .expect("a pin sends a request")
        .await
        .expect("the task ends cleanly");
    assert_eq!(
        *calls.lock().unwrap(),
        vec![(
            "search.warm.start".to_string(),
            json!({ "index_ids": ["mine"] })
        )]
    );
}

/// Why: without a pin a request would be the warm-everything form.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
async fn an_unpinned_session_asks_nothing() {
    let absent = DaemonClient::at("/nonexistent/14194.sock");
    assert!(spawn_session_warm(&absent, None).is_none());
}

/// Why: a session starts the same with a missing, slow or refusing daemon.
/// What: for each daemon the call returns at once; the missing and refusing
/// ones also end without a panic. The slow one is still being waited on.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_missing_slow_or_refusing_daemon_never_delays_the_session() {
    let slow_calls = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&slow_calls);
    let slow = mock_daemon(move |_, _| {
        counted.fetch_add(1, Ordering::SeqCst);
        std::thread::sleep(Duration::from_secs(2));
        Ok(json!({}))
    })
    .await;
    let refusing = mock_daemon(|_, _| Err(RpcError::new(-32602, "unknown field"))).await;
    let missing = DaemonClient::at("/nonexistent/14194.sock");

    let started = Instant::now();
    let slow_task = spawn_session_warm(&slow.client, Some(&pin())).expect("sent");
    let refused = spawn_session_warm(&refusing.client, Some(&pin())).expect("sent");
    let unreached = spawn_session_warm(&missing, Some(&pin())).expect("sent");
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "the caller must not wait: {:?}",
        started.elapsed()
    );
    refused.await.expect("a refusal is contained");
    unreached.await.expect("a missing daemon is contained");
    assert!(!slow_task.is_finished(), "the slow daemon has not answered");
    slow_task.await.expect("a slow answer is contained");
    assert_eq!(slow_calls.load(Ordering::SeqCst), 1, "asked once");
}
