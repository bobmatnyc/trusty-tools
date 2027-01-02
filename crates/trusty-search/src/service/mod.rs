pub mod boot_markers;
pub mod call_chain;
#[cfg(feature = "candle")]
pub mod candle_embedder;
pub mod colocated_storage;
pub mod concurrency;
pub mod config;
pub mod constants;
pub mod context_inference;
// #8085, #8958: in-process re-open of a transiently quarantined corpus.
pub mod corpus_reopen;
#[cfg(test)]
mod corpus_reopen_tests;
pub mod daemon;
pub mod daemon_client;
// #14541: the start-time `daemon.env` save keeps keys it does not own.
pub mod daemon_env_save;
pub(crate) mod data_dir;
pub mod early_stop;
pub mod embed_pool;
pub mod embedder_supervisor;
// #9059: hold an index whose exclude globs do not parse.
pub(crate) mod exclude_hold;
// #9029: one indexed file's content and its diff against HEAD.
pub(crate) mod file_view;
pub mod fs_discovery;
pub mod grep;
// #7674: glob normalization, matching and the zero-match diagnostic for `/grep`.
pub mod grep_glob;
pub(crate) mod index_admission;
pub mod index_budget;
// #10738: the persisted `(instance_id, generation)` index identity.
pub mod index_identity;
pub mod indexed_files;
pub mod lazy_loader;
// #13752: public so the binary's boot restore reuses the schema-chain gate.
pub mod lazy_restore;
// #8270: the daemon reopens its stderr log after a newsyslog rotation.
#[cfg(unix)]
pub mod log_reopen;
pub mod mcp_descriptor;
pub mod metrics;
pub mod network_fs;
pub mod orphan_reaper;
// #6371: the read-only census the console's cleanup action lists before it
// deletes anything. Sits beside the reaper because it routes the reap decision
// through `orphan_reaper::is_reapable_orphan`.
pub mod orphan_report;
pub mod persistence;
pub mod persistence_loader;
pub mod persistence_timestamps;
// #9169 PR-B1: `project-map.toml` — migration, park and pin rules, and boot.
pub mod project_map_boot;
pub mod project_map_state;
// #9169: project (name, owner/repo, path) → its one live index.
pub mod project_resolve;
pub mod query_timeout;
pub mod reconcile;
// #10664 D3b: the daemon-wide automatic rebuild queue for embedder mismatches.
pub mod auto_rebuild;
pub mod reindex;
pub mod roots_registry;
// #8883: indexes this daemon serves but never rebuilds.
pub(crate) mod serve_only;
// #11655: per-index source and office/PDF size caps.
pub mod server;
pub mod shutdown_budget;
pub mod size_caps;
// #9459: close every redb corpus before `process::exit(0)` skips its `Drop`.
pub mod shutdown_close;
pub mod shutdown_flush;
// #6285 (ADR-0032): the hardened UDS listener the daemon serves alongside its
// HTTP listener while the route families migrate.
/// The methods `socket` serves, one module per route family (#6285).
pub mod rpc;
pub mod socket;
pub mod stall_tracker;
// #13800: the embedder init wait that keeps a late success.
pub mod embedder_init_wait;
#[cfg(test)]
mod embedder_init_wait_tests;
// #12840: one daemon per production data dir, on the production socket.
pub mod start_socket_gate;
// #8438: the registry-resolved storage layout every write path resolves through.
pub(crate) mod storage_layout;
pub mod timeout_recovery;
// #12365: rescan of roots.toml roots a warm-boot probe stall skipped.
pub mod skipped_root_recovery;
pub mod ui;
// #10551: embed only the chunks with no vector, by hand or on a backoff.
pub mod embed_missing;
#[cfg(test)]
pub(crate) mod embed_missing_support_tests;
pub mod embed_retry;
// #8726: demote a `ready` semantic stage short of vectors and queue its backfill.
pub mod vector_gap;
pub mod walker;
pub mod warm_boot;
// #4213 / #4721: shared "run this one test alone in a child process with the
// environment supplied at spawn" helper — the technique that actually excludes
// concurrent non-serial tests, unlike `#[serial]` + an in-process `set_var`.
// #6369 hoisted it from `reindex` to `service` so the registry-census tests in
// `rpc::admin` can reach it too.
#[cfg(test)]
pub(crate) mod test_isolation;
pub mod watch_loop;
// #12159: the index budget for the watcher's new-file ingest.
pub(crate) mod watch_budget;
#[cfg(test)]
mod watch_budget_tests;
// #14284: whether a stored file is proven deleted, for the rescan and the watcher.
pub(crate) mod deletion_proof;
// #14284: the one rescan retry an index has outstanding, split from watch_rescan.
pub(crate) mod rescan_retry;
// #14284: the files a rescan sweep judges, split from watch_rescan.
pub(crate) mod stored_files;
pub mod watch_rescan;
// #7434: per-root watch identity and state for a multi-root index.
pub mod watch_roots;
// #13721: what the watcher hands the OS, and the consumer's skip test.
pub(crate) mod watch_scope;
// #13721: per-child OS watches plus a root-level poll behind `FileWatcher`.
pub(crate) mod split_watcher;
#[cfg(test)]
pub(crate) mod watch_test_support;
pub mod watcher;
pub mod watcher_manager;
// #9339: bounded OS-watcher start behind `FileWatcher::start`.
pub(crate) mod watcher_start;
// #9315: bounded OS-watcher teardown behind `WatcherTask`.
pub(crate) mod watcher_teardown;
// #8922: the walker's admission decision for a pushed `index_file` write.
pub(crate) mod write_admission;

// #8922: every ingest path against one fixture tree.
#[cfg(test)]
mod excludes_8922_tests;
// #9059: every ingest path against an index held by an invalid exclude glob.
#[cfg(test)]
mod exclude_hold_9059_tests;
// #9230: every delete path stamps the corpus only when its rows left redb.
#[cfg(test)]
mod delete_stamp_9230_tests;
// #14411: a watcher save keeps the old rows until the new ones are committed.
#[cfg(test)]
mod watch_save_5264_tests;
// #7434: the same fail-closed delete and stamp, under an additional root.
#[cfg(test)]
mod delete_stamp_7434_tests;

pub use mcp_descriptor::SearchMcpService;

pub use config::{load_user_config, LoadedUserConfig, SearchConfigError, UserConfigError};
// #9214: `DEFAULT_PORT`, `HttpListener`, `run_daemon_with`, `http_addr_path`
// and `write_http_addr_file` went with the `:7878` bind.
pub use daemon::{
    bootstrap_process_env, daemon_env_path, daemon_lock_path, daemon_port_path, is_already_running,
    load_daemon_env, load_daemon_env_early, load_daemon_env_early_for, parse_daemon_env,
    remove_daemon_files_if_unheld, run_daemon, running_daemon_pid, DaemonEnvPair, DaemonEnvReject,
    DaemonError, StaleLockRemoval, PERSISTED_ENV_VARS,
};
pub use daemon_env_save::{
    preflight_daemon_env, preflight_daemon_env_at, save_daemon_env, DaemonEnvSaveError,
};
pub use indexed_files::IndexedFiles;
pub use server::SearchAppState;
pub use watch_loop::{spawn_watch_loop, WatcherTask};
pub use watch_roots::{RootWatchReport, RootWatchState, WatchedRoot};
pub use watcher::{FileWatcher, WatchEvent};
pub use watcher_manager::WatcherManager;
