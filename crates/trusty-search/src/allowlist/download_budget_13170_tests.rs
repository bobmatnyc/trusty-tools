//! Tests for the `download_cloud_docs` allowlist field (#13170).
//!
//! Why: the budget turns on network downloads and raises an index's byte
//! budget, so it must persist exactly, parse as off from an older file, and
//! reach only the folder the user named.
//! What: round-trips the TOML and checks [`explicit_download_budget`] against
//! an exact entry, its descendant, a worktree under it and a project root.
//! Test: this file.

use std::path::Path;

use super::sources::{explicit_download_budget, AllowlistPaths};
use super::{AllowlistConfig, AllowlistEntry};

fn paths_with(dir: &Path, entries: Vec<AllowlistEntry>, projects: &[&Path]) -> AllowlistPaths {
    let paths = AllowlistPaths::default()
        .with_allowlist(dir.join("allowlist.toml"))
        .with_project_paths(dir.join("projects.json"));
    AllowlistConfig { entries }
        .save_to(&paths.allowlist_file())
        .expect("write allowlist");
    let rows: Vec<serde_json::Value> = projects
        .iter()
        .map(|p| serde_json::json!({ "alias": "x", "path": p }))
        .collect();
    std::fs::write(
        paths.project_paths_file(),
        serde_json::to_string(&rows).expect("json"),
    )
    .expect("write projects");
    paths
}

/// The field round-trips, is omitted when off, and an older entry parses as off.
#[test]
fn download_budget_roundtrips_and_old_entry_is_off() {
    let entry = AllowlistEntry {
        path: "/srv/cloud".into(),
        download_cloud_docs: Some(4 << 30),
        ..AllowlistEntry::default()
    };
    let cfg = AllowlistConfig {
        entries: vec![entry.clone()],
    };
    let text = toml::to_string(&cfg).expect("serialize");
    assert!(text.contains("download_cloud_docs = 4294967296"), "{text}");
    let back: AllowlistConfig = toml::from_str(&text).expect("parse");
    assert_eq!(back.entries, vec![entry]);

    let off = toml::to_string(&AllowlistConfig {
        entries: vec![AllowlistEntry {
            path: "/srv/plain".into(),
            ..AllowlistEntry::default()
        }],
    })
    .expect("serialize");
    assert!(!off.contains("download_cloud_docs"), "{off}");

    let old: AllowlistConfig =
        toml::from_str("[[index]]\npath = \"/srv/old\"\nskip_kg = true\n").expect("old entry");
    assert_eq!(old.entries[0].download_cloud_docs, None);
}

/// Only the exact entry carries the budget: a descendant, a provisioned
/// worktree under it and a project-registry root (the union's other members,
/// which is how HTTP/MCP registrations are admitted) never do.
#[test]
fn download_budget_honours_only_the_exact_entry() {
    let cfg_dir = tempfile::tempdir().expect("tempdir");
    let tree = tempfile::tempdir().expect("tree");
    let root = std::fs::canonicalize(tree.path()).expect("canon");
    let child = root.join("sub");
    let worktree = root.join(".worktrees").join("wt");
    let project = root.join("project");
    for dir in [&child, &worktree, &project] {
        std::fs::create_dir_all(dir).expect("mkdir");
    }
    let paths = paths_with(
        cfg_dir.path(),
        vec![
            AllowlistEntry {
                path: root.clone(),
                download_cloud_docs: Some(1234),
                ..AllowlistEntry::default()
            },
            AllowlistEntry {
                path: project.clone(),
                ..AllowlistEntry::default()
            },
        ],
        &[&project],
    );

    assert_eq!(explicit_download_budget(&root, &paths), Some(1234));
    for other in [&child, &worktree, &project] {
        assert_eq!(
            explicit_download_budget(other, &paths),
            None,
            "{other:?} must not inherit the download budget"
        );
    }
}

/// An unreadable allowlist fails closed: no budget.
#[test]
fn unreadable_allowlist_grants_no_download_budget() {
    let dir = tempfile::tempdir().expect("tempdir");
    let file = dir.path().join("allowlist.toml");
    std::fs::write(&file, "[[index]\nnot toml").expect("write");
    let paths = AllowlistPaths::default().with_allowlist(&file);
    assert_eq!(explicit_download_budget(dir.path(), &paths), None);
}
