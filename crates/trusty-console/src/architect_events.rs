//! The open half of `GET /api/architect/events` (#13508).
//!
//! Why: the dashboard crate opens no socket and runs no executor, so the
//! console holds the connection: it turns the dashboard's [`EventStream`]
//! into a response body, and ends the open streams when the console stops.
//! What: `body` is the SSE body; [`closing_streams`] wraps the listeners'
//! shutdown signal.
//! Test: `tests/architect_dashboard_events.rs`,
//! `tests/architect_dashboard_events_fd_flat.rs`.

use std::convert::Infallible;
use std::future::{poll_fn, ready};
use std::sync::Arc;

use axum::body::{Body, Bytes};
use futures_util::StreamExt;
use futures_util::future::BoxFuture;
use futures_util::stream::{once, unfold};
use trusty_architect::dashboard::serve::{EventStream, HEARTBEAT, HEARTBEAT_FRAME};

use super::mount::Mount;
use crate::server::AppState;

/// The SSE body: `opening`, then one frame per event, and a heartbeat
/// comment after each [`HEARTBEAT`] of silence.
///
/// Why: a page must hear of a change at once and an idle connection must
/// carry traffic, so a dead peer is noticed.
/// What: waits on the stream's waker, so an open page holds no thread. The
/// body ends when the dashboard ends the stream (a store it cannot scan, or
/// shutdown). Dropping the body, as the server does when the client leaves,
/// drops the subscription.
/// Test: `silence_carries_a_heartbeat`,
/// `a_client_that_leaves_releases_its_subscription`.
pub(super) fn body(opening: Vec<u8>, stream: Arc<EventStream>) -> Body {
    let head = once(ready(Ok::<_, Infallible>(Bytes::from(opening))));
    let tail = unfold(stream, |stream| async move {
        let next = poll_fn(|cx| stream.poll_event(cx));
        let frame = match tokio::time::timeout(HEARTBEAT, next).await {
            Ok(Some(event)) => Bytes::from(event.frame()),
            Ok(None) => return None,
            Err(_) => Bytes::from_static(HEARTBEAT_FRAME),
        };
        Some((Ok::<_, Infallible>(frame), stream))
    });
    Body::from_stream(head.chain(tail))
}

/// `shutdown`, then the end of every event stream the mount in `state` serves.
///
/// Why: a graceful shutdown waits for every open response, and an event
/// stream has no end of its own.
/// What: each future from the returned closure awaits one from `shutdown`,
/// then calls `Dashboard::close_events`, which is safe to repeat. With no
/// ready mount it is `shutdown` alone. A peer that has stopped reading cannot
/// take its stream's end; the listeners' `SHUTDOWN_DRAIN` bounds that wait.
/// Test: `an_open_stream_does_not_delay_shutdown`,
/// `the_served_console_ends_its_streams_at_sigterm`.
pub fn closing_streams<S, F>(
    state: &AppState,
    shutdown: S,
) -> impl Fn() -> BoxFuture<'static, ()> + use<S, F>
where
    S: Fn() -> F,
    F: Future<Output = ()> + Send + 'static,
{
    let dash = match state.architect_dashboard() {
        Some(Mount::Ready(dash)) => Some(Arc::clone(dash)),
        Some(Mount::Unavailable(_)) | None => None,
    };
    move || {
        let (stop, dash) = (shutdown(), dash.clone());
        Box::pin(async move {
            stop.await;
            if let Some(dash) = dash {
                dash.close_events();
            }
        })
    }
}
