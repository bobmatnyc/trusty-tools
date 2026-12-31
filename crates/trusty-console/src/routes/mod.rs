//! HTTP route handlers extracted from `server.rs` to keep that file under the
//! 500-SLOC production cap.
//!
//! Why: P2 (#1222) adds the trusty-mpm Sessions surface — a dozen new route
//! handlers. Adding them inline to `server.rs` would push it well over the cap.
//! Grouping the session/supervisor/auto-resume handlers here keeps `server.rs`
//! focused on the router, app state, and the pre-existing metrics/SPA handlers.
//! What: re-exports the `sessions` submodule's handlers and the shared
//! `McpHandleError` → HTTP response mapping helper, the `config` submodule (#1220
//! Config tab — `/api/console/config/mpm`), plus the `origin_guard` same-origin
//! middleware that protects the destructive write routes, plus the `deletes`
//! submodule (#6360 — `DELETE` a trusty-memory palace or a trusty-search index
//! by calling the owning daemon's own teardown), the `cleanup` submodule
//! (#6371 — compact a trusty-memory palace; #6941 moved the stale-index prune
//! out of this crate and into the search dashboard), and the `verdict`
//! submodule both of those report through.
//! Test: each submodule carries its own `#[cfg(test)]` tests; the route wiring
//! is exercised by `server.rs`'s integration tests.

// #9474: the header's Architect dashboard link — discovered and probed live.
pub mod architect;
// #9979: the mpm chat turn behind the console chat page (D96).
pub mod chat;
pub mod cleanup;
pub mod config;
pub mod deletes;
// #6929: the two READ-ONLY Disk-view routes (DOC-73 §16.5) — `disk/tree` and
// `disk/worktrees/{id}`, both proxying trusty-mpm's `disk_survey` MCP tool.
pub mod disk;
// #6641: the bounded sample window + per-service transition log, as JSON and as
// a live event stream.
pub mod machine_history;
// #6517: the aggregated whole-machine + per-service status endpoint.
pub mod machine_status;
pub mod memory_rpc;
// #6641: the five per-service metrics handlers, split out of `server/mod.rs`
// when the machine-status history routes pushed it over the 500-SLOC cap.
pub mod metrics;
pub mod origin_guard;
#[cfg(test)]
mod origin_guard_tests;
// #11038: `GET /api/console/savings`, trusty-mpm's `savings_trend` MCP tool.
pub mod savings;
pub mod sessions;
pub mod verdict;

use std::time::Duration;

/// The service id the poller cache keys trusty-search's base URL under.
pub(crate) const SEARCH_SERVICE_ID: &str = "trusty-search";

/// The daemon whose socket carries `palace_delete` and `palace_compact`.
pub(crate) const MEMORY_SERVICE: &str = "trusty-memory";

/// The daemon whose socket carries the `analyze.*` methods (#6155).
///
/// Declared here beside its two siblings rather than inside `analyze_uds`, so
/// the three service ids this console dials read as one list. `analyze_uds`
/// imports it; nothing else defines it.
pub(crate) const ANALYZE_SERVICE: &str = "trusty-analyze";

/// How long one operator-driven daemon action may take, end to end.
///
/// Why not the 3s the health probe uses: tearing down a palace drops a redb
/// store and an HNSW graph, deregistering an index waits for in-flight writers
/// to quiesce, and compacting a palace walks its whole vector index. All three
/// are disk work bounded by corpus size, not by a round trip.
pub(crate) const ACTION_TIMEOUT: Duration = Duration::from_secs(30);
