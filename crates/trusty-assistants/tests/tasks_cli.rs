//! `ta tasks` against the built binary (#13437).
//!
//! Why: the exit codes (0 ok, 2 refused, 1 store failure) and the reopened
//! store are only observable through the real binary.
//! Every run is under a temporary `$HOME` holding two instance homes.
//! Test: this file IS the test.

mod common;

use std::path::PathBuf;
use std::process::Output;

use serde_json::Value;
use tempfile::TempDir;

/// A home whose `trusty-agents` holds `demo-a` and `demo-b`.
fn home() -> TempDir {
    let home = tempfile::tempdir().expect("home");
    for id in ["demo-a", "demo-b"] {
        let dir = home.path().join("trusty-agents").join(id);
        std::fs::create_dir_all(&dir).expect("instance");
        std::fs::write(dir.join("instructions.md"), "You help.\n").expect("md");
    }
    home
}

fn store_of(home: &TempDir, id: &str) -> PathBuf {
    home.path()
        .join("trusty-agents")
        .join(id)
        .join("stores")
        .join("tasks.jsonl")
}

fn ta(home: &TempDir, args: &[&str]) -> Output {
    let mut words = vec!["tasks"];
    words.extend_from_slice(args);
    common::ta(home).args(&words).output().expect("run ta")
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// The one JSON object a `--json` run printed; exit 0 required.
fn json(out: &Output) -> Value {
    assert_eq!(out.status.code(), Some(0), "stderr: {}", stderr(out));
    serde_json::from_str(stdout(out).trim()).expect("json")
}

#[test]
fn add_reopen_show_and_change_state() {
    let home = home();
    let a = ["--assistant", "demo-a"];
    let list = json(&ta(
        &home,
        &[&["list-new", "--name", "Work", "--json"][..], &a[..]].concat(),
    ));
    assert_eq!(list["owner"], "user:owner");
    assert_eq!(list["acting_assistant"], "demo-a");

    let add = [
        &[
            "add",
            "--list",
            "Work",
            "--title",
            "Draft the Q1 note",
            "--due",
            "2026-12-14",
            "--idem",
            "turn-1",
            "--source",
            "thr_0000000000000001",
            "--json",
        ][..],
        &a[..],
    ]
    .concat();
    let first = json(&ta(&home, &add));
    let id = first["id"].as_str().expect("id").to_string();
    // A retry with the same key returns the first task and writes nothing.
    let lines = std::fs::read_to_string(store_of(&home, "demo-a"))
        .expect("store")
        .lines()
        .count();
    let again = json(&ta(&home, &add));
    assert_eq!(again["id"], first["id"]);
    let after = std::fs::read_to_string(store_of(&home, "demo-a"))
        .expect("store")
        .lines()
        .count();
    assert_eq!(after, lines);

    // Each run is a new process, so `show` reads the reopened store.
    let show = ta(&home, &[&["show", "--list", "Work"][..], &a[..]].concat());
    assert_eq!(show.status.code(), Some(0), "stderr: {}", stderr(&show));
    let text = stdout(&show);
    for want in [
        "owner user:owner",
        "creator user:owner",
        "via assistant:demo-a",
        "Draft the Q1 note",
        "due 2026-12-14",
        "source thr_0000000000000001",
        id.as_str(),
    ] {
        assert!(text.contains(want), "`{want}` missing: {text}");
    }

    for (verb, state) in [
        ("done", "done"),
        ("reopen", "open"),
        ("cancel", "cancelled"),
    ] {
        let changed = json(&ta(
            &home,
            &[&[verb, id.as_str(), "--json"][..], &a[..]].concat(),
        ));
        assert_eq!(changed["state"], state, "{verb}");
    }
}

#[test]
fn another_users_list_exits_2_like_an_unknown_one() {
    let home = home();
    let made = ta(
        &home,
        &["list-new", "--assistant", "demo-a", "--name", "Work"],
    );
    assert_eq!(made.status.code(), Some(0), "stderr: {}", stderr(&made));

    let forbidden = ta(
        &home,
        &[
            "show",
            "--assistant",
            "demo-a",
            "--list",
            "Work",
            "--as",
            "user:bob",
        ],
    );
    let missing = ta(
        &home,
        &[
            "show",
            "--assistant",
            "demo-b",
            "--list",
            "Work",
            "--as",
            "user:bob",
        ],
    );
    assert_eq!(
        forbidden.status.code(),
        Some(2),
        "stderr: {}",
        stderr(&forbidden)
    );
    assert_eq!(
        missing.status.code(),
        Some(2),
        "stderr: {}",
        stderr(&missing)
    );
    assert_eq!(stderr(&forbidden), stderr(&missing));
    assert!(stdout(&forbidden).is_empty());

    let write = ta(
        &home,
        &[
            "add",
            "--assistant",
            "demo-a",
            "--list",
            "Work",
            "--title",
            "x",
            "--as",
            "user:bob",
        ],
    );
    assert_eq!(write.status.code(), Some(2), "stderr: {}", stderr(&write));
    assert_eq!(stderr(&write), stderr(&missing));

    let bad_flag = ta(&home, &["lists", "--assistant", "demo-a", "--nope"]);
    assert_eq!(
        bad_flag.status.code(),
        Some(2),
        "stderr: {}",
        stderr(&bad_flag)
    );
}

#[test]
fn a_corrupt_store_exits_1() {
    let home = home();
    let made = ta(
        &home,
        &["list-new", "--assistant", "demo-a", "--name", "Work"],
    );
    assert_eq!(made.status.code(), Some(0), "stderr: {}", stderr(&made));
    let path = store_of(&home, "demo-a");
    let mut text = std::fs::read_to_string(&path).expect("store");
    text.push_str("not json\n");
    std::fs::write(&path, text).expect("corrupt");

    let out = ta(&home, &["lists", "--assistant", "demo-a"]);
    assert_eq!(out.status.code(), Some(1), "stderr: {}", stderr(&out));
}
