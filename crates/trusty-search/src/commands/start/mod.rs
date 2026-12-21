//! Handler for `trusty-search start` — boots the HTTP daemon.
//!
//! Why: the original `start.rs` (~1 085 SLOC) exceeded the 500-SLOC production
//! cap (issue #1178, epic #607). This module is the thin re-export facade after
//! splitting into focused submodules:
//!   - `restore`  — warm-boot index restoration (`restore_indexes`)
//!   - `embedder` — embedder construction and adapter types
//!     (`build_embedder`, `UdsEmbedderAdapter`, `LazySlotEmbedderAdapter`,
//!     `tune_batch_size_for_provider`)
//!   - `graceful_bootstrap` — background ort→python hot-swap orchestrator
//!     (epic #3524 slice 6, PR 3/5)
//!   - `swap_back_watchdog` — background python→ort swap-back watchdog on
//!     confirmed sidecar death (epic #3524 slice 6, PR 4/5)
//!   - `daemon`   — main boot sequence (`handle_start`)
//!
//! What: re-exports `handle_start` (the public CLI entry point) and the
//! `pub(crate)` re-exports of `derive_warm_boot_stages`, `WarmBootInputs`,
//! and `canonicalize_best_effort` that formerly lived at the top of `start.rs`
//! and are consumed by the tests and by `service::lazy_loader`.
//!
//! Test: `start/tests.rs` — all 14 unit tests pass.

// #9214: the `start` flags, moved out of `main.rs` (frozen line-cap budget).
pub(crate) mod args;
mod daemon;
mod embedder;
mod embedder_fallback;
mod embedder_split;
mod graceful_bootstrap;
// #13800: the embedder init wait that keeps a late success.
mod init_wait;
// #8149 / #8176: the two isolation decisions `handle_start` used to make as
// inline branches no test could reach — which data dir every per-instance path
// derives from, and whether an explicit one may auto-discover.
mod isolation;
// #9970: the python intent behind the installed embedder, for the agent note.
mod python_intent;
// #12582: bootstrap, watch and re-arm the graceful python embedder.
mod python_rearm;
// #4395: ownership-aware orphan reaping — the reaper `daemon` calls before it
// starts, which used to match by process name alone.
// #8686: `service restart` scopes its kill set with the same plan.
pub(crate) mod reap_orphans;
mod restore;
// #10358: a launchd copy that loses the lock to a healthy peer stands by.
mod standby;
mod swap_back_watchdog;

#[cfg(test)]
mod standby_tests;
#[cfg(test)]
mod tests;

// #4846: the dead-entry budget regression tests. A sibling of `tests` because
// they need their own fixtures (a walkable tracked-root tree) and assert on
// cost rather than on a return value.
#[cfg(test)]
mod tests_4846;

// #4045: single-registration-per-corpus, asserted on the registry that warm
// boot populates and driven through the colocated discovery scan — the path
// #3929 came in through, which the #2305 / #2336 call-site guards do not sit on.
#[cfg(test)]
mod tests_4045;

// #9169: the boot salvage never writes a parked row, nor any row without the map.
#[cfg(test)]
mod tests_9169;

// #12365: a probe-stalled warm-boot entry is parked cold, not dropped.
#[cfg(test)]
mod tests_12365;

// #13137: a flagged sensitive-path approval survives warm-boot restore.
#[cfg(test)]
mod tests_13137;

// #9949: the python bootstrap keeps retrying in the background past a slow start.
#[cfg(test)]
mod tests_9949;

// #13800: a slow first bootstrap still installs the embedder after the deadline.
#[cfg(test)]
mod tests_13800;

// #9968: the eager python path looks up the launcher before the venv build.
#[cfg(test)]
mod tests_9968;

// #9970: the agent note on search while the python venv installs.
#[cfg(test)]
mod tests_9970;

// Epic #3524 slice 7: repeated ort<->python swap-back cycle bench/soak
// coverage (fast deterministic tests + an opt-in real-hardware soak). A
// sibling of `tests` rather than folded into it because `tests.rs` is
// owned by an in-flight PR (the Apple-Silicon default-flip) this work must
// not conflict with.
#[cfg(test)]
mod swap_back_cycle_soak_tests;

// Public entry point consumed by `commands/mod.rs`.
pub use args::StartArgs;
pub use daemon::handle_start;
// #11085: the Linux lifecycle resolves the data dir with start's own rule.
#[cfg(target_os = "linux")]
pub(crate) use isolation::{resolve_data_dir_override, DATA_DIR_ENV};

// Re-exports that formerly lived at the top of `start.rs` and are consumed by
// the test module below (via `use super::*`) and by service::lazy_loader /
// service::warm_boot callers.
//
// Issue #993: `WarmBootInputs` and `derive_warm_boot_stages` moved to
// `service::warm_boot::stages` so the lazy-restore path in the service layer
// can call them. Re-exported here so the `tests` module (which uses
// `use super::*`) can access them without changing test call sites.
#[allow(unused_imports)]
pub(crate) use crate::service::warm_boot::{derive_warm_boot_stages, WarmBootInputs};

/// Why (issue #541): `indexes.toml` may store a symlink-alias or pre-rename
/// path from a previous registration. Re-canonicalizing at warm-boot makes
/// `handle.root_path` match the absolute paths that the indexer stored in
/// chunk records, preventing `file_is_within_root` from dropping valid results.
/// This is a re-export of the canonical implementation that lives in
/// `service::warm_boot` (where it is also used for Phase 2 root-path dedup,
/// #860 / #864) so both call sites use the same function and their fallback
/// behaviour (raw path on error, `debug` log) is guaranteed identical.
/// What: calls `std::fs::canonicalize`; on `Err` logs at `debug` level and
/// returns the original path unchanged so warm-boot is never blocked.
/// Test: `canonicalize_best_effort_*` unit tests in `start/tests.rs`.
#[allow(unused_imports)]
pub(crate) use crate::service::warm_boot::canonicalize_best_effort;
