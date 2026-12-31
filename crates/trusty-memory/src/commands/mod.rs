//! Per-subcommand handlers for the `trusty-memory` binary.
//!
//! Why: Keep CLI handlers out of `lib.rs` so the library surface stays focused
//! on MCP server code while the binary stays a thin clap-to-handler shim.
//! What: One submodule per subcommand. `serve --stdio` is handled by
//! `serve_stdio_bridge` (pure daemon-bridge, PR #1080); `serve`
//! (HTTP) is wired to `crate::run_http` / `crate::run_http_dynamic` in
//! `main.rs`; `migrate` rewrites Claude settings to point at trusty-memory;
//! `service` manages the macOS launchd LaunchAgent; `setup` orchestrates
//! first-time install (data dir + launchd + Claude settings patch). The
//! former `trusty-memory-mcp-bridge` binary and UDS transport were removed
//! in PR3 of the #914 epic.
//! Test: Each submodule carries its own unit tests.

// mm-T0q: the operator-only `trusty-memory-admin` binary and its agent check.
pub mod admin_cli;
pub mod admin_gate;
// #14843: the operator-presence check of `trusty-memory-admin`.
pub mod admin_presence;
// #8645: `audit secrets --count-only` — read-only re-screen of stored drawers.
pub mod audit_secrets;
// #12742: `audit hygiene` — stale and duplicate drawer counts for the checkup.
pub mod audit_hygiene;
// #4891: ADR-0028 Migration step 3 — the read-only backfill triage report.
pub mod backfill_report;
pub mod daemon_guard;
// #8759: `daemon_lock` is gone — unused since #6286 and racy; the socket's
// singleton bind lock (`trusty_common::uds::bind_singleton_hardened`) is the
// daemon lock.
pub mod doctor;
pub mod inbox_check;
pub mod kg_rebuild;
// #5401: fold pre-#4678 punctuated entity nodes onto their cleaned twins.
pub mod kg_twin_merge;
// #277: `import kuzu` — discover and idempotently import kuzu-memory stores.
pub mod kuzu_import;
// #277: deprecated `migrate kuzu-data`, now a forwarder to `kuzu_import`.
pub mod kuzu_migrate;
pub mod legacy_kg;
pub mod link;
// #11085: Linux start/stop/restart on trusty_common::linux_lifecycle.
#[cfg(target_os = "linux")]
pub mod linux_lifecycle;
pub(crate) mod maintenance_gate;
pub mod migrate;
pub mod migrations;
pub mod monitor;
pub mod note;
// #6652: `palace stats` / `palace compact` — kg.redb measurement and rewrite.
pub mod palace;
// #9282: `palace backup` and `palace restore`.
pub mod palace_backup;
// mm-T0q: the normal binary's daemon-only `palace` verbs.
pub mod palace_client;
// #10094: `palace migrate` — the explicit format migration, and its text.
pub mod palace_migrate;
pub(crate) mod palace_migrate_render;
// #8732: `palace deletions` — read the maintenance deletion journal.
pub mod palace_deletions;
pub mod palace_reclaim;
// #9140: the apply/purge half of `palace reclaim` (ruling f0).
pub mod palace_reclaim_apply;
// #14285: export, removal and outcome of one reclaimed drawer.
pub(crate) mod palace_reclaim_drawers;
pub(crate) mod palace_reclaim_trash;
pub mod port;
pub mod prompt_context;
pub mod rooms;
pub mod send_message;
pub mod serve_stdio_bridge;
// #8351: the two MCP methods the bridge answers without the daemon.
pub mod serve_stdio_local;
// #9288: the protocol check in front of every forwarded call.
pub(crate) mod serve_stdio_protocol;
pub mod service;
pub mod setup;
pub mod single_instance;
pub mod start;
pub mod stop;
// #8645: private-copy store reads shared by the read-only reports.
pub(crate) mod store_snapshot;
pub mod upgrade;

// #9271: the lock moved out of `server` (`crate::env_test_lock`) so the
// engine's tests share it; existing callers keep this path.
#[cfg(test)]
pub(crate) use crate::env_test_lock::env_test_lock;
