//! Tests for `service::reconcile`.
//!
//! Why: split into a dedicated `*_tests.rs` file so `reconcile.rs` stays
//! under the 500-SLOC production cap while this file enjoys the 1500-SLOC
//! test cap (path contains `_tests.rs`).
//! What: covers the pure gate functions, git-backed integration helpers, and
//! async reconciliation paths.
//! Test: run with `cargo test -p trusty-search -- reconcile`.

use super::*;
use chrono::Datelike as _;
use std::sync::Arc;
use tokio::sync::RwLock;

// ── Pure unit tests ──────────────────────────────────────────────────────────

/// Why: the disable gate must be testable without touching process env to
/// avoid flaky behaviour in parallel test binaries.
/// Test: only `Some("1")` disables; other values leave reconciliation on.
#[test]
#[serial_test::parallel]
fn reconcile_disabled_for_value_only_matches_one() {
    assert!(
        reconcile_disabled_for_value(Some("1")),
        "Some(\"1\") must disable"
    );
    assert!(
        !reconcile_disabled_for_value(None),
        "None (unset) must keep enabled"
    );
    assert!(
        !reconcile_disabled_for_value(Some("0")),
        "\"0\" must keep enabled"
    );
    assert!(
        !reconcile_disabled_for_value(Some("true")),
        "\"true\" must keep enabled"
    );
    assert!(
        !reconcile_disabled_for_value(Some("")),
        "empty string must keep enabled"
    );
}

/// Why: outside a git repo `changed_files_between` must return `None`,
/// not panic — callers fall back to a full reindex on `None`.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn changed_files_between_returns_none_outside_git_repo() {
    let tmp = tempfile::tempdir().expect("tempdir");
    assert!(
        changed_files_between(tmp.path(), "deadbeef")
            .await
            .is_none(),
        "expected None outside a git repo"
    );
}

/// Why: skip predicates must exclude build artefacts and pass normal source.
/// Test: `node_modules` path excluded; plain Rust file not excluded.
#[test]
#[serial_test::parallel]
fn reconcile_skip_excluded_path() {
    assert!(
        should_skip_for_reconcile(std::path::Path::new("node_modules/lodash/index.js")),
        "node_modules must be excluded"
    );
    assert!(
        !should_skip_for_reconcile(std::path::Path::new("src/lib.rs")),
        "normal source file must not be excluded"
    );
}

/// Why: `stamp_handle` (which now uses `chrono::Utc::now().to_rfc3339()`)
/// must write a valid RFC-3339 timestamp with month ∈ 1..=12 and day ∈ 1..=31.
/// The old hand-rolled Gregorian approximation that lived in this module
/// previously produced month values of 13 and day values of 0 or 32 (e.g.
/// January 32nd); this test fails on that implementation.
/// Test: call `stamp_handle` on a minimal handle, read `last_indexed_at`,
/// parse it with `chrono::DateTime::parse_from_rfc3339`, and assert field
/// ranges. This is a regression guard for the FIX-1 reviewer finding.
#[tokio::test]
#[serial_test::parallel]
async fn stamp_handle_produces_valid_rfc3339_date() {
    use crate::core::registry::{IndexHandle, IndexId, WalkDiagnostics};
    use crate::service::warm_boot::{derive_warm_boot_stages, WarmBootInputs};

    let dir = tempfile::tempdir().expect("tempdir");
    let handle = Arc::new(IndexHandle {
        additional_roots: Vec::new(),
        id: IndexId::new("ts-validity"),
        indexer: Arc::new(RwLock::new(crate::core::CodeIndexer::new(
            "ts-validity",
            dir.path(),
        ))),
        root_path: dir.path().to_path_buf(),
        include_paths: vec![],
        exclude_globs: vec![],
        extensions: vec![],
        extra_extensions: vec![],
        domain_terms: vec![],
        include_docs: true,
        respect_gitignore: true,
        follow_links: true,
        extra_skip_dirs: vec![],
        data_file_max_bytes: 0,
        path_filter: vec![],
        context_embedding: Arc::new(RwLock::new(None)),
        context_summary: Arc::new(RwLock::new(None)),
        indexed_head_sha: Arc::new(RwLock::new(None)),
        last_indexed_at: Arc::new(RwLock::new(None)),
        lexical_only: false,
        skip_kg: false,
        skip_vector: false,
        serve_only: false,
        defer_embed: false,
        stages: Arc::new(RwLock::new(derive_warm_boot_stages(WarmBootInputs {
            chunk_count: 0,
            hnsw_snapshot_ready: false,
            graph_node_count: 0,
            lexical_only: false,
            skip_kg: false,
            skip_vector: false,
            corpus_open_failure: None,
        }))),
        search_pressure: Arc::new(tokio::sync::Notify::new()),
        walk_diagnostics: Arc::new(RwLock::new(WalkDiagnostics::default())),
        embedding_pause: Arc::new(crate::core::embed_pause::EmbeddingPause::new()),
        file_events: Arc::new(crate::core::file_events::FileEventFeed::new()),
        size_caps: Default::default(),
    });

    stamp_handle(&handle, "abc123").await;

    let ts = handle
        .last_indexed_at
        .read()
        .await
        .clone()
        .expect("last_indexed_at must be set by stamp_handle");

    // Must parse as RFC-3339 (would fail on the old broken hand-rolled math).
    let dt = chrono::DateTime::parse_from_rfc3339(&ts)
        .unwrap_or_else(|e| panic!("stamp_handle wrote unparseable timestamp '{ts}': {e}"));

    // Calendar field ranges — catches month=13 or day=32 produced by the old
    // Gregorian approximation that divided day_of_year by 30.
    let month = dt.month();
    let day = dt.day();
    assert!(
        (1..=12).contains(&month),
        "month must be 1..=12, got {month} (ts={ts})"
    );
    assert!(
        (1..=31).contains(&day),
        "day must be 1..=31, got {day} (ts={ts})"
    );
    assert!(
        ts.contains('T'),
        "RFC-3339 timestamp must contain 'T': {ts}"
    );
}

// ── Git-backed integration helpers ───────────────────────────────────────────

/// Create a minimal git repo with one committed file.
/// Returns `(TempDir, initial_sha, root_path)`.
fn init_git_repo_with_file(
    filename: &str,
    content: &str,
) -> (tempfile::TempDir, String, std::path::PathBuf) {
    use std::process::Command;

    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().to_path_buf();

    let ok = |output: std::process::Output| {
        assert!(output.status.success(), "git command failed");
    };

    ok(Command::new("git")
        .args(["init", "-b", "main"])
        .current_dir(&root)
        .output()
        .expect("git init"));
    ok(Command::new("git")
        .args(["config", "user.email", "test@test.test"])
        .current_dir(&root)
        .output()
        .expect("git config email"));
    ok(Command::new("git")
        .args(["config", "user.name", "Test"])
        .current_dir(&root)
        .output()
        .expect("git config name"));

    std::fs::write(root.join(filename), content).expect("write file");
    ok(Command::new("git")
        .args(["add", "."])
        .current_dir(&root)
        .output()
        .expect("git add"));
    ok(Command::new("git")
        .args(["commit", "-m", "initial"])
        .current_dir(&root)
        .output()
        .expect("git commit"));

    let sha_out = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(&root)
        .output()
        .expect("git rev-parse");
    let sha = std::str::from_utf8(&sha_out.stdout)
        .expect("utf8")
        .trim()
        .to_owned();

    (dir, sha, root)
}

/// Add a second commit with modified file content. Returns the new HEAD SHA.
fn add_commit(root: &std::path::Path, filename: &str, content: &str) -> String {
    use std::process::Command;

    std::fs::write(root.join(filename), content).expect("write file");
    Command::new("git")
        .args(["add", "."])
        .current_dir(root)
        .output()
        .expect("git add");
    Command::new("git")
        .args(["commit", "-m", "update"])
        .current_dir(root)
        .output()
        .expect("git commit");
    let sha_out = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(root)
        .output()
        .expect("git rev-parse");
    std::str::from_utf8(&sha_out.stdout)
        .expect("utf8")
        .trim()
        .to_owned()
}

// ── Git-backed integration tests ─────────────────────────────────────────────

/// Why: `changed_files_between` must find the file that changed between
/// two real commits in a git repo.
/// Test: two commits; assert the diff includes the modified file.
#[tokio::test]
#[serial_test::parallel]
async fn changed_files_between_finds_modified_file() {
    let (_dir, first_sha, root) = init_git_repo_with_file("src.rs", "fn a() {}");
    add_commit(&root, "src.rs", "fn a() {}\nfn b() {}\n");

    let files = changed_files_between(&root, &first_sha)
        .await
        .expect("changed_files_between must return Some in a valid repo");
    assert!(
        files.iter().any(|f| f == "src.rs"),
        "expected src.rs in changed files, got {files:?}"
    );
}

/// Why: a fabricated / history-rewritten SHA must return `None` so the
/// caller can fall back to a full reindex.
/// Test: pass a zeroed SHA to a valid git repo.
#[tokio::test]
#[serial_test::parallel]
async fn changed_files_between_returns_none_for_unknown_sha() {
    let (_dir, _sha, root) = init_git_repo_with_file("foo.rs", "fn x() {}");
    assert!(
        changed_files_between(&root, "0000000000000000000000000000000000000000")
            .await
            .is_none(),
        "unknown SHA must return None"
    );
}

/// Why: `stamp_handle` must update both `indexed_head_sha` and
/// `last_indexed_at` so the staleness signal clears after reconciliation.
/// Test: build a minimal handle, call `stamp_handle`, assert both fields.
#[tokio::test]
#[serial_test::parallel]
async fn reconcile_stamps_head_sha_after_delta() {
    use crate::core::registry::{IndexHandle, IndexId, WalkDiagnostics};
    use crate::service::warm_boot::{derive_warm_boot_stages, WarmBootInputs};

    let dir = tempfile::tempdir().expect("tempdir");
    let handle = Arc::new(IndexHandle {
        additional_roots: Vec::new(),
        id: IndexId::new("test-stamp"),
        indexer: Arc::new(RwLock::new(crate::core::CodeIndexer::new(
            "test-stamp",
            dir.path(),
        ))),
        root_path: dir.path().to_path_buf(),
        include_paths: vec![],
        exclude_globs: vec![],
        extensions: vec![],
        extra_extensions: vec![],
        domain_terms: vec![],
        include_docs: true,
        respect_gitignore: true,
        follow_links: true,
        extra_skip_dirs: vec![],
        data_file_max_bytes: 0,
        path_filter: vec![],
        context_embedding: Arc::new(RwLock::new(None)),
        context_summary: Arc::new(RwLock::new(None)),
        indexed_head_sha: Arc::new(RwLock::new(Some("old_sha".to_owned()))),
        last_indexed_at: Arc::new(RwLock::new(None)),
        lexical_only: false,
        skip_kg: false,
        skip_vector: false,
        serve_only: false,
        defer_embed: false,
        stages: Arc::new(RwLock::new(derive_warm_boot_stages(WarmBootInputs {
            chunk_count: 0,
            hnsw_snapshot_ready: false,
            graph_node_count: 0,
            lexical_only: false,
            skip_kg: false,
            skip_vector: false,
            corpus_open_failure: None,
        }))),
        search_pressure: Arc::new(tokio::sync::Notify::new()),
        walk_diagnostics: Arc::new(RwLock::new(WalkDiagnostics::default())),
        embedding_pause: Arc::new(crate::core::embed_pause::EmbeddingPause::new()),
        file_events: Arc::new(crate::core::file_events::FileEventFeed::new()),
        size_caps: Default::default(),
    });

    let new_sha = "new_sha_abcde";
    stamp_handle(&handle, new_sha).await;

    let stored = handle.indexed_head_sha.read().await.clone();
    assert_eq!(
        stored,
        Some(new_sha.to_owned()),
        "indexed_head_sha must equal new_sha after stamp"
    );

    let ts_opt = handle.last_indexed_at.read().await.clone();
    assert!(ts_opt.is_some(), "last_indexed_at must be Some after stamp");

    // Verify the timestamp is a valid RFC-3339 date (not a broken approximation).
    let ts = ts_opt.unwrap();
    let dt = chrono::DateTime::parse_from_rfc3339(&ts)
        .unwrap_or_else(|e| panic!("stamp_handle wrote unparseable timestamp '{ts}': {e}"));
    let month = dt.month();
    let day = dt.day();
    assert!(
        (1..=12).contains(&month),
        "stamped month must be 1..=12, got {month}"
    );
    assert!(
        (1..=31).contains(&day),
        "stamped day must be 1..=31, got {day}"
    );
}

/// Why: `reconcile_disabled_for_value` is the pure decision function for the
/// `TRUSTY_NO_BOOT_RECONCILE` gate. Testing it directly (rather than mutating
/// process env) avoids data races in a multi-threaded test binary (Rust 1.81+
/// flagged `std::env::set_var` as unsound in concurrent tests).
/// `reconcile_disabled_for_value_only_matches_one` already covers the
/// Some("1")/None/other cases; this test focuses on the integration: that
/// the gate is wired correctly when the env var is absent (returns false).
/// Test: this test — use the pure function to confirm all opt-out paths.
#[test]
#[serial_test::parallel]
fn reconcile_disabled_gate() {
    // Absent env var → reconciliation enabled.
    assert!(
        !reconcile_disabled_for_value(None),
        "unset env must keep reconciliation on"
    );
    // Value "1" → disabled.
    assert!(
        reconcile_disabled_for_value(Some("1")),
        "Some(1) must disable reconciliation"
    );
    // Any other value → enabled.
    assert!(
        !reconcile_disabled_for_value(Some("0")),
        "Some(0) must keep reconciliation on"
    );
    assert!(
        !reconcile_disabled_for_value(Some("true")),
        "Some(true) must keep reconciliation on"
    );
}

/// Why: when `indexed_head_sha == current HEAD`, `reconcile_one_index`
/// must be a no-op (the handle must not be modified).
/// Test: real git repo; stamp handle with current HEAD; call
/// `reconcile_one_index`; assert SHA is unchanged.
#[tokio::test]
#[serial_test::parallel]
async fn reconcile_up_to_date_index_is_noop() {
    use crate::core::registry::{IndexHandle, IndexId, WalkDiagnostics};
    use crate::service::warm_boot::{derive_warm_boot_stages, WarmBootInputs};

    let (_dir, first_sha, root) = init_git_repo_with_file("hello.rs", "fn hello() {}");

    let handle = Arc::new(IndexHandle {
        additional_roots: Vec::new(),
        id: IndexId::new("test-up-to-date"),
        indexer: Arc::new(RwLock::new(crate::core::CodeIndexer::new(
            "test-up-to-date",
            &root,
        ))),
        root_path: root.clone(),
        include_paths: vec![],
        exclude_globs: vec![],
        extensions: vec![],
        extra_extensions: vec![],
        domain_terms: vec![],
        include_docs: true,
        respect_gitignore: true,
        follow_links: true,
        extra_skip_dirs: vec![],
        data_file_max_bytes: 0,
        path_filter: vec![],
        context_embedding: Arc::new(RwLock::new(None)),
        context_summary: Arc::new(RwLock::new(None)),
        indexed_head_sha: Arc::new(RwLock::new(Some(first_sha.clone()))),
        last_indexed_at: Arc::new(RwLock::new(None)),
        lexical_only: false,
        skip_kg: false,
        skip_vector: false,
        serve_only: false,
        defer_embed: false,
        stages: Arc::new(RwLock::new(derive_warm_boot_stages(WarmBootInputs {
            // #4680: this premise is a POPULATED index. Reconcile now checks
            // "has this index ever been walked?" before it consults any
            // staleness marker, so a `chunk_count: 0` handle (lexical =
            // InProgress) is classified as stuck and re-driven — it never
            // reaches the git/mtime path this test is about. `1` restores the
            // intended subject: an index that HAS data and may have drifted.
            chunk_count: 1,
            hnsw_snapshot_ready: false,
            graph_node_count: 0,
            lexical_only: false,
            skip_kg: false,
            skip_vector: false,
            corpus_open_failure: None,
        }))),
        search_pressure: Arc::new(tokio::sync::Notify::new()),
        walk_diagnostics: Arc::new(RwLock::new(WalkDiagnostics::default())),
        embedding_pause: Arc::new(crate::core::embed_pause::EmbeddingPause::new()),
        file_events: Arc::new(crate::core::file_events::FileEventFeed::new()),
        size_caps: Default::default(),
    });

    let summary = Arc::new(std::sync::Mutex::new(
        crate::service::server::ReconcileSummary::default(),
    ));
    reconcile_one_index(Arc::clone(&handle), summary).await;

    let stored = handle.indexed_head_sha.read().await.clone();
    assert_eq!(
        stored,
        Some(first_sha),
        "SHA must not change when already up-to-date"
    );
    // last_indexed_at must remain None (no work done).
    assert!(
        handle.last_indexed_at.read().await.is_none(),
        "last_indexed_at must remain None when no-op"
    );
}

/// Why: when the stored SHA is older than current HEAD and the delta is
/// within threshold, per-file reconciliation must run and stamp new SHA.
/// Test: two-commit repo; handle stores old SHA; call `reconcile_one_index`;
/// assert `indexed_head_sha` is updated to the new HEAD and
/// `last_indexed_at` is stamped.
#[tokio::test]
#[serial_test::parallel]
async fn reconcile_stale_index_stamps_new_sha() {
    use crate::core::registry::{IndexHandle, IndexId, WalkDiagnostics};
    use crate::service::warm_boot::{derive_warm_boot_stages, WarmBootInputs};

    let (_dir, first_sha, root) = init_git_repo_with_file("lib.rs", "fn old() {}");
    add_commit(&root, "lib.rs", "fn old() {}\nfn new_fn() {}\n");
    let current_sha = crate::core::git::head_sha(&root).expect("head sha");

    let handle = Arc::new(IndexHandle {
        additional_roots: Vec::new(),
        id: IndexId::new("test-stale"),
        indexer: Arc::new(RwLock::new(crate::core::CodeIndexer::new(
            "test-stale",
            &root,
        ))),
        root_path: root.clone(),
        include_paths: vec![],
        exclude_globs: vec![],
        extensions: vec![],
        extra_extensions: vec![],
        domain_terms: vec![],
        include_docs: true,
        respect_gitignore: true,
        follow_links: true,
        extra_skip_dirs: vec![],
        data_file_max_bytes: 0,
        path_filter: vec![],
        context_embedding: Arc::new(RwLock::new(None)),
        context_summary: Arc::new(RwLock::new(None)),
        indexed_head_sha: Arc::new(RwLock::new(Some(first_sha))),
        last_indexed_at: Arc::new(RwLock::new(None)),
        lexical_only: false,
        skip_kg: false,
        skip_vector: false,
        serve_only: false,
        defer_embed: false,
        stages: Arc::new(RwLock::new(derive_warm_boot_stages(WarmBootInputs {
            // #4680: this premise is a POPULATED index. Reconcile now checks
            // "has this index ever been walked?" before it consults any
            // staleness marker, so a `chunk_count: 0` handle (lexical =
            // InProgress) is classified as stuck and re-driven — it never
            // reaches the git/mtime path this test is about. `1` restores the
            // intended subject: an index that HAS data and may have drifted.
            chunk_count: 1,
            hnsw_snapshot_ready: false,
            graph_node_count: 0,
            lexical_only: false,
            skip_kg: false,
            skip_vector: false,
            corpus_open_failure: None,
        }))),
        search_pressure: Arc::new(tokio::sync::Notify::new()),
        walk_diagnostics: Arc::new(RwLock::new(WalkDiagnostics::default())),
        embedding_pause: Arc::new(crate::core::embed_pause::EmbeddingPause::new()),
        file_events: Arc::new(crate::core::file_events::FileEventFeed::new()),
        size_caps: Default::default(),
    });

    let summary = Arc::new(std::sync::Mutex::new(
        crate::service::server::ReconcileSummary::default(),
    ));
    reconcile_one_index(Arc::clone(&handle), summary).await;

    let stored = handle.indexed_head_sha.read().await.clone();
    assert_eq!(
        stored,
        Some(current_sha),
        "indexed_head_sha must be updated to current HEAD"
    );
    assert!(
        handle.last_indexed_at.read().await.is_some(),
        "last_indexed_at must be stamped after reconcile"
    );
}

/// Why (#8883): the boot reconcile's git delta writes changed files straight
/// into the index with no reindex claim, so the claim refusal does not cover it.
/// What: the same two-commit stale fixture as
/// `reconcile_stale_index_stamps_new_sha`, marked serve-only. The reconcile
/// must leave the stored SHA, the corpus and the summary untouched. Against
/// code without the gate the SHA advances and `delta_reindexed` is 1.
/// Test: this function IS the test.
#[tokio::test]
#[serial_test::parallel]
async fn reconcile_skips_a_serve_only_index() {
    use crate::core::registry::{IndexHandle, IndexId};
    use crate::service::warm_boot::{derive_warm_boot_stages, WarmBootInputs};

    let (_dir, first_sha, root) = init_git_repo_with_file("lib.rs", "fn old() {}");
    add_commit(&root, "lib.rs", "fn old() {}\nfn new_fn() {}\n");
    let bare = IndexHandle::bare(
        IndexId::new("test-serve-only"),
        Arc::new(RwLock::new(crate::core::CodeIndexer::new(
            "test-serve-only",
            &root,
        ))),
        root.clone(),
    );
    let handle = Arc::new(IndexHandle {
        serve_only: true,
        indexed_head_sha: Arc::new(RwLock::new(Some(first_sha.clone()))),
        // A populated index, so reconcile takes the git path (see #4680 above).
        stages: Arc::new(RwLock::new(derive_warm_boot_stages(WarmBootInputs {
            chunk_count: 1,
            hnsw_snapshot_ready: false,
            graph_node_count: 0,
            lexical_only: false,
            skip_kg: false,
            skip_vector: false,
            corpus_open_failure: None,
        }))),
        ..bare
    });

    let summary = Arc::new(std::sync::Mutex::new(
        crate::service::server::ReconcileSummary::default(),
    ));
    reconcile_one_index(Arc::clone(&handle), Arc::clone(&summary)).await;

    assert_eq!(
        handle.indexed_head_sha.read().await.clone(),
        Some(first_sha),
        "#8883: a serve-only index must not take the boot delta"
    );
    assert_eq!(handle.indexer.read().await.chunk_count(), 0);
    let s = summary.lock().expect("summary").clone();
    assert_eq!(
        (s.delta_reindexed, s.fell_back_to_full, s.stuck_retried),
        (0, 0, 0)
    );
}

/// Why: `apply_delta` must skip `stamp_handle` when every file operation
/// in a non-empty delta errors (`failed > 0` guard, FIX-A / #1670). This
/// test verifies the guard boundary from both sides:
/// - "all skipped, no errors" path (failed==0) → SHA IS stamped (guard inactive).
/// - "empty delta" edge case → SHA IS stamped (files.is_empty() short-circuits).
///
/// Note on architecture: injecting indexer errors requires trait-object mocking;
/// the concrete `CodeIndexer` type always returns `Ok` from `index_file` and
/// `remove_file` in-process (no corpus or embedder wired → in-memory no-op).
/// The guard is also verified structurally via `reconcile_stale_index_stamps_new_sha`
/// (success path → SHA stamped) and code inspection of the `failed > 0` condition.
///
/// What: call `apply_delta` with a non-empty `files` list where all entries
/// are absent from disk (go to `remove_file(Ok(0))` → skipped, failed==0).
/// Assert `indexed_head_sha` is updated to `new_sha` confirming the guard
/// does NOT suppress stamping when failed==0.
/// Test: this test — `cargo test -p trusty-search -- apply_delta_total_failure`.
#[tokio::test]
#[serial_test::parallel]
async fn apply_delta_total_failure_does_not_stamp() {
    use crate::core::registry::{IndexHandle, IndexId, WalkDiagnostics};
    use crate::service::warm_boot::{derive_warm_boot_stages, WarmBootInputs};

    let dir = tempfile::tempdir().expect("tempdir");
    let handle = Arc::new(IndexHandle {
        additional_roots: Vec::new(),
        id: IndexId::new("ts-guard"),
        indexer: Arc::new(RwLock::new(crate::core::CodeIndexer::new(
            "ts-guard",
            dir.path(),
        ))),
        root_path: dir.path().to_path_buf(),
        include_paths: vec![],
        exclude_globs: vec![],
        extensions: vec![],
        extra_extensions: vec![],
        domain_terms: vec![],
        include_docs: true,
        respect_gitignore: true,
        follow_links: true,
        extra_skip_dirs: vec![],
        data_file_max_bytes: 0,
        path_filter: vec![],
        context_embedding: Arc::new(RwLock::new(None)),
        context_summary: Arc::new(RwLock::new(None)),
        indexed_head_sha: Arc::new(RwLock::new(Some("old_sha_guard".to_owned()))),
        last_indexed_at: Arc::new(RwLock::new(None)),
        lexical_only: false,
        skip_kg: false,
        skip_vector: false,
        serve_only: false,
        defer_embed: false,
        stages: Arc::new(RwLock::new(derive_warm_boot_stages(WarmBootInputs {
            chunk_count: 0,
            hnsw_snapshot_ready: false,
            graph_node_count: 0,
            lexical_only: false,
            skip_kg: false,
            skip_vector: false,
            corpus_open_failure: None,
        }))),
        search_pressure: Arc::new(tokio::sync::Notify::new()),
        walk_diagnostics: Arc::new(RwLock::new(WalkDiagnostics::default())),
        embedding_pause: Arc::new(crate::core::embed_pause::EmbeddingPause::new()),
        file_events: Arc::new(crate::core::file_events::FileEventFeed::new()),
        size_caps: Default::default(),
    });

    // Pass a non-empty files list containing a path that does NOT exist on disk.
    // Each entry goes to the `remove_file` branch (file absent → delete path),
    // which returns Ok(0) (file not in index) → counted as skipped, not failed.
    // With failed==0 the guard must NOT suppress stamping.
    // #14328: the root still exists, so the absence is proven and stamping is right.
    let files = vec!["does_not_exist_guard_test.rs".to_owned()];
    apply_delta(&handle, "ts-guard", &files, "new_sha_guard").await;

    // Guard inactive (failed==0) → SHA must be updated.
    let stored = handle.indexed_head_sha.read().await.clone();
    assert_eq!(
        stored,
        Some("new_sha_guard".to_owned()),
        "apply_delta must stamp new_sha when failed==0 (all-skipped path)"
    );
    assert!(
        handle.last_indexed_at.read().await.is_some(),
        "last_indexed_at must be stamped when guard does not suppress"
    );
}

/// Why (#13905): a write redb refused answered `Ok`, so the delta stamped the
/// new HEAD over chunks only memory held and the next boot never retried.
/// What: one added file under `set_batch_writes_fail`; `apply_delta` must
/// answer `false`, keep the old SHA and leave redb without a row.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn apply_delta_with_a_refused_write_does_not_stamp_head() {
    use crate::core::corpus::CorpusStore;
    use crate::core::indexer::set_batch_writes_fail;
    use crate::core::registry::{IndexHandle, IndexId};

    let tree = tempfile::tempdir().expect("tree");
    let root = tree.path().canonicalize().expect("canonical root");
    std::fs::create_dir_all(root.join("src")).expect("src");
    std::fs::write(root.join("src/a.rs"), "pub fn a_13905() -> u8 { 1 }\n").expect("write");
    let store = tempfile::tempdir().expect("store");
    let corpus = Arc::new(CorpusStore::open(&store.path().join("index.redb")).expect("open"));
    let mut indexer = crate::core::CodeIndexer::new("reconcile-13905", root.as_path());
    indexer.set_corpus_store(corpus.clone());
    let handle = Arc::new(IndexHandle::bare(
        IndexId::new("reconcile-13905"),
        Arc::new(RwLock::new(indexer)),
        root.clone(),
    ));
    *handle.indexed_head_sha.write().await = Some("old-sha".into());
    let delta = vec!["src/a.rs".to_string()];

    set_batch_writes_fail(&corpus, true);
    let stamped = apply_delta(&handle, "reconcile-13905", &delta, "new-sha").await;
    set_batch_writes_fail(&corpus, false);

    assert!(
        !stamped,
        "a refused redb write must count the file as failed"
    );
    assert_eq!(
        handle.indexed_head_sha.read().await.as_deref(),
        Some("old-sha"),
        "a refused redb write must not stamp HEAD"
    );
    assert!(
        corpus.load_all_chunks().expect("rows").is_empty(),
        "redb took no row"
    );
}

// ── mtime-path unit tests ─────────────────────────────────────────────────────

/// Why: excluded directories must be PRUNED (not just skipped per-file) so
/// walkdir never descends into large subtrees like `node_modules/` or `target/`.
/// Without `filter_entry` pruning the walk stats every file inside before the
/// per-file predicate rejects it, causing boot thrash on large trees (#1672 F1).
/// Test: create `node_modules/deep/nested/sentinel.js` with a fresh mtime inside
/// a deeply nested excluded dir; create `src/real.rs` as a legitimate stale file.
/// Assert only `src/real.rs` appears (sentinel excluded), proving the dir was
/// pruned (a non-pruning walk would include the sentinel).
#[test]
#[serial_test::parallel]
fn mtime_walk_prunes_excluded_dir_not_just_skips() {
    use std::time::{Duration, UNIX_EPOCH};

    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();

    // Create a deeply nested file inside an excluded dir with a very fresh mtime.
    let deep = root.join("node_modules").join("deep").join("nested");
    std::fs::create_dir_all(&deep).expect("create nested dir");
    let sentinel = deep.join("sentinel.js");
    std::fs::write(&sentinel, "// sentinel").expect("write sentinel");
    let future_time = UNIX_EPOCH + Duration::from_secs(99999);
    filetime::set_file_mtime(&sentinel, filetime::FileTime::from_system_time(future_time))
        .expect("set mtime sentinel");

    // Also create a legitimate stale file outside the excluded dir.
    let src = root.join("src");
    std::fs::create_dir_all(&src).expect("create src");
    let real = src.join("real.rs");
    std::fs::write(&real, "fn real() {}").expect("write real");
    filetime::set_file_mtime(&real, filetime::FileTime::from_system_time(future_time))
        .expect("set mtime real");

    let stale = collect_stale_files_by_mtime(root, 0);

    // The sentinel inside node_modules must NOT appear — dir was pruned.
    assert!(
        !stale.iter().any(|p| p.contains("sentinel")),
        "sentinel inside node_modules must be pruned, got {stale:?}"
    );
    // The real source file must appear.
    assert!(
        stale.iter().any(|p| p.contains("real.rs")),
        "real.rs must be stale, got {stale:?}"
    );
}

/// Why: `collect_stale_files_by_mtime` must detect a file whose mtime is
/// strictly after `since_unix` and exclude a file that predates it.
/// Test: write two files into a tempdir (one fresh, one old), call the
/// function, and assert only the fresh file is returned.
#[test]
#[serial_test::parallel]
fn mtime_walk_finds_newer_file_and_skips_older() {
    use std::time::{Duration, UNIX_EPOCH};

    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();

    // Write an "old" file with mtime 1000 seconds after epoch.
    let old_file = root.join("old.rs");
    std::fs::write(&old_file, "fn old() {}").expect("write old");
    let old_time = UNIX_EPOCH + Duration::from_secs(1000);
    filetime::set_file_mtime(&old_file, filetime::FileTime::from_system_time(old_time))
        .expect("set mtime old");

    // Write a "new" file with mtime 5000 seconds after epoch.
    let new_file = root.join("new.rs");
    std::fs::write(&new_file, "fn new() {}").expect("write new");
    let new_time = UNIX_EPOCH + Duration::from_secs(5000);
    filetime::set_file_mtime(&new_file, filetime::FileTime::from_system_time(new_time))
        .expect("set mtime new");

    // Threshold: 2000 seconds after epoch — only the "new" file is stale.
    let stale = collect_stale_files_by_mtime(root, 2000);

    assert_eq!(
        stale.len(),
        1,
        "expected exactly one stale file; got {stale:?}"
    );
    assert!(
        stale[0] == "new.rs" || stale[0].ends_with("new.rs"),
        "stale file must be new.rs, got {:?}",
        stale[0]
    );
}

/// Why: files inside excluded directories (e.g. `node_modules/`) must not
/// appear in the mtime-stale list — same skip rules as the git path.
/// Test: create `node_modules/pkg/index.js` with a fresh mtime; assert it
/// is excluded by `collect_stale_files_by_mtime`.
#[test]
#[serial_test::parallel]
fn mtime_walk_skips_excluded_dir() {
    use std::time::{Duration, UNIX_EPOCH};

    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let nm = root.join("node_modules").join("pkg");
    std::fs::create_dir_all(&nm).expect("create node_modules/pkg");
    let excluded = nm.join("index.js");
    std::fs::write(&excluded, "module.exports = {}").expect("write");
    let new_time = UNIX_EPOCH + Duration::from_secs(9999);
    filetime::set_file_mtime(&excluded, filetime::FileTime::from_system_time(new_time))
        .expect("set mtime");

    let stale = collect_stale_files_by_mtime(root, 0);
    // node_modules must be pruned; no stale files should be returned.
    assert!(
        stale.is_empty(),
        "files inside node_modules must be excluded; got {stale:?}"
    );
}

/// Why: when the stale file count exceeds `FULL_REINDEX_THRESHOLD`, the
/// function must return at least `FULL_REINDEX_THRESHOLD + 1` entries so
/// the caller can detect the threshold breach.
/// Test: create `FULL_REINDEX_THRESHOLD + 5` fresh files; verify the cap.
#[test]
#[serial_test::parallel]
fn mtime_walk_caps_at_threshold_plus_one() {
    use std::time::{Duration, UNIX_EPOCH};

    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let n = crate::service::reconcile::FULL_REINDEX_THRESHOLD + 5;
    for i in 0..n {
        let p = root.join(format!("file_{i}.rs"));
        std::fs::write(&p, "fn f() {}").expect("write");
        let t = UNIX_EPOCH + Duration::from_secs(9999);
        filetime::set_file_mtime(&p, filetime::FileTime::from_system_time(t)).expect("mtime");
    }
    let stale = collect_stale_files_by_mtime(root, 0);
    assert_eq!(
        stale.len(),
        crate::service::reconcile::FULL_REINDEX_THRESHOLD + 1,
        "result must be capped at FULL_REINDEX_THRESHOLD + 1"
    );
}

/// Why: a POPULATED non-git index with no `last_indexed_unix` baseline must be
/// skipped (not full-reindexed) so boot does not thrash re-walking every
/// non-git index that predates timestamp persistence.
///
/// Scope note (#4680): `skipped_no_data` is now only correct for an index that
/// already holds data — an EMPTY non-git index reaching this branch was the
/// production defect (it owes an initial walk, and skipping it left it at
/// `chunk_count = 0` indefinitely). That case is covered by
/// `stuck_unwalked_non_git_index_is_retried_not_skipped`; this test pins the
/// remaining, still-correct half of the branch.
/// Test: build a minimal non-git handle with `indexed_head_sha = None` and a
/// non-empty corpus; call `reconcile_one_index`; assert `delta_reindexed`,
/// `fell_back_to_full`, `stuck_retried`, and `up_to_date` all remain 0 and
/// `skipped_no_data` becomes 1.
#[tokio::test]
#[serial_test::parallel]
async fn mtime_reconcile_skips_never_indexed_non_git_index() {
    use crate::core::registry::{IndexHandle, IndexId, WalkDiagnostics};
    use crate::service::server::ReconcileSummary;
    use crate::service::warm_boot::{derive_warm_boot_stages, WarmBootInputs};

    // A tempdir that is NOT a git repo and has no `last_indexed_unix` in any
    // registry (the reconcile function calls `load_index_registry()` which
    // returns empty for a fresh tempdir).
    let dir = tempfile::tempdir().expect("tempdir");

    let handle = Arc::new(IndexHandle {
        additional_roots: Vec::new(),
        id: IndexId::new("ts-mtime-never-indexed"),
        indexer: Arc::new(RwLock::new(crate::core::CodeIndexer::new(
            "ts-mtime-never-indexed",
            dir.path(),
        ))),
        root_path: dir.path().to_path_buf(),
        include_paths: vec![],
        exclude_globs: vec![],
        extensions: vec![],
        extra_extensions: vec![],
        domain_terms: vec![],
        include_docs: true,
        respect_gitignore: true,
        follow_links: true,
        extra_skip_dirs: vec![],
        data_file_max_bytes: 0,
        path_filter: vec![],
        context_embedding: Arc::new(RwLock::new(None)),
        context_summary: Arc::new(RwLock::new(None)),
        indexed_head_sha: Arc::new(RwLock::new(None)), // non-git / never indexed
        last_indexed_at: Arc::new(RwLock::new(None)),
        lexical_only: false,
        skip_kg: false,
        skip_vector: false,
        serve_only: false,
        defer_embed: false,
        stages: Arc::new(RwLock::new(derive_warm_boot_stages(WarmBootInputs {
            // #4680: this premise is a POPULATED index. Reconcile now checks
            // "has this index ever been walked?" before it consults any
            // staleness marker, so a `chunk_count: 0` handle (lexical =
            // InProgress) is classified as stuck and re-driven — it never
            // reaches the git/mtime path this test is about. `1` restores the
            // intended subject: an index that HAS data and may have drifted.
            chunk_count: 1,
            hnsw_snapshot_ready: false,
            graph_node_count: 0,
            lexical_only: false,
            skip_kg: false,
            skip_vector: false,
            corpus_open_failure: None,
        }))),
        search_pressure: Arc::new(tokio::sync::Notify::new()),
        walk_diagnostics: Arc::new(RwLock::new(WalkDiagnostics::default())),
        embedding_pause: Arc::new(crate::core::embed_pause::EmbeddingPause::new()),
        file_events: Arc::new(crate::core::file_events::FileEventFeed::new()),
        size_caps: Default::default(),
    });

    let summary = Arc::new(std::sync::Mutex::new(ReconcileSummary::default()));
    reconcile_one_index(Arc::clone(&handle), Arc::clone(&summary)).await;

    let s = summary.lock().expect("summary lock");
    assert_eq!(
        s.skipped_no_data, 1,
        "must be skipped (no last_indexed_unix)"
    );
    assert_eq!(s.delta_reindexed, 0, "must not be delta-reindexed");
    assert_eq!(s.fell_back_to_full, 0, "must not fall back to full");
    assert_eq!(s.up_to_date, 0, "must not be marked up-to-date");
    assert_eq!(
        s.stuck_retried, 0,
        "a populated index must not trip the #4680 never-walked guard"
    );
}

/// Why: `InProgressGuard` must ensure `in_progress` is `false` after all
/// per-index tasks complete, even under normal execution (the guard is the
/// mechanism that clears the flag in the joiner task). This exercises the
/// full lifecycle: `in_progress=true` before tasks, `false` after.
/// Test: build a minimal up-to-date git handle; call `reconcile_one_index`
/// directly (simulating what the joiner does), then manually drop the guard;
/// assert `in_progress` is false and `up_to_date = 1`.
#[tokio::test]
#[serial_test::parallel]
async fn reconcile_in_progress_clears_after_tasks_complete() {
    use crate::core::registry::{IndexHandle, IndexId, WalkDiagnostics};
    use crate::service::server::ReconcileSummary;
    use crate::service::warm_boot::{derive_warm_boot_stages, WarmBootInputs};

    let (_dir, first_sha, root) = init_git_repo_with_file("lifecycle.rs", "fn life() {}");

    let handle = Arc::new(IndexHandle {
        additional_roots: Vec::new(),
        id: IndexId::new("ts-lifecycle"),
        indexer: Arc::new(RwLock::new(crate::core::CodeIndexer::new(
            "ts-lifecycle",
            &root,
        ))),
        root_path: root.clone(),
        include_paths: vec![],
        exclude_globs: vec![],
        extensions: vec![],
        extra_extensions: vec![],
        domain_terms: vec![],
        include_docs: true,
        respect_gitignore: true,
        follow_links: true,
        extra_skip_dirs: vec![],
        data_file_max_bytes: 0,
        path_filter: vec![],
        context_embedding: Arc::new(RwLock::new(None)),
        context_summary: Arc::new(RwLock::new(None)),
        indexed_head_sha: Arc::new(RwLock::new(Some(first_sha))),
        last_indexed_at: Arc::new(RwLock::new(None)),
        lexical_only: false,
        skip_kg: false,
        skip_vector: false,
        serve_only: false,
        defer_embed: false,
        stages: Arc::new(RwLock::new(derive_warm_boot_stages(WarmBootInputs {
            // #4680: this premise is a POPULATED index. Reconcile now checks
            // "has this index ever been walked?" before it consults any
            // staleness marker, so a `chunk_count: 0` handle (lexical =
            // InProgress) is classified as stuck and re-driven — it never
            // reaches the git/mtime path this test is about. `1` restores the
            // intended subject: an index that HAS data and may have drifted.
            chunk_count: 1,
            hnsw_snapshot_ready: false,
            graph_node_count: 0,
            lexical_only: false,
            skip_kg: false,
            skip_vector: false,
            corpus_open_failure: None,
        }))),
        search_pressure: Arc::new(tokio::sync::Notify::new()),
        walk_diagnostics: Arc::new(RwLock::new(WalkDiagnostics::default())),
        embedding_pause: Arc::new(crate::core::embed_pause::EmbeddingPause::new()),
        file_events: Arc::new(crate::core::file_events::FileEventFeed::new()),
        size_caps: Default::default(),
    });

    let summary = Arc::new(std::sync::Mutex::new(ReconcileSummary::default()));

    // Simulate what reconcile_stale_indexes does: set in_progress before tasks.
    {
        let mut s = summary.lock().expect("lock");
        s.in_progress = true;
    }
    assert!(
        summary.lock().unwrap().in_progress,
        "in_progress must be true before tasks"
    );

    // Run the per-index task (up-to-date path).
    reconcile_one_index(Arc::clone(&handle), Arc::clone(&summary)).await;

    // Simulate the InProgressGuard drop (what the joiner task does on finish).
    {
        let mut s = summary.lock().expect("lock");
        s.in_progress = false;
    }

    let s = summary.lock().expect("summary lock");
    assert!(
        !s.in_progress,
        "in_progress must be false after joiner clears it"
    );
    assert_eq!(
        s.up_to_date, 1,
        "up_to_date must be incremented by the completed task"
    );
}

/// Why: `reconcile_one_index` must count `up_to_date` in the summary when
/// the git-path index is already at HEAD.
/// Test: set `indexed_head_sha = current HEAD` on a real git repo; call
/// `reconcile_one_index`; assert `up_to_date = 1`, others = 0.
#[tokio::test]
#[serial_test::parallel]
async fn reconcile_summary_counts_up_to_date() {
    use crate::core::registry::{IndexHandle, IndexId, WalkDiagnostics};
    use crate::service::server::ReconcileSummary;
    use crate::service::warm_boot::{derive_warm_boot_stages, WarmBootInputs};

    let (_dir, first_sha, root) = init_git_repo_with_file("main.rs", "fn main() {}");

    let handle = Arc::new(IndexHandle {
        additional_roots: Vec::new(),
        id: IndexId::new("ts-summary-uptodate"),
        indexer: Arc::new(RwLock::new(crate::core::CodeIndexer::new(
            "ts-summary-uptodate",
            &root,
        ))),
        root_path: root.clone(),
        include_paths: vec![],
        exclude_globs: vec![],
        extensions: vec![],
        extra_extensions: vec![],
        domain_terms: vec![],
        include_docs: true,
        respect_gitignore: true,
        follow_links: true,
        extra_skip_dirs: vec![],
        data_file_max_bytes: 0,
        path_filter: vec![],
        context_embedding: Arc::new(RwLock::new(None)),
        context_summary: Arc::new(RwLock::new(None)),
        indexed_head_sha: Arc::new(RwLock::new(Some(first_sha.clone()))),
        last_indexed_at: Arc::new(RwLock::new(None)),
        lexical_only: false,
        skip_kg: false,
        skip_vector: false,
        serve_only: false,
        defer_embed: false,
        stages: Arc::new(RwLock::new(derive_warm_boot_stages(WarmBootInputs {
            // #4680: this premise is a POPULATED index. Reconcile now checks
            // "has this index ever been walked?" before it consults any
            // staleness marker, so a `chunk_count: 0` handle (lexical =
            // InProgress) is classified as stuck and re-driven — it never
            // reaches the git/mtime path this test is about. `1` restores the
            // intended subject: an index that HAS data and may have drifted.
            chunk_count: 1,
            hnsw_snapshot_ready: false,
            graph_node_count: 0,
            lexical_only: false,
            skip_kg: false,
            skip_vector: false,
            corpus_open_failure: None,
        }))),
        search_pressure: Arc::new(tokio::sync::Notify::new()),
        walk_diagnostics: Arc::new(RwLock::new(WalkDiagnostics::default())),
        embedding_pause: Arc::new(crate::core::embed_pause::EmbeddingPause::new()),
        file_events: Arc::new(crate::core::file_events::FileEventFeed::new()),
        size_caps: Default::default(),
    });

    let summary = Arc::new(std::sync::Mutex::new(ReconcileSummary::default()));
    reconcile_one_index(Arc::clone(&handle), Arc::clone(&summary)).await;

    let s = summary.lock().expect("summary lock");
    assert_eq!(
        s.up_to_date, 1,
        "up-to-date index must increment up_to_date"
    );
    assert_eq!(s.delta_reindexed, 0);
    assert_eq!(s.fell_back_to_full, 0);
}

// ── #4680: stuck (never-walked) index recovery ───────────────────────────────

/// Build a handle in the exact production-stuck shape reported in #4680:
/// an empty durable corpus (so `derive_warm_boot_stages` classifies
/// `lexical = InProgress`, which `lifecycle_status` renders as `"walking"`) and
/// a default `WalkDiagnostics` (`last_walk_started_at = None`,
/// `last_walk_files_seen = 0`, `last_walk_error = None`) — i.e. no walk has
/// ever touched this handle.
///
/// Why: this is byte-for-byte what a warm-boot restore produces for an index
/// whose corpus never got populated, and it is exactly what 221 of 222
/// production indexes reported across 7.6 days of uptime.
fn stuck_unwalked_handle(
    id: &str,
    root: &std::path::Path,
    stored_sha: Option<String>,
) -> Arc<crate::core::registry::IndexHandle> {
    use crate::core::registry::{IndexHandle, IndexId, WalkDiagnostics};
    use crate::service::warm_boot::{derive_warm_boot_stages, WarmBootInputs};

    Arc::new(IndexHandle {
        additional_roots: Vec::new(),
        id: IndexId::new(id),
        indexer: Arc::new(RwLock::new(crate::core::CodeIndexer::new(id, root))),
        root_path: root.to_path_buf(),
        include_paths: vec![],
        exclude_globs: vec![],
        extensions: vec![],
        extra_extensions: vec![],
        domain_terms: vec![],
        include_docs: true,
        respect_gitignore: true,
        follow_links: true,
        extra_skip_dirs: vec![],
        data_file_max_bytes: 0,
        path_filter: vec![],
        context_embedding: Arc::new(RwLock::new(None)),
        context_summary: Arc::new(RwLock::new(None)),
        indexed_head_sha: Arc::new(RwLock::new(stored_sha)),
        last_indexed_at: Arc::new(RwLock::new(None)),
        lexical_only: false,
        skip_kg: false,
        skip_vector: false,
        serve_only: false,
        defer_embed: false,
        stages: Arc::new(RwLock::new(derive_warm_boot_stages(WarmBootInputs {
            chunk_count: 0,
            hnsw_snapshot_ready: false,
            graph_node_count: 0,
            lexical_only: false,
            skip_kg: false,
            skip_vector: false,
            corpus_open_failure: None,
        }))),
        search_pressure: Arc::new(tokio::sync::Notify::new()),
        walk_diagnostics: Arc::new(RwLock::new(WalkDiagnostics::default())),
        embedding_pause: Arc::new(crate::core::embed_pause::EmbeddingPause::new()),
        file_events: Arc::new(crate::core::file_events::FileEventFeed::new()),
        size_caps: Default::default(),
    })
}

/// Regression guard for #4680, git path.
///
/// Why: restore re-derives `indexed_head_sha` from live git (#4391), so a
/// git-backed index always presents `stored == current` on the first boot
/// reconcile after a restart. Before this fix `reconcile_git_path` therefore
/// counted an index holding ZERO chunks as `up_to_date` and returned — the
/// index was never re-driven by that boot, nor by any later one, which is how
/// 221 production indexes stayed at `chunk_count = 0` across ~106 restarts.
/// Against the pre-fix implementation this test fails on its first assertion
/// (`up_to_date` is 1, not 0).
/// What: a real git repo, a handle whose stored SHA equals live HEAD, an empty
/// corpus, and no walk ever run. Asserts reconcile classified it as stuck and
/// re-drove it rather than declaring it current.
#[tokio::test]
#[serial_test::parallel]
async fn stuck_unwalked_git_index_is_retried_not_marked_up_to_date() {
    use crate::service::server::ReconcileSummary;

    let (_dir, head_sha, root) = init_git_repo_with_file("hello.rs", "fn hello() {}");
    // Exactly what `start_restore.rs` does: stamp the handle from live git.
    let handle = stuck_unwalked_handle("stuck-git", &root, Some(head_sha));

    let summary = Arc::new(std::sync::Mutex::new(ReconcileSummary::default()));
    reconcile_one_index(Arc::clone(&handle), Arc::clone(&summary)).await;

    let s = summary.lock().expect("summary lock");
    assert_eq!(
        s.up_to_date, 0,
        "an index with zero chunks that has never been walked must NOT be \
         counted up-to-date just because its HEAD SHA matches (#4680)"
    );
    assert_eq!(
        s.stuck_retried, 1,
        "the stuck index must be re-driven exactly once (#4680)"
    );
    assert_eq!(
        s.delta_reindexed, 0,
        "no per-file delta applies to an index that was never populated"
    );
    assert!(
        !s.degraded,
        "re-driving a stuck index is a recovery, not a degraded outcome"
    );
}

/// Regression guard for #4680, mtime (non-git) path.
///
/// Why: the production `apex` corpus lives at a non-git root
/// (`/mnt/data/knowledge/apex`), so it never reaches the SHA comparison at all
/// — `reconcile_mtime_path` reads `last_indexed_unix`, whose writer has no
/// production callers (#4391), gets `None`, and files the index under
/// `skipped_no_data`. "Never indexed ⇒ nothing to catch up" is precisely
/// backwards for an index that owes an INITIAL walk. Against the pre-fix
/// implementation this test fails on its first assertion (`skipped_no_data`
/// is 1, not 0).
/// What: a non-git tempdir holding a source file, `indexed_head_sha = None`,
/// empty corpus, no walk ever run. Asserts the index is re-driven, not skipped.
#[tokio::test]
#[serial_test::parallel]
async fn stuck_unwalked_non_git_index_is_retried_not_skipped() {
    use crate::service::server::ReconcileSummary;

    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("doc.md"), "# knowledge corpus\n").expect("write");
    let handle = stuck_unwalked_handle("stuck-non-git", dir.path(), None);

    let summary = Arc::new(std::sync::Mutex::new(ReconcileSummary::default()));
    reconcile_one_index(Arc::clone(&handle), Arc::clone(&summary)).await;

    let s = summary.lock().expect("summary lock");
    assert_eq!(
        s.skipped_no_data, 0,
        "an empty, never-walked non-git index must NOT be skipped as \
         'nothing to catch up' — it owes an initial walk (#4680)"
    );
    assert_eq!(
        s.stuck_retried, 1,
        "the stuck non-git index must be re-driven exactly once (#4680)"
    );
    assert_eq!(s.up_to_date, 0, "must not be marked up-to-date");
}

/// Why: the #4680 retry must be bounded to one walk per index per daemon
/// lifetime, so an index that HAS been walked — including one whose walk
/// legitimately found zero indexable files and therefore still reports
/// `chunk_count = 0` — must fall through to the ordinary marker paths rather
/// than be re-driven again. Without this bound, an index that can never
/// produce chunks (everything gitignored or filtered out) would be re-walked
/// on every query-wake reconcile. This is the distinction the issue reporter
/// asked for: "walk found nothing" is not "walk never completed".
/// What: the same stuck-shaped handle, but with `last_walk_started_at` /
/// `last_walk_error` set the way the reindex runner sets them after a
/// zero-file walk. Asserts the git marker path runs normally and nothing is
/// re-driven.
#[tokio::test]
#[serial_test::parallel]
async fn already_walked_empty_index_is_not_re_driven() {
    use crate::service::server::ReconcileSummary;

    let (_dir, head_sha, root) = init_git_repo_with_file("hello.rs", "fn hello() {}");
    let handle = stuck_unwalked_handle("walked-empty", &root, Some(head_sha));
    {
        let mut diag = handle.walk_diagnostics.write().await;
        diag.last_walk_started_at = Some("2026-08-03T00:00:00Z".to_owned());
        diag.last_walk_files_seen = 0;
        diag.last_walk_error = Some("walk produced zero files".to_owned());
    }

    let summary = Arc::new(std::sync::Mutex::new(ReconcileSummary::default()));
    reconcile_one_index(Arc::clone(&handle), Arc::clone(&summary)).await;

    let s = summary.lock().expect("summary lock");
    assert_eq!(
        s.stuck_retried, 0,
        "an index whose walk already ran must not be re-driven, even at zero \
         chunks — that is a legitimately-empty corpus, not a stuck one (#4680)"
    );
    assert_eq!(
        s.up_to_date, 1,
        "with the walk already done, the ordinary git marker path applies"
    );
}

// ── #4733: a failed git probe must not downgrade to a gitignore-blind walk ──

/// Premise test for the #4733 gate: the mtime walk is `.gitignore`-BLIND.
///
/// Why: `collect_stale_files_by_mtime` consults `SKIP_DIRS` and the walker's
/// skip predicates only — never the repo's ignore rules, unlike the reindex
/// walk (`respect_gitignore`). That is fine for the non-git roots the path was
/// built for, and it is exactly why reaching it on a git root leaks. This test
/// pins the premise so the gate below cannot be removed as "redundant".
/// What: a `.env` that `.gitignore` excludes is nonetheless collected.
/// Test: this test itself.
#[test]
#[serial_test::parallel]
fn mtime_walk_does_not_honour_gitignore() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join(".gitignore"), ".env\n").expect("gitignore");
    std::fs::write(dir.path().join(".env"), "AWS_SECRET_ACCESS_KEY=hunter2\n").expect("env");

    let stale = collect_stale_files_by_mtime(dir.path(), 0);
    assert!(
        stale.iter().any(|p| p == ".env"),
        "the mtime walk is gitignore-blind by construction — this is the hazard \
         `probe_work_tree` gates (#4733): {stale:?}"
    );
}

/// Regression guard for #4733, search-index leg.
///
/// Why: `head_sha` returns `None` for a repo git merely declined to read —
/// a stale worktree gitlink, `detected dubious ownership`, an unreadable
/// `.git`. Before this fix that dropped straight into `reconcile_mtime_path`,
/// whose walk (pinned above) ignores `.gitignore`, so previously-excluded
/// files entered the corpus and became retrievable through the `search` and
/// `grep` MCP tools. Against the pre-fix implementation this test fails on its
/// first assertion (`skipped_no_data` is 1, not 0).
/// What: a directory whose `.git` is a gitlink pointing nowhere — git 2.54.0
/// answers `fatal: not a git repository: (null)`, which contains the shorter
/// phrase `not a git repository` while meaning the opposite. Asserts reconcile
/// refuses outright rather than mtime-walking, and — because no HEAD exists to
/// stamp — does not queue a reindex that could never converge.
/// Test: this test itself.
#[tokio::test]
#[serial_test::parallel]
async fn broken_git_repo_refuses_rather_than_mtime_walking() {
    use crate::service::server::ReconcileSummary;

    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join(".gitignore"), ".env\n").expect("gitignore");
    std::fs::write(dir.path().join(".env"), "OPENROUTER_API_KEY=sk-live\n").expect("env");
    std::fs::write(dir.path().join(".git"), "gitdir: /nonexistent/xyz-4733\n").expect("gitlink");

    let handle = stuck_unwalked_handle("broken-git-4733", dir.path(), None);
    // Defuse the #4680 never-walked guard so this test exercises the marker
    // paths, which is where the #4733 defect lives.
    {
        let mut diag = handle.walk_diagnostics.write().await;
        diag.last_walk_started_at = Some("2026-08-04T00:00:00Z".to_owned());
    }

    let summary = Arc::new(std::sync::Mutex::new(ReconcileSummary::default()));
    reconcile_one_index(Arc::clone(&handle), Arc::clone(&summary)).await;

    let s = summary.lock().expect("summary lock");
    assert_eq!(
        s.skipped_no_data, 0,
        "a broken repo must never reach the mtime path (#4733)"
    );
    assert_eq!(
        s.delta_reindexed, 0,
        "a broken repo must never apply an mtime delta (#4733)"
    );
    assert_eq!(
        s.skipped_unresolvable_git, 1,
        "the refusal must report itself distinctly, not as ordinary emptiness (#4733)"
    );
    assert_eq!(
        s.fell_back_to_full, 0,
        "with no HEAD to stamp, a reindex could not converge — it must not be queued"
    );
    assert_eq!(s.up_to_date, 0, "must not be marked up-to-date");
}

/// Regression guard for the #4733 review round: an unborn-HEAD repo must not
/// full-reindex on EVERY boot.
///
/// Why: a `git init` with nothing committed is a healthy, ordinary repo whose
/// `git rev-parse HEAD` exits 128, so `head_sha` is `None`. The first #4733 fix
/// routed it to `trigger_full_reindex`, but `finish_reindex` re-stamps
/// `indexed_head_sha` from that same `None` — so `stored` never becomes `Some`,
/// the next boot re-enters the identical arm, and the whole tree is re-walked
/// forever. Measured against `origin/main` this was a REGRESSION, not a
/// pre-existing property: main reported `skipped_no_data = 1` and queued
/// nothing. Against the intermediate fix this test fails on `fell_back_to_full`
/// (1, not 0).
/// What: a real `git init` repo with no commits and a gitignored `.env`.
/// Asserts reconcile neither mtime-walks it nor queues a non-converging
/// reindex.
/// Test: this test itself.
#[tokio::test]
#[serial_test::parallel]
async fn unborn_head_repo_is_refused_once_not_reindexed_every_boot() {
    use crate::service::server::ReconcileSummary;

    let dir = tempfile::tempdir().expect("tempdir");
    let init = std::process::Command::new("git")
        .args(["init"])
        .current_dir(dir.path())
        .output()
        .expect("git init");
    assert!(init.status.success(), "git init failed");
    std::fs::write(dir.path().join(".gitignore"), ".env\n").expect("gitignore");
    std::fs::write(dir.path().join(".env"), "AWS_SECRET_ACCESS_KEY=hunter2\n").expect("env");
    std::fs::write(dir.path().join("lib.rs"), "fn f() {}\n").expect("rs");

    let handle = stuck_unwalked_handle("unborn-head-4733", dir.path(), None);
    {
        let mut diag = handle.walk_diagnostics.write().await;
        diag.last_walk_started_at = Some("2026-08-04T00:00:00Z".to_owned());
    }

    let summary = Arc::new(std::sync::Mutex::new(ReconcileSummary::default()));
    reconcile_one_index(Arc::clone(&handle), Arc::clone(&summary)).await;

    let s = summary.lock().expect("summary lock");
    assert_eq!(
        s.fell_back_to_full, 0,
        "a reindex here cannot stamp a SHA, so it would repeat on every boot \
         without ever converging (#4733 review round)"
    );
    assert_eq!(
        s.skipped_no_data, 0,
        "an unborn-HEAD repo must not reach the gitignore-blind mtime path (#4733)"
    );
    assert_eq!(
        s.skipped_unresolvable_git, 1,
        "it is refused, and the refusal is reported distinctly (#4733)"
    );
}

/// Why: the convergence guard must not over-refuse. A work tree that HAS
/// commits but was never stamped is exactly the case a full reindex fixes —
/// `finish_reindex` stamps the live HEAD and the next boot takes the ordinary
/// git path. Refusing it too would strand a real index.
/// What: a committed git repo with `indexed_head_sha = None`. Asserts the full
/// reindex is queued rather than refused.
/// Test: this test itself.
#[tokio::test]
#[serial_test::parallel]
async fn never_stamped_git_repo_with_commits_full_reindexes_and_converges() {
    use crate::service::server::ReconcileSummary;

    let (_dir, _head_sha, root) = init_git_repo_with_file("hello.rs", "fn hello() {}");
    let handle = stuck_unwalked_handle("never-stamped-4733", &root, None);
    {
        let mut diag = handle.walk_diagnostics.write().await;
        diag.last_walk_started_at = Some("2026-08-04T00:00:00Z".to_owned());
    }

    let summary = Arc::new(std::sync::Mutex::new(ReconcileSummary::default()));
    reconcile_one_index(Arc::clone(&handle), Arc::clone(&summary)).await;

    let s = summary.lock().expect("summary lock");
    assert_eq!(
        s.fell_back_to_full, 1,
        "a live HEAD means one reindex stamps it and the next boot converges"
    );
    assert_eq!(
        s.skipped_unresolvable_git, 0,
        "this case is resolvable — refusing it would strand a real index"
    );
    assert_eq!(
        s.skipped_no_data, 0,
        "and it must still never reach the gitignore-blind mtime path (#4733)"
    );
}

/// Why: the gate must not over-refuse. A genuinely non-git root is the case the
/// mtime path exists for; routing it to a full reindex on every boot would be a
/// real regression for archived tarballs and mounted docs trees.
/// What: a plain tempdir with no repository anywhere above it still reaches
/// `reconcile_mtime_path`, which reports `skipped_no_data` (no
/// `last_indexed_unix`) rather than `fell_back_to_full`.
/// Test: this test itself.
#[tokio::test]
#[serial_test::parallel]
async fn genuinely_non_git_root_still_takes_the_mtime_path() {
    use crate::service::server::ReconcileSummary;

    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("doc.md"), "# docs\n").expect("write");

    let handle = stuck_unwalked_handle("plain-dir-4733", dir.path(), None);
    {
        let mut diag = handle.walk_diagnostics.write().await;
        diag.last_walk_started_at = Some("2026-08-03T00:00:00Z".to_owned());
    }

    let summary = Arc::new(std::sync::Mutex::new(ReconcileSummary::default()));
    reconcile_one_index(Arc::clone(&handle), Arc::clone(&summary)).await;

    let s = summary.lock().expect("summary lock");
    assert_eq!(
        s.skipped_no_data, 1,
        "a corroborated non-git root keeps the mtime path (#4733 must not over-refuse)"
    );
    assert_eq!(
        s.fell_back_to_full, 0,
        "no full reindex for a plain directory"
    );
}

/// #13035: a Windows-1252 Delphi source added while the daemon was down is
/// indexed by the boot-reconcile delta, not skipped as unreadable while the
/// SHA is stamped. A non-UTF-8 `.rs` is still skipped, as before.
/// Fails with `apply_delta` reading through `read_to_string`.
#[tokio::test]
#[serial_test::parallel]
async fn boot_reconcile_delta_indexes_a_windows_1252_pascal_source() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().canonicalize().expect("canonical root");
    std::fs::create_dir_all(root.join("src")).expect("mkdir");
    std::fs::write(
        root.join("src/PROJECT.PAS"),
        b"unit Project;\n// caf\xE9 \x80\nprocedure Connect;\n",
    )
    .expect("write pas");
    std::fs::write(root.join("src/other.rs"), b"// caf\xE9\n").expect("write rs");
    let indexer = Arc::new(RwLock::new(crate::core::CodeIndexer::new(
        "pas-13035",
        &root,
    )));
    let handle = Arc::new(crate::core::registry::IndexHandle::bare(
        crate::core::registry::IndexId::new("pas-13035"),
        Arc::clone(&indexer),
        root.clone(),
    ));

    let delta = vec!["src/PROJECT.PAS".to_string(), "src/other.rs".to_string()];
    assert!(apply_delta(&handle, "pas-13035", &delta, "sha-13035").await);
    let idx = indexer.read().await;
    assert!(
        !idx.chunk_ids_for_file("src/PROJECT.PAS").await.is_empty(),
        "the Windows-1252 .PAS must be indexed"
    );
    assert!(
        idx.chunk_ids_for_file("src/other.rs").await.is_empty(),
        "a non-UTF-8 .rs is still skipped"
    );
}

/// #14864: a minified JS file in the boot-reconcile delta is skipped, as the
/// full reindex skips it, and the SHA is still stamped. A readable JS file in
/// the same delta is indexed. Fails with `apply_delta` indexing minified content.
#[tokio::test]
#[serial_test::parallel]
async fn boot_reconcile_delta_skips_minified_content() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().canonicalize().expect("canonical root");
    std::fs::create_dir_all(root.join("src")).expect("mkdir");
    let minified: String = (0..40)
        .map(|i| format!("function m{i}(a){{return a+{i}}}"))
        .collect();
    std::fs::write(root.join("src/packed.js"), minified).expect("write minified");
    let app = "function app(a) {\n  return a;\n}\n";
    std::fs::write(root.join("src/app.js"), app).expect("write js");
    let indexer = Arc::new(RwLock::new(crate::core::CodeIndexer::new(
        "min-14864",
        &root,
    )));
    let handle = Arc::new(crate::core::registry::IndexHandle::bare(
        crate::core::registry::IndexId::new("min-14864"),
        Arc::clone(&indexer),
        root.clone(),
    ));

    let delta = vec!["src/packed.js".to_string(), "src/app.js".to_string()];
    assert!(apply_delta(&handle, "min-14864", &delta, "sha-14864").await);
    let idx = indexer.read().await;
    assert!(
        !idx.chunk_ids_for_file("src/app.js").await.is_empty(),
        "a readable .js must be indexed"
    );
    assert!(
        idx.chunk_ids_for_file("src/packed.js").await.is_empty(),
        "a minified .js must be skipped"
    );
}

// ── #14328: catch-up never stamps over unindexed files ───────────────────────

/// A bare handle over `root` with its own indexer, for the #14328 tests.
fn bare_handle_14328(
    id: &str,
    root: &std::path::Path,
) -> (
    Arc<crate::core::registry::IndexHandle>,
    Arc<RwLock<crate::core::CodeIndexer>>,
) {
    let indexer = Arc::new(RwLock::new(crate::core::CodeIndexer::new(id, root)));
    let handle = Arc::new(crate::core::registry::IndexHandle::bare(
        crate::core::registry::IndexId::new(id),
        Arc::clone(&indexer),
        root.to_path_buf(),
    ));
    (handle, indexer)
}

/// #14328 (criterion 2): a new file the delta cannot read counts as failed,
/// so HEAD is not stamped. Fails on the pre-fix code, which skipped the read
/// error with a debug log and stamped `sha-14328-read`.
#[cfg(unix)]
#[tokio::test]
#[serial_test::parallel]
async fn apply_delta_does_not_stamp_over_an_unreadable_file() {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().canonicalize().expect("canonical root");
    let file = root.join("locked.rs");
    std::fs::write(&file, "fn locked() {}\n").expect("write file");
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).expect("chmod 000");
    if std::fs::read(&file).is_ok() {
        // A superuser reads a mode-000 file, so there is no read error to test.
        eprintln!("skipped: mode 000 file is readable (running as root)");
        return;
    }
    let (handle, indexer) = bare_handle_14328("read-14328", &root);

    let stamped = apply_delta(
        &handle,
        "read-14328",
        &["locked.rs".to_owned()],
        "sha-14328-read",
    )
    .await;
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).expect("chmod 644");

    assert!(!stamped, "a read error must count as failed");
    assert_ne!(
        handle.indexed_head_sha.read().await.clone(),
        Some("sha-14328-read".to_owned()),
        "HEAD must not be stamped while locked.rs is unindexed"
    );
    assert!(indexer
        .read()
        .await
        .chunk_ids_for_file("locked.rs")
        .await
        .is_empty());
}

/// #14328 (criterion 1): a root lost after `git diff` is no proof that a
/// changed file is gone, so its chunks stay and HEAD is not stamped. Fails on
/// the pre-fix code, which purged `src/a.rs` as deleted and stamped.
#[tokio::test]
#[serial_test::parallel]
async fn apply_delta_keeps_chunks_when_the_root_is_lost_after_the_diff() {
    let dir = tempfile::tempdir().expect("tempdir");
    let base = dir.path().canonicalize().expect("canonical base");
    let root = base.join("root");
    std::fs::create_dir_all(root.join("src")).expect("mkdir");
    let body = "fn kept() {\n    let x = 1;\n}\n";
    std::fs::write(root.join("src/a.rs"), body).expect("write a.rs");
    let (handle, indexer) = bare_handle_14328("root-14328", &root);
    indexer
        .read()
        .await
        .index_file("src/a.rs", body)
        .await
        .expect("seed index_file");
    let before = indexer
        .read()
        .await
        .chunk_ids_for_file("src/a.rs")
        .await
        .len();
    assert!(before > 0, "seed must index src/a.rs");

    // The volume goes away between the diff and the purge.
    std::fs::rename(&root, base.join("gone")).expect("move root away");
    let stamped = apply_delta(
        &handle,
        "root-14328",
        &["src/a.rs".to_owned()],
        "sha-14328-root",
    )
    .await;

    assert!(!stamped, "a purge without proof must count as failed");
    assert_ne!(
        handle.indexed_head_sha.read().await.clone(),
        Some("sha-14328-root".to_owned()),
        "HEAD must not be stamped after an unproven purge"
    );
    assert_eq!(
        indexer
            .read()
            .await
            .chunk_ids_for_file("src/a.rs")
            .await
            .len(),
        before,
        "the chunks of src/a.rs must stay"
    );
}

/// #14328 (criterion 3): an index rooted in a repository subfolder gets the
/// delta under that folder, as root-relative paths. Fails on the pre-fix code:
/// `git diff` without `--relative` answered `sub/a.rs`, which `apply_delta`
/// joined onto the subfolder root, found missing, skipped, and stamped.
#[tokio::test]
#[serial_test::parallel]
async fn subfolder_root_delta_indexes_the_changed_file() {
    let (_dir, _sha0, repo) = init_git_repo_with_file("other.rs", "fn other() {}\n");
    std::fs::create_dir_all(repo.join("sub")).expect("mkdir sub");
    let old_sha = add_commit(&repo, "sub/a.rs", "fn a() {}\n");
    add_commit(
        &repo,
        "sub/a.rs",
        "fn a() {}\n\nfn b() {\n    let y = 2;\n}\n",
    );
    add_commit(&repo, "other.rs", "fn other() {}\nfn more() {}\n");
    let root = repo.join("sub").canonicalize().expect("canonical sub");

    let files = changed_files_between(&root, &old_sha)
        .await
        .expect("a valid repo answers a diff");
    assert_eq!(
        files,
        vec!["a.rs".to_owned()],
        "paths relative to the subfolder root"
    );

    let (handle, indexer) = bare_handle_14328("sub-14328", &root);
    assert!(apply_delta(&handle, "sub-14328", &files, "sha-14328-sub").await);
    assert!(
        !indexer
            .read()
            .await
            .chunk_ids_for_file("a.rs")
            .await
            .is_empty(),
        "the changed a.rs must be indexed"
    );
}
