#![allow(dead_code)]
//! A stand-in trusty-memory daemon on a temp Unix socket, for tests (#6286).
//!
//! Why: this crate's memory rigs each bound an ephemeral TCP port and served
//! trusty-memory's REST routes with axum. ADR-0032 retired that listener, so
//! every one of them has to dial a socket instead — and a copy of the accept
//! loop per rig is the duplication the workspace's common-entry-point rule
//! exists to prevent.
//!
//! What: [`spawn`] binds a socket under a `TempDir`, mounts `handler` as the
//! router's catch-all through the same [`trusty_common::uds::server`] pieces the
//! real daemon uses, and serves until the returned [`MockMemoryDaemon`] drops.
//! The handler answers a `result` value directly — a rig that needs the
//! `tools/call` envelope wraps it itself, the same way it did over HTTP.
//!
//! This is a `#[cfg(test)]` module, so it never ships.
//!
//! Test: every caller — `memory::checked_rpc::tests`,
//! `api::server::workstreams::tests`.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;
use tempfile::TempDir;
pub use trusty_common::uds::server::RpcError;
use trusty_common::uds::server::{RpcFallback, RpcRouter, RpcServeOptions, serve_until};

/// What one mock call answers, as a boxed future.
///
/// Boxed rather than generic because one rig's handler awaits a `watch`
/// channel: it cannot be a plain function of its arguments. `Err` is how a rig
/// makes the daemon refuse — the palace-missing case `ensure_palace` branches
/// on used a JSON-RPC error body over HTTP too.
pub type MockFuture = Pin<Box<dyn Future<Output = Result<Value, RpcError>> + Send>>;

/// A running mock daemon. Dropping it stops the accept loop and removes the
/// socket with its temp directory.
pub struct MockMemoryDaemon {
    socket: PathBuf,
    _dir: TempDir,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
}

impl MockMemoryDaemon {
    /// The path a client under test should dial.
    pub fn socket(&self) -> &Path {
        &self.socket
    }
}

impl Drop for MockMemoryDaemon {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
    }
}

/// The catch-all that hands every method to the test's closure.
struct MockFallback<F> {
    handler: F,
    /// The `protocol_version` this daemon reports to `memory.protocol` (#9538).
    protocol: u64,
}

#[async_trait]
impl<F> RpcFallback for MockFallback<F>
where
    F: Fn(&str, Value) -> MockFuture + Send + Sync + 'static,
{
    async fn call(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        // #9538: every checked client asks first; a handler that answered
        // `always(..)` would hand back a body the check cannot read.
        if method == trusty_common::memory_rpc::METHOD_PROTOCOL {
            return Ok(serde_json::json!({ "protocol_version": self.protocol }));
        }
        (self.handler)(method, params).await
    }
}

/// Start a mock daemon answering every method through `handler`.
///
/// # Panics
///
/// When the socket cannot be bound — a test-only failure with no recovery.
pub async fn spawn<F>(handler: F) -> MockMemoryDaemon
where
    F: Fn(&str, Value) -> MockFuture + Send + Sync + 'static,
{
    spawn_with_protocol(
        *trusty_common::memory_rpc::SUPPORTED_MEMORY_PROTOCOLS.end(),
        handler,
    )
    .await
}

/// [`spawn`] for a daemon reporting `protocol` from `memory.protocol` (#9538).
///
/// Why: the refusal tests need a daemon from another release.
pub async fn spawn_with_protocol<F>(protocol: u64, handler: F) -> MockMemoryDaemon
where
    F: Fn(&str, Value) -> MockFuture + Send + Sync + 'static,
{
    let dir = TempDir::new().expect("tempdir for the mock socket");
    let socket = dir.path().join("memory.sock");
    let listener = trusty_common::uds::bind_hardened(&socket).expect("bind the mock socket");

    let router = Arc::new(RpcRouter::new().fallback(MockFallback { handler, protocol }));
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        serve_until(&listener, router, RpcServeOptions::default(), async {
            let _ = rx.await;
        })
        .await;
    });

    MockMemoryDaemon {
        socket,
        _dir: dir,
        shutdown: Some(tx),
    }
}

/// Wrap `inner` the way the daemon's `tools/call` arm answers.
///
/// Why: the real dispatcher stringifies a tool's result into
/// `result.content[0].text`, and the rigs assert the unwrap as well as the
/// request. Keeping the shape here means one place gets it wrong or right.
pub fn tools_call_envelope(inner: &Value) -> Value {
    serde_json::json!({ "content": [{ "type": "text", "text": inner.to_string() }] })
}

/// Sugar for a handler that answers the same value to every call.
pub fn always(result: Value) -> impl Fn(&str, Value) -> MockFuture + Send + Sync + 'static {
    move |_method, _params| {
        let result = result.clone();
        Box::pin(async move { Ok(result) })
    }
}

/// `reply`, a `memory_list` answer to `params`, cut as the daemon cuts it.
///
/// Why: #14051 — a mock that answered every row hid a truncated lookup.
/// What: mirrors `apply` in crates/trusty-memory/src/tools/byte_cap.rs, which
/// is private there: over 48 KiB of JSON (or `params.max_bytes`) only the
/// longest prefix of whole `drawers` that fits is kept, at least one, and the
/// reply says so with `truncated`, `returned`, `withheld` and a notice.
/// `full: true` lifts the ceiling. A reply with no `drawers`, or one that
/// already carries `truncated`, is unchanged.
/// Test: `crate::tools::assistant_memory::daemon::prompts_room_tests::the_mock_cuts_a_reply_at_the_daemons_ceiling`.
pub fn byte_capped(params: &Value, mut reply: Value) -> Value {
    let Some(rows) = reply["drawers"].as_array().cloned() else {
        return reply;
    };
    if reply.get("truncated").is_some() {
        return reply;
    }
    reply["truncated"] = Value::Bool(false);
    let ceiling = params["max_bytes"].as_u64().unwrap_or(48 * 1024) as usize;
    let full = params["full"] == Value::Bool(true);
    if full || rows.is_empty() || reply.to_string().len() <= ceiling {
        return reply;
    }
    reply["truncated"] = Value::Bool(true);
    reply["drawers"] = Value::Null;
    let total = rows.len();
    let cut = |keep: usize| {
        let mut out = reply.clone();
        let withheld = total - keep;
        out["drawers"] = Value::Array(rows[..keep].to_vec());
        out["returned"] = Value::from(keep);
        out["withheld"] = Value::from(withheld);
        out["truncation_notice"] = Value::from(format!(
            "{withheld} of {total} drawers were withheld to keep this response under {ceiling} \
             bytes; a smaller `limit`, a `room`/`wing`/`tag` filter, or `full: true` retrieves \
             the rest."
        ));
        out
    };
    let (mut lo, mut hi) = (1, total);
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if cut(mid).to_string().len() <= ceiling {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    cut(lo)
}
