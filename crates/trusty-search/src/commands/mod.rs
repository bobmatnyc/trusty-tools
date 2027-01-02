//! CLI subcommand handlers.
//!
//! Why: `main()` was a 2.7k-line file mixing clap argument definitions with
//! subcommand implementations and ~50 helper functions. This module splits
//! each `Commands::*` variant into its own handler plus a set of shared
//! support modules (`format`, `index_resolve`,
//! `reindex_engine`, `doctor_checks`, `doctor_pipeline`) so `main.rs` becomes
//! a thin clap-to-handler dispatcher.
//!
//! What: one module per subcommand, plus a set of shared helper modules.
//! Handlers take the parsed argument fields plus any global flags they need
//! (`index`, `json`). They return `Result<()>` and bubble user-facing errors
//! via `anyhow::bail!` / `Err(...)` — the central `main()` dispatcher prints
//! the friendly red-✗ line and chooses the exit code (issue #104, so
//! handlers are testable without forking a process).
//!
//! Test: `cargo build && cargo test --workspace` — no behaviour change; the
//! refactor is purely structural.

// Shared support modules
// #9214: shared socket-call error mapping for the subcommands moved off HTTP.
pub(crate) mod daemon_rpc;
pub mod doctor_checks;
pub(crate) mod doctor_pipeline;
pub mod format;
pub mod index_resolve;
pub mod log_rotation;
pub mod reindex_engine;
pub(crate) mod reindex_ui;

// Shared startup sanity checks (Fix D, issue #747)
pub mod startup_checks;

// Per-subcommand handlers
pub mod add;
pub mod cleanup;
pub mod config;
pub mod convert;
// #14541: the daemon.env preflight before auto-start and restart.
pub(crate) mod daemon_env_gate;
pub mod daemon_guard;
// #10413: launchd-aware branch of the daemon guard.
pub(crate) mod daemon_guard_launchd;
#[cfg(test)]
mod daemon_guard_launchd_tests;
pub mod dashboard;
pub mod discover;
pub mod doctor;
// #8175/#8737: target resolution shared by the destructive index verbs.
pub(crate) mod explicit_target;
pub mod hook;
pub mod index;
pub(crate) mod index_action;
pub mod index_allowlist;
pub mod index_cwd_resolve;
// #10551: `index embed-missing`, the embed-only resume of a failed semantic stage.
pub(crate) mod index_embed_missing;
pub(crate) mod index_persist;
pub mod index_relocate;
pub mod index_remove;
// #8687: residency-independent target lookup for `index remove`.
mod index_remove_stale;
pub mod index_status;
pub mod init;
pub mod integrate;
pub mod list;
// #11085: Linux start/stop/restart on trusty_common::linux_lifecycle.
#[cfg(target_os = "linux")]
pub mod linux_lifecycle;
pub mod migrate;
pub mod migrate_redb;
pub mod migrate_storage;
/// Scratch-socket daemon double for CLI tests (#6285).
#[cfg(test)]
pub(crate) mod mock_socket;
pub mod monitor;
pub mod port;
pub(crate) mod prior_index_count;
// #6822: the scalar-precision backfill command.
// #9169 PR-B1: `trusty-search project map|park|unpark|pin|rebuild-map`.
pub mod project;
pub mod prune;
pub mod prune_orphans;
pub mod quantize;
pub mod query;
pub mod reindex;
pub mod remove;
pub mod search;
// #11625: `lexical`, `semantic` and `kg` lane verbs.
pub mod search_lane_verbs;
pub mod search_verbs;
mod search_verbs_render;
pub mod serve;
// #5264: working-directory index scoping for a bare `serve` MCP session.
pub mod serve_scope;
// #14194: the one warm request a pinned session sends at startup.
pub(crate) mod serve_warm;
pub mod service;
// #4823: reading/preserving an already-installed launchd unit so regeneration
// does not silently discard deliberate operator configuration.
pub mod service_unit;
// #8686: a restart that proves the old daemon, detached or not, is gone.
pub mod service_restart;
#[cfg(test)]
mod service_restart_tests;
pub mod setup;
pub mod start;
pub mod start_restore;
pub mod status;
pub mod stop;
pub mod upgrade;
pub mod watch;

/// Shared y/N confirmation prompt used by `prune` and `prune-orphans`.
///
/// Why: both prune commands need the same interactive confirmation gate;
///      extracting here removes duplication and makes the UX consistent.
/// What: prints `<prompt> [y/N] ` to stdout, reads one line from stdin,
///       returns `true` when the trimmed reply starts with `y` or `Y`.
/// Test: bypassed in callers via `interactive=false`; always returns `false`
///       without consuming stdin when the caller skips it.
pub(crate) fn confirm(prompt: &str) -> anyhow::Result<bool> {
    use std::io::{BufRead, Write};
    print!("{} [y/N] ", prompt);
    std::io::stdout().flush().ok();
    let stdin = std::io::stdin();
    let mut line = String::new();
    stdin.lock().read_line(&mut line)?;
    let answer = line.trim();
    Ok(matches!(answer.chars().next(), Some('y') | Some('Y')))
}
