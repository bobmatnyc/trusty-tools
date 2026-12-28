//! The console's open descriptors stay flat over repeated SSE connects and
//! disconnects (#13508; #12717 was a descriptor leak).
//!
//! This file holds one test on purpose: an integration test file is its own
//! process, so no sibling test opens descriptors while the count is taken.

#![cfg(feature = "architect-dashboard")]

// #14582: own HOME and PATH, set before any test runs.
#[path = "support/isolation.rs"]
mod isolation;

#[path = "support/architect_events.rs"]
mod support;

use std::time::{Duration, Instant};

use support::{Client, EVENTS, LIMIT, Rig, Served};

/// Measured connections.
const CALLS: usize = 100;
/// Descriptors the count may grow by: the runtime's own, not one per call.
const TOLERANCE: usize = 2;

/// This process's open descriptors. Fails, never skips, when unreadable.
fn open_fds() -> usize {
    let dir = if cfg!(target_os = "linux") {
        "/proc/self/fd"
    } else {
        "/dev/fd"
    };
    std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("cannot read {dir} to count descriptors: {e}"))
        .count()
}

async fn connect_and_leave(rig: &Served) {
    drop(rig.client().await);
    rig.clients(0).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn descriptors_stay_flat_over_connects_and_disconnects() {
    let rig = Rig::new().await.serve();
    connect_and_leave(&rig).await;
    let before = open_fds();
    for _ in 0..CALLS {
        connect_and_leave(&rig).await;
    }
    // The last socket closes just after its subscription does.
    let end = Instant::now() + LIMIT;
    while open_fds() > before + TOLERANCE {
        assert!(
            Instant::now() < end,
            "open descriptors grew from {before} to {} over {CALLS} streams",
            open_fds()
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // The server still streams, and still stops.
    let mut client = Client::send(&rig.host, EVENTS).await;
    assert!(client.until(": open").await, "{}", client.seen);
    rig.stop.send(true).expect("the server runs");
    tokio::time::timeout(LIMIT, rig.task)
        .await
        .expect("the open stream held the shutdown")
        .expect("server task")
        .expect("server");
}
