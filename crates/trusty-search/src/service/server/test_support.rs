//! Shared helper for allocating index-root directories in tests without
//! tripping the sensitive-path denylist (issue #3955).
//!
//! Why: `tempfile::tempdir()` roots under `std::env::temp_dir()`, which
//! resolves to `/var/folders/…` by default on macOS and `/tmp` on Linux —
//! both hard-denylisted by `crate::allowlist::SENSITIVE_PATH_PREFIXES`. A
//! `create_index`/`relocate_index` test that hands such a path straight to
//! the handler gets refused with `400` for a reason unrelated to what the
//! test is actually checking.
//!
//! Several tests independently worked around this by rooting a
//! `tempfile::Builder` dir at `<checkout>/target/…` instead. That helps when
//! `$TMPDIR` is the problem, but not when the *checkout itself* lives under
//! a denylisted prefix: `is_denied` matches the full, checkout-independent
//! path string, so a worktree placed under `/private/tmp` (as could happen
//! before the harness-level guard added in #3978) denies `target/…` too —
//! every path under such a checkout starts with `/private/tmp`. A directory
//! anchored at `$HOME` under a name that appears in none of
//! `SENSITIVE_HOME_TOP_DIRS` / `SENSITIVE_COMPONENT_NAMES` is the one
//! location that is safe regardless of both the checkout's location and
//! `$TMPDIR` — see `crate::allowlist::is_denied_inner`'s four checks.
//!
//! What: [`allowlisted_index_root`] creates a fresh RAII-cleaned `TempDir`
//! under `$HOME/.trusty-search-test-roots/<prefix>…` and returns it
//! alongside its canonicalized path, ready to hand to
//! `CreateIndexRequest.root_path` / `RelocateIndexRequest.root_path`. Stale
//! entries older than a day are opportunistically swept on each call
//! (best-effort — a run that panics past unwind or is SIGKILLed leaks a
//! directory since `Drop` never runs; the sweep bounds that litter instead
//! of relying on cleanup happening every time).
//!
//! Test: every `create_index_*` / `relocate_index_*` test that needs a real,
//! allowlist-passing root uses this helper (`tests_1073`, `tests_2336`,
//! `tests_2984`, `tests_index`, `state_tests`). `tests_denylist` deliberately
//! keeps using raw `tempfile::tempdir()` for its two "still rejects" /
//! "opts in" tests — those exist to prove the denylist itself works, so
//! they must not use an allowlisted root.
//!
//! [`delete_answer`] is the second helper: the delete-route tests' one call
//! into `delete_index_report` (#9535). [`create_answer`] is the third: the
//! create-route tests' call into `create_index_report` (#9939).
//! [`relocate_answer`] is the fourth: the relocate-route tests' call into
//! `relocate_index_report` (#9939).

use super::indexes_relocate::{relocate_index_report, RelocateIndexRequest};
use super::router::CreateIndexRequest;
use super::{create_index_report, delete_index_report, DeleteIndexParams, SearchAppState};
use axum::http::StatusCode;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};
use tempfile::TempDir;

/// How long a leftover test-root directory survives before the next call
/// opportunistically sweeps it. Generous enough to never race a slow CI
/// test run, short enough to keep `$HOME` tidy across many local runs.
const STALE_AFTER: Duration = Duration::from_secs(24 * 60 * 60);

/// Base directory for allowlist-safe test index roots: `$HOME/.trusty-search-test-roots`.
fn test_roots_base() -> PathBuf {
    let base = crate::allowlist::test_fixtures::base_dir();
    sweep_stale_entries(&base);
    base
}

/// Best-effort removal of entries older than [`STALE_AFTER`]. Failures
/// (permission issues, concurrent removal by another test process racing
/// this one) are swallowed — this is tidiness, not correctness, and must
/// never fail a test.
fn sweep_stale_entries(base: &Path) {
    let Ok(entries) = std::fs::read_dir(base) else {
        return;
    };
    let now = SystemTime::now();
    for entry in entries.flatten() {
        let is_stale = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|age| age > STALE_AFTER);
        if is_stale {
            // Per-process allowlist files live here too; `remove_dir_all`
            // errors on a plain file, so try both.
            let _ = std::fs::remove_dir_all(entry.path());
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Create a fresh, RAII-cleaned directory under the allowlist-safe base for
/// use as an index `root_path` in tests.
///
/// Returns the `TempDir` guard (drop it to clean up immediately — keep it
/// alive for the lifetime of the test) alongside its canonicalized path,
/// since handlers under test canonicalize `root_path` before storing it and
/// tests assert against that canonical form.
pub(super) fn allowlisted_index_root(prefix: &str) -> (TempDir, PathBuf) {
    let base = test_roots_base();
    let dir = tempfile::Builder::new()
        .prefix(prefix)
        .tempdir_in(&base)
        .unwrap_or_else(|e| panic!("create tempdir under {}: {e}", base.display()));
    let canonical = std::fs::canonicalize(dir.path()).expect("canonicalize tempdir");
    // #767: the name is now literally true — the root is written into the
    // per-process test allowlist so the default-deny gate admits it. A root
    // obtained any other way is refused, exactly as in production.
    crate::allowlist::test_fixtures::approve(&canonical);
    (dir, canonical)
}

/// `DELETE /indexes/{id}`'s answer as `(status, body)`, from its transport-free
/// core (#9535).
///
/// `Ok` maps to `200`, as the former `delete_index_handler`'s `Json` wrapper did, so a
/// `200` assertion on the result means "the core answered `Ok`". A refusal keeps
/// the status and body the core returned.
pub(super) async fn delete_answer(
    state: &Arc<SearchAppState>,
    id: &str,
    params: DeleteIndexParams,
) -> (StatusCode, serde_json::Value) {
    match delete_index_report(state, id, params).await {
        Ok(body) => (StatusCode::OK, body),
        Err(refusal) => refusal,
    }
}

/// `POST /indexes`'s answer as `(status, body)`, from its transport-free core
/// (#9939).
///
/// `Ok` maps to `200`, as the former `create_index_handler`'s `Json` wrapper
/// did, so a `200` assertion on the result means "the core answered `Ok`". A
/// refusal keeps the status and body the core returned.
pub(super) async fn create_answer(
    state: &Arc<SearchAppState>,
    req: CreateIndexRequest,
) -> (StatusCode, serde_json::Value) {
    match create_index_report(state, req).await {
        Ok(body) => (StatusCode::OK, body),
        Err(refusal) => refusal,
    }
}

/// `PATCH /indexes/{id}`'s answer as `(status, body)`, from its transport-free
/// core (#9939).
///
/// `Ok` maps to `200`, as the former `relocate_index_handler`'s `Json` wrapper
/// did. A refusal keeps the status and body the core returned.
pub(super) async fn relocate_answer(
    state: &Arc<SearchAppState>,
    id: &str,
    req: RelocateIndexRequest,
) -> (StatusCode, serde_json::Value) {
    match relocate_index_report(state, id, req).await {
        Ok(body) => (StatusCode::OK, body),
        Err(refusal) => refusal,
    }
}

/// Wait until nothing holds `id`; panics at `deadline`.
///
/// Why (#14094): a load holds its index until the graph repair it starts has
/// ended. A test that asks something else of an unload waits for that first.
pub(super) async fn wait_until_unheld(
    id: &crate::core::registry::IndexId,
    deadline: tokio::time::Instant,
) {
    while let Some(held) = crate::service::reindex::unload_hold(id) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "'{}' is still held by {held}",
            id.0
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

/// [`wait_until_unheld`] for a load that ended just now: 20 s at most.
pub(super) async fn load_settled(id: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    wait_until_unheld(&crate::core::registry::IndexId::new(id), deadline).await;
}

/// Park the index once no live job holds it.
///
/// Why (#14094): a park is refused while a reindex or embed pass is live, and
/// a search can start one (the watcher resume reconciles). The callers
/// test what a park does, so an answer given while held is asked again.
pub(super) async fn park_when_unheld(
    state: &super::state::SearchAppState,
    entry: crate::service::persistence::PersistedIndex,
) -> bool {
    let id = crate::core::registry::IndexId::new(entry.id.clone());
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        wait_until_unheld(&id, deadline).await;
        let parked = crate::service::lazy_loader::cold_park_index(
            &id,
            &state.registry,
            &state.cold_store,
            entry.clone(),
            || false,
        )
        .await;
        if parked || crate::service::reindex::unload_hold(&id).is_none() {
            return parked;
        }
    }
}
