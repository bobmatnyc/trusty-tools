//! Tests for `index add --allow-sensitive-path` (#13137).
//!
//! Why: the opt-in must be recorded on the entry with the classes it
//! overrode, and the credential class must print a warning.
//! What: drives `add_to_allowlist_checked` against an allowlist in a tempdir.
//! Test: this file.

use super::{add_to_allowlist_checked, credential_warning, AllowlistAddError};
use crate::allowlist::{AllowlistConfig, AllowlistEntry, SensitiveClass};

fn entry(path: &std::path::Path) -> AllowlistEntry {
    AllowlistEntry {
        path: path.to_path_buf(),
        ..AllowlistEntry::default()
    }
}

#[test]
fn add_with_opt_in_records_credential_class() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = std::fs::canonicalize(dir.path())
        .expect("canon")
        .join("secrets");
    std::fs::create_dir_all(&root).expect("root");
    let file = dir.path().join("allowlist.toml");

    let classes = add_to_allowlist_checked(entry(&root), true, Some(&file)).expect("added");
    assert!(
        classes.contains(&SensitiveClass::CredentialName),
        "{classes:?}"
    );

    let warning = credential_warning(&classes).expect("credential warning");
    assert!(
        warning.contains("credential-style folder name"),
        "{warning}"
    );
    assert!(warning.contains("model provider"), "{warning}");

    let cfg = AllowlistConfig::load_from(&file).expect("load");
    let stored = cfg.get(&root).expect("entry written");
    assert!(stored.allow_sensitive_path);
    assert_eq!(stored.sensitive_classes, classes);
}

#[test]
fn add_without_opt_in_refuses_credential_root_and_names_flag() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = std::fs::canonicalize(dir.path())
        .expect("canon")
        .join("secrets");
    std::fs::create_dir_all(&root).expect("root");
    let file = dir.path().join("allowlist.toml");

    match add_to_allowlist_checked(entry(&root), false, Some(&file)) {
        Err(AllowlistAddError::Denied(reason)) => {
            assert!(reason.contains("--allow-sensitive-path"), "{reason}")
        }
        other => panic!("expected a denial, got {other:?}"),
    }
    assert!(!file.exists(), "a refused add writes nothing");
}

#[test]
fn no_warning_without_credential_class() {
    assert!(credential_warning(&[SensitiveClass::HomeTopDir]).is_none());
}

/// #13170: the `--download-cloud-docs` budget is stored on the exact entry,
/// independent of the sensitive-path classes.
#[test]
fn add_stores_the_download_budget_on_the_exact_entry() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = std::fs::canonicalize(dir.path())
        .expect("canon")
        .join("docs");
    std::fs::create_dir_all(&root).expect("root");
    let file = dir.path().join("allowlist.toml");
    let with_budget = AllowlistEntry {
        download_cloud_docs: Some(4 << 30),
        ..entry(&root)
    };
    add_to_allowlist_checked(with_budget, true, Some(&file)).expect("added");
    let cfg = AllowlistConfig::load_from(&file).expect("load");
    assert_eq!(
        cfg.get(&root).expect("entry").download_cloud_docs,
        Some(4 << 30)
    );
}

#[test]
fn download_note_names_the_budget() {
    let line = super::download_note(Some(4 << 30)).expect("a note");
    assert!(line.contains("4.0 GiB"), "{line}");
    assert!(super::download_note(None).is_none());
}
