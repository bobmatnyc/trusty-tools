//! `validate_root_path` and the per-root sensitive-path opt-in (#13137).
//!
//! Why: the daemon route is the authoritative gate; it must admit a folder
//! under `~/Library` only when the user's own flagged `Explicit` entry names
//! it exactly, and its refusal must name `--allow-sensitive-path`.
//! What: drives `helpers::validate_root_path` with a fake HOME (thread-local)
//! and an allowlist under a tempdir.
//! Test: this file.

use axum::http::StatusCode;

use crate::allowlist::test_fixtures::{single_entry_paths, FakeHome};
use crate::allowlist::AllowlistPaths;

fn empty_paths(dir: &std::path::Path) -> AllowlistPaths {
    AllowlistPaths::default()
        .with_allowlist(dir.join("allowlist-empty.toml"))
        .with_project_paths(dir.join("no-projects.json"))
}

#[tokio::test]
#[serial_test::parallel]
async fn validate_root_path_refuses_library_and_names_flag() {
    let home = FakeHome::new();
    let lib = home.library_folder("Drive");
    let cfg = tempfile::tempdir().expect("tempdir");
    for body_flag in [false, true] {
        let (status, body) =
            super::helpers::validate_root_path(&lib, body_flag, &empty_paths(cfg.path()))
                .await
                .expect_err("a Library folder without an approval is refused");
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        let error = body["error"].as_str().unwrap_or_default();
        assert!(error.contains("--allow-sensitive-path"), "{error}");
        // The body flag skips the prefix class only; the home class still refuses.
        if body_flag {
            assert!(error.contains("sensitive home directory"), "{error}");
        }
    }
}

/// The daemon refusal of a credential-named root gives no command (#13137).
#[tokio::test]
#[serial_test::parallel]
async fn validate_root_path_refuses_credential_root_without_the_command() {
    let cfg = tempfile::tempdir().expect("tempdir");
    let root = cfg
        .path()
        .canonicalize()
        .expect("canonical")
        .join("secrets");
    std::fs::create_dir_all(&root).expect("root");
    // The body flag skips the prefix class, so the credential class reports.
    let (status, body) = super::helpers::validate_root_path(&root, true, &empty_paths(cfg.path()))
        .await
        .expect_err("a credential-named root is refused");
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let error = body["error"].as_str().unwrap_or_default();
    assert!(error.contains("sensitive component"), "{error}");
    assert!(!error.contains("--allow-sensitive-path"), "{error}");
    assert!(error.contains("own terminal"), "{error}");
}

#[tokio::test]
#[serial_test::parallel]
async fn validate_root_path_admits_flagged_library_entry_only() {
    let home = FakeHome::new();
    let lib = home.library_folder("Drive");
    let cfg = tempfile::tempdir().expect("tempdir");

    let unflagged = single_entry_paths(cfg.path(), &lib, false);
    assert!(super::helpers::validate_root_path(&lib, false, &unflagged)
        .await
        .is_err());

    let flagged = single_entry_paths(cfg.path(), &lib, true);
    let admitted = super::helpers::validate_root_path(&lib, false, &flagged)
        .await
        .expect("the flagged exact root is admitted");
    assert_eq!(admitted, lib);

    let child = lib.join("sub");
    std::fs::create_dir_all(&child).expect("child");
    assert!(
        super::helpers::validate_root_path(&child, true, &flagged)
            .await
            .is_err(),
        "a descendant never inherits the opt-in"
    );
}
