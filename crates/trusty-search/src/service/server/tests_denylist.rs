//! Unit and integration tests for the sensitive-root denylist enforced by
//! `validate_root_path` (issue: index-denylist).
//!
//! Why: keeping these tests in a sibling file prevents `tests_index.rs`
//! from exceeding the 500-line cap while keeping every assertion co-located
//! with the server module they validate.
//! What: covers daemon-side denylist rejection via `create_index_report`
//! and directly via `super::helpers::validate_root_path`; also covers the
//! symlink-bypass prevention and safe-path acceptance.
//! Test: all tests in this file are collected by `cargo test -p trusty-search`.
use super::test_support::create_answer;
use super::*;
use crate::core::embed::Embedder;
use axum::http::StatusCode;
use std::sync::Arc;

/// The denylist must block ~/.ssh even when called directly through the
/// create_index HTTP handler (daemon-side guard, not just CLI).
///
/// Why: defense-in-depth — a direct `POST /indexes` call (bypassing the CLI)
/// must also be refused. This test pins the server-side behavior so a refactor
/// of `validate_root_path` can never silently remove the guard.
/// What: calls `create_index_report` with root_path = ~/.ssh; asserts 400 and
/// an error body containing "indexing refused".
/// Test: this test.
// #5937: builds paths from HOME, which data_dir.rs tests set under #[serial].
#[serial_test::serial]
#[tokio::test]
async fn validate_root_path_denylist_rejects_ssh() {
    let home = dirs::home_dir().expect("home dir required for this test");
    let ssh_path = home.join(".ssh");
    // Only run this test when ~/.ssh actually exists (common on developer
    // machines); skip on environments without it to avoid a 400 for a
    // different reason ("does not exist").
    if !ssh_path.is_dir() {
        return;
    }

    use crate::core::registry::IndexRegistry;
    let state = SearchAppState::new(IndexRegistry::new());
    let embedder: Arc<dyn Embedder> = Arc::new(crate::core::embed::MockEmbedder::new(8));
    state.install_embedder(embedder).await;
    let state_arc = Arc::new(state);

    let resp = create_answer(
        &state_arc,
        CreateIndexRequest {
            roots: None,
            id: "sensitive-ssh".into(),
            root_path: ssh_path,
            include_paths: None,
            exclude_globs: None,
            profile: None,
            extensions: None,
            extra_extensions: None,
            domain_terms: None,
            path_filter: None,
            include_docs: None,
            respect_gitignore: None,
            follow_links: None,
            lexical_only: None,
            skip_kg: None,
            skip_vector: None,
            defer_embed: None,
            colocated: None,
            extra_skip_dirs: None,
            data_file_max_bytes: None,
            allow_sensitive_path: false,
            source_file_max_bytes: None,
            office_file_max_bytes: None,
        },
    )
    .await;
    assert_eq!(
        resp.0,
        StatusCode::BAD_REQUEST,
        "~/.ssh must be refused with 400"
    );
    let json = resp.1;
    let err = json.get("error").and_then(|v| v.as_str()).unwrap_or("");
    assert!(
        err.contains("indexing refused"),
        "error must mention 'indexing refused', got: {err:?}"
    );
}

/// The denylist must block $HOME itself at the daemon layer.
///
/// Why: indexing $HOME would capture an enormous amount of private data.
/// This test verifies the daemon-side guard rejects it regardless of the
/// caller (CLI bypass, direct HTTP, MCP tool).
/// What: calls `validate_root_path` directly with the home directory and
/// asserts an `Err` response.
/// Test: this test.
// #5937: builds paths from HOME, which data_dir.rs tests set under #[serial].
#[serial_test::serial]
#[tokio::test]
async fn validate_root_path_denylist_rejects_home() {
    let home = dirs::home_dir().expect("home dir required");
    // Home must exist as a directory on all CI machines.
    if !home.is_dir() {
        return;
    }
    let result =
        super::helpers::validate_root_path(&home, false, &crate::allowlist::test_fixtures::paths())
            .await;
    assert!(
        result.is_err(),
        "$HOME itself must be rejected by validate_root_path"
    );
}

/// The denylist must block /tmp, /private/tmp, and /var/folders at the daemon
/// layer via `validate_root_path` — tested using LITERAL path values.
///
/// Why: the previous test used `std::env::temp_dir()` which on macOS returns
/// `/var/folders/…` (not `/tmp`). That meant the assertion "a /tmp subdir is
/// denied" was actually testing a completely different prefix, making the test
/// pass for the wrong reason. By constructing each path prefix that
/// `SENSITIVE_PATH_PREFIXES` covers and asserting each one, we verify exactly
/// the rules stated in the denylist — not the ambient OS temp directory.
/// What: calls `validate_root_path` (which calls `is_denied` on the canonical
/// path) with paths rooted at every prefix in `SENSITIVE_PATH_PREFIXES` that
/// covers ephemeral OS directories. Because these directories don't exist on
/// disk, `validate_root_path` will return `Err` at the "does not exist" check
/// rather than the denylist check; so we test `is_denied` directly (the public
/// function that the daemon's validate path calls after canonicalization). This
/// validates the denylist logic in isolation — the daemon's canonical guard
/// would apply the same check after the path is resolved.
/// Test: this test; see also `allowlist::tests::denylist_blocks_tmp` which
/// tests `is_denied` directly for `/tmp/my-project`.
#[test]
#[serial_test::parallel]
fn validate_root_path_denylist_rejects_tmp_literal_paths() {
    use crate::allowlist::{is_denied, SENSITIVE_PATH_PREFIXES};

    // Build one representative sub-path for each OS-temp prefix in the denylist.
    // These are the LITERAL prefix values from SENSITIVE_PATH_PREFIXES — not
    // whatever std::env::temp_dir() happens to return on the current host.
    let tmp_subpaths: &[&str] = &[
        "/tmp/ts-denylist-probe",         // SENSITIVE_PATH_PREFIXES[0]: "/tmp/"
        "/private/tmp/ts-denylist-probe", // SENSITIVE_PATH_PREFIXES[1]: "/private/tmp"
        "/var/folders/ts-denylist-probe", // SENSITIVE_PATH_PREFIXES[2]: "/var/folders"
        "/private/var/folders/ts-denylist-probe", // SENSITIVE_PATH_PREFIXES[3]: "/private/var/folders"
    ];

    // Cross-check: every path we're testing is actually covered by a prefix in
    // the static table — this assertion documents the coupling and catches
    // future renames of the prefix strings.
    for subpath in tmp_subpaths {
        let covered = SENSITIVE_PATH_PREFIXES
            .iter()
            .any(|prefix| subpath.starts_with(prefix));
        assert!(
            covered,
            "test path {subpath:?} is not covered by any SENSITIVE_PATH_PREFIXES entry — \
             update the test or the denylist"
        );
    }

    // Now verify is_denied rejects every literal path.
    for subpath in tmp_subpaths {
        let path = std::path::Path::new(subpath);
        assert!(
            is_denied(path).is_some(),
            "expected is_denied to block {subpath:?} (covers SENSITIVE_PATH_PREFIXES rule)"
        );
    }
}

/// A normal project directory must NOT be denied by `validate_root_path`.
///
/// Why: the denylist must not block legitimate developer project dirs.
/// What: finds a well-known non-sensitive directory that exists on this
/// machine and asserts `validate_root_path` returns `Ok`.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn validate_root_path_accepts_safe_project_dir() {
    // Strategy: find a directory that (a) exists, (b) is not sensitive.
    // On both macOS and Linux, /usr or /opt tend to be present and non-sensitive.
    // We skip on systems where neither exists.
    let candidate = [
        std::path::Path::new("/usr/local/share"),
        std::path::Path::new("/usr/share"),
        std::path::Path::new("/opt"),
        std::path::Path::new("/srv"),
    ]
    .iter()
    .find(|p| p.is_dir())
    .copied();

    if let Some(path) = candidate {
        // #767: the gate is now default-deny, so a safe directory is only
        // accepted once approved. Approve it in a throwaway allowlist so this
        // test keeps asserting exactly what it always did — that the DENYLIST
        // does not block a legitimate project dir.
        let fixture = tempfile::tempdir().expect("tempdir");
        let allowlist = fixture.path().join("allowlist.toml");
        crate::allowlist::add_to_allowlist(
            crate::allowlist::AllowlistEntry {
                path: path.to_path_buf(),
                name: None,
                exclude: Vec::new(),
                extensions: Vec::new(),
                skip_kg: false,
                allow_sensitive_path: false,
                sensitive_classes: Vec::new(),
                download_cloud_docs: None,
            },
            Some(&allowlist),
        )
        .expect("seed allowlist");
        let paths = crate::allowlist::AllowlistPaths::default()
            .with_allowlist(allowlist)
            .with_project_paths(fixture.path().join("no-projects.json"));
        let result = super::helpers::validate_root_path(path, false, &paths).await;
        assert!(
            result.is_ok(),
            "expected Ok for safe, approved directory {:?}, got Err",
            path
        );
    }
    // If none of the well-known paths exist (unusual CI environment), skip gracefully.
}

/// By default, `create_index_report` still refuses a real directory living
/// under an OS-temp prefix (`allow_sensitive_path` omitted / `false`) —
/// unchanged behaviour (owner directive: auto/broad indexing keeps the
/// denylist).
///
/// Why: regression guard that the new opt-in flag does not accidentally
/// relax the default path — every pre-existing caller (auto-discovery, the
/// CLI, MCP) must still be refused for a scratch directory unless it
/// explicitly opts in.
/// What: creates a REAL directory under `/tmp` (a `SENSITIVE_PATH_PREFIXES`
/// entry, independent of `$TMPDIR`, #9527), calls `create_index_report` with `allow_sensitive_path: false`,
/// and asserts 400 with "indexing refused".
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn create_index_still_rejects_sensitive_path_by_default() {
    use crate::core::registry::IndexRegistry;

    // #9527: an explicit /tmp fixture, not `tempdir()`, which follows $TMPDIR.
    let (_tmp, tmp_root) = crate::allowlist::test_fixtures::denylisted_root("ts-9527-default-");
    let state = SearchAppState::new(IndexRegistry::new());
    let embedder: Arc<dyn Embedder> = Arc::new(crate::core::embed::MockEmbedder::new(8));
    state.install_embedder(embedder).await;
    let state_arc = Arc::new(state);

    let resp = create_answer(
        &state_arc,
        CreateIndexRequest {
            roots: None,
            id: "scratch-default-denied".into(),
            root_path: tmp_root,
            include_paths: None,
            exclude_globs: None,
            profile: None,
            extensions: None,
            extra_extensions: None,
            domain_terms: None,
            path_filter: None,
            include_docs: None,
            respect_gitignore: None,
            follow_links: None,
            lexical_only: None,
            skip_kg: None,
            skip_vector: None,
            defer_embed: None,
            colocated: None,
            extra_skip_dirs: None,
            data_file_max_bytes: None,
            allow_sensitive_path: false,
            source_file_max_bytes: None,
            office_file_max_bytes: None,
        },
    )
    .await;
    assert_eq!(
        resp.0,
        StatusCode::BAD_REQUEST,
        "a temp-dir root must still be refused by default"
    );
    let json = resp.1;
    let err = json.get("error").and_then(|v| v.as_str()).unwrap_or("");
    assert!(
        err.contains("indexing refused"),
        "error must mention 'indexing refused', got: {err:?}"
    );
}

/// `create_index_report` ACCEPTS a real directory under an OS-temp prefix
/// when the request opts in via `allow_sensitive_path: true` (owner
/// directive: an explicit index request may name a scratch working
/// directory — e.g. tcode's bake-off project root).
///
/// Why: this is the core acceptance criterion for the bypass — without it,
/// `ensure_project_indexed` could never register a tempdir-backed project,
/// even though the caller named that exact root on purpose.
/// What: creates a REAL directory via `tempfile::tempdir()`, calls
/// `create_index_report` with `allow_sensitive_path: true`, and asserts
/// `200 {"created": true}` plus that the registry stores the canonicalized
/// temp-dir root.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn create_index_allows_sensitive_path_when_opted_in() {
    use crate::core::registry::{IndexId, IndexRegistry};

    let tmp = tempfile::tempdir().expect("tempdir");
    let canonical_root = std::fs::canonicalize(tmp.path()).expect("canonicalize tempdir");
    // #767: `allow_sensitive_path` relaxes the temp-dir PREFIX check, never the
    // opt-in gate — so this test must approve the root to keep asserting what
    // it always did. That the flag alone is NOT enough is asserted by
    // `allow_sensitive_path_does_not_bypass_the_allowlist`.
    crate::allowlist::test_fixtures::approve(&canonical_root);
    let state = SearchAppState::new(IndexRegistry::new());
    let embedder: Arc<dyn Embedder> = Arc::new(crate::core::embed::MockEmbedder::new(8));
    state.install_embedder(embedder).await;
    let state_arc = Arc::new(state);

    let resp = create_answer(
        &state_arc,
        CreateIndexRequest {
            roots: None,
            id: "scratch-explicitly-allowed".into(),
            root_path: tmp.path().to_path_buf(),
            include_paths: None,
            exclude_globs: None,
            profile: None,
            extensions: None,
            extra_extensions: None,
            domain_terms: None,
            path_filter: None,
            include_docs: None,
            respect_gitignore: None,
            follow_links: None,
            lexical_only: None,
            skip_kg: None,
            skip_vector: None,
            defer_embed: None,
            colocated: None,
            extra_skip_dirs: None,
            data_file_max_bytes: None,
            allow_sensitive_path: true,
            source_file_max_bytes: None,
            office_file_max_bytes: None,
        },
    )
    .await;
    assert_eq!(
        resp.0,
        StatusCode::OK,
        "a temp-dir root must be accepted when allow_sensitive_path is true"
    );

    let handle = state_arc
        .registry
        .get(&IndexId::new("scratch-explicitly-allowed"))
        .expect("registered handle");
    assert_eq!(
        handle.root_path, canonical_root,
        "registry must store the canonicalized temp-dir root"
    );
}

/// Symlink-bypass test: a symlink pointing at ~/.ssh must still be refused.
///
/// Why: canonicalization in `validate_root_path` resolves symlinks before
/// the denylist check, so `ln -s ~/.ssh /tmp/safe-looking` cannot bypass it.
/// What: creates a symlink at a temp path pointing at ~/.ssh; calls
/// `validate_root_path` with the symlink path; asserts `Err`.
/// Test: this test (Unix-only).
// #5937: builds paths from HOME, which data_dir.rs tests set under #[serial].
#[serial_test::serial]
#[cfg(unix)]
#[tokio::test]
async fn validate_root_path_denylist_blocks_symlink_to_ssh() {
    let home = dirs::home_dir().expect("home dir");
    let ssh = home.join(".ssh");
    if !ssh.is_dir() {
        return; // No ~/.ssh on this machine — skip.
    }
    // Create a symlink under target/ so both the symlink location and resolved
    // target are unambiguous: the link itself lives in a non-denied path, but
    // its resolved target (~/.ssh) is in SENSITIVE_PATH_PREFIXES.  Using
    // std::env::temp_dir() is unreliable here because on macOS it returns
    // /private/var/folders/… which is itself in the denylist, causing the
    // rejection to fire at the wrong check.
    let base = std::env::current_dir().expect("cwd").join("target");
    std::fs::create_dir_all(&base).ok();
    let link = base.join(format!("ts-denylist-ssh-link-{}", std::process::id()));
    let _ = std::fs::remove_file(&link);
    if std::os::unix::fs::symlink(&ssh, &link).is_err() {
        return; // Cannot create symlink — skip.
    }
    let result =
        super::helpers::validate_root_path(&link, false, &crate::allowlist::test_fixtures::paths())
            .await;
    let _ = std::fs::remove_file(&link);
    assert!(
        result.is_err(),
        "symlink to ~/.ssh must be refused (canonicalization must resolve the symlink)"
    );
}
