//! The per-request admission check a router runs before any handler (#14699).
//!
//! Why: a service that decides per request whether the connected process may
//! make the call needs one seam that every route passes, the unary methods,
//! the streams and the fallback alike. A check inside each handler misses the
//! next handler someone adds.
//! What: [`RpcAdmission`], which [`super::RpcRouter::admission`] mounts. The
//! router calls it once per request, after the envelope checks and before the
//! method lookup, with the connection's peer as [`super::handle_connection`]
//! read it at accept. The peer is a value, never a task-local read, so a check
//! that the handler later moves to a spawned task still sees it.
//! Test: `admission_runs_before_every_route_and_sees_the_accept_peer`,
//! `admission_refusal_is_a_terminal_stream_frame_for_a_stream_request`,
//! `admission_may_rewrite_the_params_the_handler_receives`.

use async_trait::async_trait;

use super::RequestPeer;
use super::wire::RpcError;

/// Decides whether one request may run, before any handler sees it.
///
/// Why: see the module docs.
/// What: `peer` is `None` when the kernel reported no pid or the request did
/// not arrive over a socket (a direct [`super::RpcRouter::dispatch`] call).
/// `params` may be rewritten; the handler receives the rewritten value. An
/// `Err` is the response's error half verbatim, and no handler runs.
/// Test: `admission_runs_before_every_route_and_sees_the_accept_peer`.
#[async_trait]
pub trait RpcAdmission: Send + Sync + 'static {
    /// Admit or refuse one request.
    async fn admit(
        &self,
        peer: Option<RequestPeer>,
        method: &str,
        params: &mut serde_json::Value,
    ) -> Result<(), RpcError>;
}
