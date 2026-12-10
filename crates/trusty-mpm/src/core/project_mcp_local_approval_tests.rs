//! Unit tests for the project-local `enabledMcpjsonServers` writer (#11795).
//!
//! Why: the settings file is the user's own, so each test checks that the
//! write merges and never replaces, and that a bad file is left untouched.
//! What: tempdir-rooted; never touches the real HOME.
//! Test: this file.

use std::path::Path;

use serde_json::{Value, json};
use tempfile::TempDir;

use super::*;

fn settings_path(dir: &Path) -> std::path::PathBuf {
    dir.join(SETTINGS_LOCAL_JSON)
}

fn read(dir: &Path) -> Value {
    let raw = std::fs::read_to_string(settings_path(dir)).unwrap();
    serde_json::from_str(&raw).unwrap()
}

fn write_raw(dir: &Path, text: &str) {
    let path = settings_path(dir);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn stdio(command: &str) -> Value {
    json!({"type": "stdio", "command": command, "args": []})
}

/// No `.claude/` dir and no file: both are created with the one name.
#[test]
fn approve_creates_the_settings_file_and_dir() {
    let tmp = TempDir::new().unwrap();

    let got = approve_project_server(tmp.path(), "trusty-review").unwrap();

    assert!(got.added);
    assert!(!got.also_disabled);
    assert_eq!(
        read(tmp.path()),
        json!({"enabledMcpjsonServers": ["trusty-review"]})
    );
}

/// Other keys, other array entries and their order survive the merge.
#[test]
fn approve_keeps_other_keys_and_entries() {
    let tmp = TempDir::new().unwrap();
    write_raw(
        tmp.path(),
        r#"{"permissions":{"allow":["Bash(ls)"]},"enabledMcpjsonServers":["a","b"],"x":1}"#,
    );

    assert!(
        approve_project_server(tmp.path(), "trusty-review")
            .unwrap()
            .added
    );

    assert_eq!(
        read(tmp.path()),
        json!({
            "permissions": {"allow": ["Bash(ls)"]},
            "enabledMcpjsonServers": ["a", "b", "trusty-review"],
            "x": 1
        })
    );
}

/// A second run adds nothing and does not rewrite the file.
#[test]
fn approve_is_idempotent() {
    let tmp = TempDir::new().unwrap();
    approve_project_server(tmp.path(), "trusty-review").unwrap();
    let first = std::fs::read(settings_path(tmp.path())).unwrap();

    let second = approve_project_server(tmp.path(), "trusty-review").unwrap();

    assert!(!second.added, "an already-listed name is not added twice");
    assert_eq!(std::fs::read(settings_path(tmp.path())).unwrap(), first);
    assert_eq!(
        read(tmp.path())["enabledMcpjsonServers"],
        json!(["trusty-review"])
    );
}

/// Invalid JSON is an error and the file keeps its exact bytes.
#[test]
fn approve_refuses_an_unparseable_file_and_leaves_it() {
    let tmp = TempDir::new().unwrap();
    write_raw(tmp.path(), "{ not json, // user notes");

    let err = approve_project_server(tmp.path(), "trusty-review")
        .expect_err("an unparseable settings file must not be overwritten");

    assert!(err.to_string().contains("not valid JSON"), "{err}");
    assert!(err.to_string().contains("fix or remove"), "{err}");
    assert_eq!(
        std::fs::read_to_string(settings_path(tmp.path())).unwrap(),
        "{ not json, // user notes"
    );
}

/// A non-array `enabledMcpjsonServers` is user content: error, file unchanged.
#[test]
fn approve_refuses_a_non_array_enabled_key() {
    let tmp = TempDir::new().unwrap();
    let body = r#"{"enabledMcpjsonServers":"trusty-review"}"#;
    write_raw(tmp.path(), body);

    let err = approve_project_server(tmp.path(), "trusty-review")
        .expect_err("a non-array key must not be replaced");

    assert!(err.to_string().contains("not an array"), "{err}");
    assert_eq!(
        std::fs::read_to_string(settings_path(tmp.path())).unwrap(),
        body
    );
}

/// A refusal in the same file is reported, and left in place.
#[test]
fn approve_reports_a_same_file_refusal() {
    let tmp = TempDir::new().unwrap();
    write_raw(
        tmp.path(),
        r#"{"disabledMcpjsonServers":["trusty-review"]}"#,
    );

    let got = approve_project_server(tmp.path(), "trusty-review").unwrap();

    assert!(got.added && got.also_disabled);
    assert_eq!(
        read(tmp.path())["disabledMcpjsonServers"],
        json!(["trusty-review"])
    );
}

/// The `--project` path writes the entry and the approval together.
#[test]
fn declare_project_server_writes_entry_and_approval() {
    let tmp = TempDir::new().unwrap();

    let got = declare_project_server(tmp.path(), "trusty-review", stdio("trusty-review")).unwrap();

    assert!(got.entry_changed && got.approval.added);
    let mcp: Value = serde_json::from_str(
        &std::fs::read_to_string(tmp.path().join(mcp_config::MCP_JSON)).unwrap(),
    )
    .unwrap();
    assert_eq!(
        mcp["mcpServers"]["trusty-review"]["command"],
        "trusty-review"
    );
    assert_eq!(
        read(tmp.path())["enabledMcpjsonServers"],
        json!(["trusty-review"])
    );
}

/// A project opted in before #11795 (entry present, no approval) gains it.
#[test]
fn declare_project_server_approves_an_existing_entry() {
    let tmp = TempDir::new().unwrap();
    mcp_config::add_project_server(tmp.path(), "trusty-review", stdio("trusty-review")).unwrap();

    let got = declare_project_server(tmp.path(), "trusty-review", stdio("trusty-review")).unwrap();

    assert!(!got.entry_changed, "the equal entry is not rewritten");
    assert!(got.approval.added);
    assert_eq!(
        read(tmp.path())["enabledMcpjsonServers"],
        json!(["trusty-review"])
    );
}

/// An unparseable settings file fails the declaration; the file is unchanged.
#[test]
fn declare_project_server_fails_closed_on_a_bad_settings_file() {
    let tmp = TempDir::new().unwrap();
    write_raw(tmp.path(), "not json");

    let err = declare_project_server(tmp.path(), "trusty-review", stdio("trusty-review"))
        .expect_err("no success while the approval is not written");

    assert!(format!("{err:#}").contains("NOT approved"), "{err:#}");
    assert_eq!(
        std::fs::read_to_string(settings_path(tmp.path())).unwrap(),
        "not json"
    );
}

/// Concurrent writers each add their own name; every name survives (#11795).
///
/// Without the settings lock two read-merge-write cycles overlap and the
/// slower one republishes a snapshot missing the faster one's name.
#[test]
fn approve_keeps_both_names_under_concurrent_writers() {
    const WRITERS: usize = 8;
    for round in 0..10 {
        let tmp = TempDir::new().unwrap();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(WRITERS));
        let handles: Vec<_> = (0..WRITERS)
            .map(|i| {
                let dir = tmp.path().to_path_buf();
                let barrier = std::sync::Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    approve_project_server(&dir, &format!("server-{i}")).unwrap()
                })
            })
            .collect();
        for handle in handles {
            assert!(handle.join().unwrap().added);
        }

        let names = read(tmp.path())["enabledMcpjsonServers"].clone();
        let names = names.as_array().unwrap();
        assert_eq!(
            names.len(),
            WRITERS,
            "round {round}: lost update: {names:?}"
        );
        for i in 0..WRITERS {
            assert!(
                names.contains(&json!(format!("server-{i}"))),
                "round {round}: server-{i} missing from {names:?}"
            );
        }
    }
}
