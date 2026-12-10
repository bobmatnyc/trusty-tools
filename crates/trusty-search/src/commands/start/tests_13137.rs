//! Warm-boot restore and the per-root sensitive-path opt-in (#13137).
//!
//! Why: the approval must survive a daemon restart, and restore must never
//! grant it on its own.
//! What: `retain_approved_entries` over a credential-named root, once with a
//! flagged `Explicit` entry and once without the flag.
//! Test: `flagged_entry_survives_restore_and_unflagged_is_dropped`.

use crate::service::persistence::PersistedIndex;

fn paths_with(
    dir: &std::path::Path,
    root: &std::path::Path,
    flagged: bool,
) -> crate::allowlist::AllowlistPaths {
    let paths = crate::allowlist::AllowlistPaths::default()
        .with_allowlist(dir.join("allowlist.toml"))
        .with_project_paths(dir.join("no-projects.json"));
    let cfg = crate::allowlist::AllowlistConfig {
        entries: vec![crate::allowlist::AllowlistEntry {
            path: root.to_path_buf(),
            allow_sensitive_path: flagged,
            sensitive_classes: crate::allowlist::sensitive_classes(root),
            ..crate::allowlist::AllowlistEntry::default()
        }],
    };
    cfg.save_to(&paths.allowlist_file())
        .expect("write allowlist");
    paths
}

#[test]
fn flagged_entry_survives_restore_and_unflagged_is_dropped() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = std::fs::canonicalize(dir.path())
        .expect("canon")
        .join("credentials");
    std::fs::create_dir_all(&root).expect("root");
    let entry = || PersistedIndex::new("creds".to_string(), root.clone());

    let flagged = paths_with(dir.path(), &root, true);
    let out = super::restore::retain_approved_entries(vec![entry()], &flagged);
    assert_eq!(
        (out.kept.len(), out.excluded),
        (1, 0),
        "flagged entry survives"
    );

    let unflagged = paths_with(dir.path(), &root, false);
    let out = super::restore::retain_approved_entries(vec![entry()], &unflagged);
    assert_eq!(
        (out.kept.len(), out.excluded),
        (0, 1),
        "unflagged entry is dropped"
    );

    // A descendant of the flagged root never inherits the opt-in.
    let child = root.join("sub");
    std::fs::create_dir_all(&child).expect("child");
    let out = super::restore::retain_approved_entries(
        vec![PersistedIndex::new("child".to_string(), child)],
        &flagged,
    );
    assert_eq!(out.excluded, 1, "descendant is dropped");
}
