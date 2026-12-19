//! The bound on a listener's graceful shutdown (#13508).
//!
//! Why: axum's graceful shutdown waits for every open connection, so one peer
//! that stopped reading, or one stream with no end, kept the console from
//! exiting until it was killed, and the work after serving never ran.
//! What: [`bounded`] serves until the shutdown signal, then waits at most
//! [`SHUTDOWN_DRAIN`] for the open connections.
//! Test: `tailnet_peer/drain_tests.rs`.

use std::io;
use std::net::SocketAddr;
use std::time::Duration;

use futures_util::future::BoxFuture;
use tokio::sync::oneshot;

/// How long open responses may take to finish once shutdown began.
///
/// What: 5 s, well inside the 60 s `trusty_common::shutdown` grants between
/// SIGTERM and SIGKILL, so the console socket's own drain and the discovery
/// file's removal still run after it.
pub const SHUTDOWN_DRAIN: Duration = Duration::from_secs(5);

/// Runs the server `serve` builds over a shutdown signal, and returns once it
/// has drained or [`SHUTDOWN_DRAIN`] after `shutdown`, whichever is first.
///
/// What: until `shutdown` resolves nothing is bounded. At the bound the
/// connections still open on `local` are logged and left: they end when the
/// process exits. That is a success, not a server error, so the caller's
/// cleanup runs.
/// Test: `a_stalled_peer_cannot_hold_the_loopback_shutdown`,
/// `a_stalled_peer_cannot_hold_the_tailnet_shutdown`.
///
/// # Errors
/// The server's own.
pub(super) async fn bounded<Fut>(
    local: SocketAddr,
    shutdown: impl Future<Output = ()> + Send + 'static,
    serve: impl FnOnce(BoxFuture<'static, ()>) -> Fut,
) -> io::Result<()>
where
    Fut: IntoFuture<Output = io::Result<()>>,
{
    let (fired, stopping) = oneshot::channel::<()>();
    let served = serve(Box::pin(async move {
        shutdown.await;
        let _ = fired.send(());
    }))
    .into_future();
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
