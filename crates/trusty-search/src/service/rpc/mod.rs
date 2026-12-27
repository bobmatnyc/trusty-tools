//! The JSON-RPC methods the daemon serves on its Unix socket (#6285).
//!
//! Why: `service::socket` owns the transport — bind, peer check, framing,
//! accept loop — and nothing about which methods exist. This module is the
//! other half, split by route family so the slices that move the remaining
//! `service::server` surface across can each add one file rather than editing
//! one.
//!
//! What: a module list, plus the one encoding helper more than one family needs.
//! Every family registers itself into the router `socket::build_router`
//! assembles.
//!
//! Test: each family's own `*_tests.rs`.

/// One HTTP refusal becomes one JSON-RPC error frame.
pub mod error;

/// Registration for the read families: indexes, status, config, chunks, graph,
/// and call chain (#6285 slice 2).
pub mod reads;

/// Registration for the query families: hybrid search and its fan-out, grep and
/// its fan-out, code-to-code similarity, and typeahead (#6285 slice 3).
pub mod queries;

/// Registration for the write family: index create, delete, relocate, the two
/// per-file writes, the reindex trigger, and contributed-graph ingest
/// (#6285 slice 4).
pub mod writes;

/// Registration for the streaming families: the daemon status stream and one
/// index's reindex progress stream (#6285 slice 5).
pub mod streams;

/// Registration for the operational remainder: the two config writes, the log
/// tail, the registry orphan census (#6285 slice 5.5), and the graceful-stop
/// request (#6285 slice 5.6).
pub mod admin;

/// Registration for grounded conversational Q&A (#6285 slice 5.6).
pub mod chat;

/// Registration for warm-all: start and status (#9027).
pub mod warm;

/// Registration for project-to-index resolution (#9169).
pub mod project;

/// Registration for `search.project.ensure`: find-or-create a project's index (#10531).
pub mod project_ensure;
/// Registration for the project map: map, park, unpark, pin (#9169 PR-B1).
pub mod project_map;
/// Registration for `search.project.open`: load an index, start nothing else (#14528).
pub mod project_open;

/// Registration for `search.project.health`: stored-state index counts (#10535).
pub mod project_health;

/// Registration for the dashboard's file read (#9029).
pub mod file;

/// Per-method admission and deadline lane pins for the whole socket surface
/// (#6285 slice 5, widened in slice 5.5 to every lock-taking method).
#[cfg(test)]
#[path = "lanes_tests.rs"]
mod lanes_tests;

/// The HTTP-side adapters every family's parity tests share (#9535).
#[cfg(test)]
mod test_support;

// #10738: index identity, the put reply's hash and `search.index.file.status`.
#[cfg(test)]
mod identity_10738_tests;

/// Restore both process-global memory limits when a test that touches them ends.
///
/// Why: `core::memguard`'s two limits are `AtomicU64` cells shared by the whole
/// test binary, and `/config` projects both. A case that leaves them where it
/// put them — including one that leaves them there by panicking mid-assertion —
/// becomes the next case's baseline. #7665: the reads-parity case read the cells
/// twice, once per transport, and a concurrent writer between the two reads made
/// the two bodies differ; every writer is `#[serial_test::serial]` so the reader
/// must be too, and this guard is what keeps the pinning it does from leaking.
/// What: `capture` snapshots the RESOLVED value of each limit; `Drop` writes
/// both back. Shared by `reads::tests` and `admin::tests`, which are sibling
/// private modules and so cannot reach each other's items.
/// Test: `config_over_the_socket_matches_the_http_body`,
/// `config_set_over_the_socket_matches_the_http_body`.
#[cfg(test)]
pub(crate) struct RestoreLimits {
    memory_limit_mb: Option<u64>,
    index_memory_limit_mb: Option<u64>,
}

#[cfg(test)]
impl RestoreLimits {
    pub(crate) fn capture() -> Self {
        Self {
            memory_limit_mb: crate::core::memguard::memory_limit_mb(),
            index_memory_limit_mb: crate::core::memguard::index_memory_limit_mb(),
        }
    }
}

#[cfg(test)]
impl Drop for RestoreLimits {
    fn drop(&mut self) {
        crate::core::memguard::set_memory_limit_mb(self.memory_limit_mb);
        crate::core::memguard::set_index_memory_limit_mb(self.index_memory_limit_mb);
    }
}

/// A typed report as the JSON axum would have written for it.
///
/// Why: `serde_json::to_value`, which the router applies to a typed response,
/// WIDENS an `f32` field to `f64` — a typeahead hit's `score` of `0.001f32`
/// becomes `0.0010000000474974513` — while axum serialises the struct straight
/// to text and writes `0.001`. Both name the same `f32`, but they are different
/// digits on the wire, and this surface's whole contract is that the two
/// transports answer identically. HTTP's encoding is the one eleven crates read
/// today, so the socket matches it rather than the reverse.
/// What: serialise to text, then parse — the same two steps HTTP takes, in the
/// same order, so the `f32` shortest-representation is chosen once.
///
/// Only a family whose report is a TYPED struct needs this. A core that already
/// returns `serde_json::Value` holds the widened `f64` on BOTH transports, so
/// the two agree already. Slice 4 reaches it from `writes` as well as `queries`
/// — `IngestGraphResponse` carries no `f32` TODAY, and routing it through here
/// is what keeps that a detail of the struct rather than a thing a reader has to
/// check before adding a field.
///
/// # Errors
///
/// Never in practice: `T` is a report this daemon just built, and a report that
/// cannot serialise cannot be sent over HTTP either. Reported as an internal
/// error rather than unwrapped, because a panic here would take the connection
/// down instead of answering the caller.
/// Test: `typeahead_over_the_socket_matches_the_http_body`,
/// `grep_over_the_socket_matches_the_http_body`,
/// `graph_ingest_over_the_socket_matches_the_http_body`.
pub(crate) fn as_http_body<T: serde::Serialize>(
    report: T,
) -> Result<serde_json::Value, trusty_common::uds::server::RpcError> {
    use trusty_common::uds::server::{RpcError, CODE_INTERNAL_ERROR};

    let text = serde_json::to_string(&report).map_err(|e| {
        tracing::error!(error = %e, "rpc: a report could not be serialised");
        RpcError::new(
            CODE_INTERNAL_ERROR,
            format!("could not serialise the report: {e}"),
        )
    })?;
    serde_json::from_str(&text).map_err(|e| {
        tracing::error!(error = %e, "rpc: a serialised report could not be re-read");
        RpcError::new(
            CODE_INTERNAL_ERROR,
            format!("could not re-read the report: {e}"),
        )
    })
}
