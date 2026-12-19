//! The bound on a listener's graceful shutdown (#13508).
//!
//! Why: axum's graceful shutdown waits for every open connection, so one peer
//! that stopped reading, or one stream with no end, kept the console from
//! exiting until it was killed, and the work after serving never ran.
//! What: [`announced`] tells [`bounded`] when the shutdown signal came;
//! [`bounded`] then waits at most [`SHUTDOWN_DRAIN`] for the open connections.
//! Test: `tailnet_peer/drain_tests.rs`.

use std::io;
use std::net::SocketAddr;
use std::time::Duration;

use tokio::sync::oneshot;

/// How long open responses may take to finish once shutdown began.
///
/// What: 5 s, well inside the 60 s `trusty_common::shutdown` grants between
/// SIGTERM and SIGKILL, so the console socket's own drain and the discovery
/// file's removal still run after it.
pub const SHUTDOWN_DRAIN: Duration = Duration::from_secs(5);

/// `shutdown` for the server, and a receiver that hears when it resolved.
///
/// Test: `a_stalled_peer_cannot_hold_the_loopback_shutdown`.
pub(super) fn announced(
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> (
    impl Future<Output = ()> + Send + 'static,
    oneshot::Receiver<()>,
) {
    let (fired, stopping) = oneshot::channel::<()>();
    let stop = async move {
        shutdown.await;
        let _ = fired.send(());
    };
    (stop, stopping)
}

/// Runs `served`, the server whose shutdown signal `stopping` hears, and
/// returns once it has drained or [`SHUTDOWN_DRAIN`] after that signal,
/// whichever is first.
///
/// What: until the signal nothing is bounded. At the bound the connections
/// still open on `local` are logged and left: they end when the process
/// exits. That is a success, not a server error, so the caller's cleanup
/// runs. `served` is the built server future, not a closure that builds it:
/// a future generic over axum's builder cannot be proven `Send`.
/// Test: `a_stalled_peer_cannot_hold_the_loopback_shutdown`,
/// `a_stalled_peer_cannot_hold_the_tailnet_shutdown`.
///
/// # Errors
/// The server's own.
pub(super) async fn bounded(
    local: SocketAddr,
    stopping: oneshot::Receiver<()>,
    served: impl Future<Output = io::Result<()>>,
) -> io::Result<()> {
    let overdue = async move {
        if stopping.await.is_err() {
            // The server dropped the signal unfired: `served` says why.
            std::future::pending::<()>().await;
        }
        tokio::time::sleep(SHUTDOWN_DRAIN).await;
    };
    tokio::select! {
        biased;
        done = served => done,
        () = overdue => {
            tracing::warn!(
                "trusty-console listener {local}: connections still open {SHUTDOWN_DRAIN:?} \
                 after shutdown began; cutting them off"
            );
            Ok(())
        }
    }
}
