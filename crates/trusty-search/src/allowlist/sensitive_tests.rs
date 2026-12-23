//! Tests for the per-root sensitive-path opt-in (#13137).
//!
//! Why: the opt-in overrides every denylist class, so these tests pin that it
//! applies to the exact flagged root and to nothing else.
//! What: class reporting, the gate check with and without a flagged entry,
//! descendants and worktrees, the request-body flag, and the TOML shape.
//! Test: this file.

use std::path::PathBuf;

use super::test_fixtures::{single_entry_paths, FakeHome};
use super::{
    check_path_with, denial_for_root, sensitive_classes, AllowlistConfig, AllowlistPaths,
    AllowlistVerdict, SensitiveClass,
};

fn empty_paths(dir: &std::path::Path) -> AllowlistPaths {
    AllowlistPaths::default()
        .with_allowlist(dir.join("allowlist-empty.toml"))
        .with_project_paths(dir.join("no-projects.json"))
}

#[test]
fn sensitive_classes_reports_every_matching_class() {
    let home = FakeHome::new();
    let lib = home.library_folder("Notes");
    assert!(
        sensitive_classes(&lib).contains(&SensitiveClass::HomeTopDir),
        "{lib:?}"
    );
    let env = PathBuf::from("/srv/app/.env");
    assert_eq!(
        sensitive_classes(&env),
        vec![
            SensitiveClass::CredentialName,
            SensitiveClass::SensitiveFileName
        ]
    );
    assert!(sensitive_classes(&PathBuf::from("/srv/app")).is_empty());
}

/// The CLI `index <path>` check and the daemon both call `denial_for_root`.
#[test]
fn cli_gate_refuses_library_and_names_the_flag() {
    let home = FakeHome::new();
    let lib = home.library_folder("Drive");
    let cfg = tempfile::tempdir().expect("tempdir");
    let reason = denial_for_root(&lib, &empty_paths(cfg.path()), false).expect("refused");
    assert!(reason.contains("--allow-sensitive-path"), "got: {reason}");
}

#[test]
fn denial_for_root_honours_only_a_flagged_exact_entry() {
    let home = FakeHome::new();
    let lib = home.library_folder("Drive");
    let cfg = tempfile::tempdir().expect("tempdir");

    let unflagged = single_entry_paths(cfg.path(), &lib, false);
    assert!(denial_for_root(&lib, &unflagged, false).is_some());

    let flagged = single_entry_paths(cfg.path(), &lib, true);
    assert_eq!(denial_for_root(&lib, &flagged, false), None);
    assert_eq!(
        check_path_with(&lib, &flagged).expect("check"),
        AllowlistVerdict::Allowed(super::AllowSource::Explicit)
    );
}

#[test]
fn descendant_and_worktree_of_flagged_root_are_refused() {
    let home = FakeHome::new();
    let lib = home.library_folder("Drive");
    let child = lib.join("sub");
    let worktree = lib.join(".worktrees").join("wt");
    std::fs::create_dir_all(&child).expect("child");
    std::fs::create_dir_all(&worktree).expect("worktree");
    let cfg = tempfile::tempdir().expect("tempdir");
    let paths = single_entry_paths(cfg.path(), &lib, true);

    for path in [&child, &worktree] {
        assert!(
            denial_for_root(path, &paths, true).is_some(),
            "{path:?} must not inherit the opt-in"
        );
        assert!(matches!(
            check_path_with(path, &paths).expect("check"),
            AllowlistVerdict::Denied { .. }
        ));
    }
}

/// The request-body flag keeps its prefix-only meaning.
#[test]
fn request_body_flag_does_not_admit_library() {
    let home = FakeHome::new();
    let lib = home.library_folder("Drive");
    let cfg = tempfile::tempdir().expect("tempdir");
    let reason = denial_for_root(&lib, &empty_paths(cfg.path()), true).expect("refused");
    assert!(reason.contains("sensitive home directory"), "got: {reason}");
}

#[test]
fn entry_toml_roundtrip_includes_sensitive_fields() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = PathBuf::from("/srv/vault");
    let paths = single_entry_paths(dir.path(), &root, true);
    let raw = std::fs::read_to_string(paths.allowlist_file()).expect("read");
    assert!(raw.contains("allow_sensitive_path = true"), "{raw}");
    assert!(raw.contains("credential_name"), "{raw}");
    let loaded = AllowlistConfig::load_from(&paths.allowlist_file()).expect("load");
    assert!(loaded.entries[0].allow_sensitive_path);
    assert_eq!(
        loaded.entries[0].sensitive_classes,
        vec![SensitiveClass::CredentialName]
    );
}

#[test]
fn old_entry_parses_without_sensitive_fields() {
    let dir = tempfile::tempdir().expect("tempdir");
    let file = dir.path().join("allowlist.toml");
    std::fs::write(&file, "[[index]]\npath = \"/srv/old\"\nskip_kg = true\n").expect("write");
    let cfg = AllowlistConfig::load_from(&file).expect("load");
    assert!(!cfg.entries[0].allow_sensitive_path);
    assert!(cfg.entries[0].sensitive_classes.is_empty());
    let unflagged = toml::to_string(&cfg).expect("serialise");
    assert!(!unflagged.contains("allow_sensitive_path"), "{unflagged}");
}
