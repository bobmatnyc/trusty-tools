//! #13886: `run-start`, the start hook of a separate run.
//!
//! Why: the run must start with exactly the files of its record, and the start
//! row must prove it; anything else must leave neither.
//! What: each test writes a record by hand and asks the library, with more
//! time than the program has.
//! Test: this file.

mod secondary_run_support;

use std::os::unix::fs::symlink;

use serde_json::{Value, json};
use trusty_architect::secondary::run::{NewRun, State, advance, create};

use secondary_run_support::{FACTS, FACTS_SHA, Ran, SESSION, World, at, mode};

const RID: &str = "r1";

fn prepared() -> World {
    let w = World::new();
    w.prepared(RID);
    w
}

fn start(w: &World, session: &str) -> Ran {
    let input = json!({"hook_event_name": "SessionStart", "session_id": session,
        "source": "startup"});
    w.ask("run-start", RID, &input.to_string())
}

fn names(w: &World) -> Vec<String> {
    let entries = std::fs::read_dir(w.work(RID)).unwrap();
    let mut names: Vec<String> = entries
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

/// The start failed: exit 1, one fixed line, no row, and only `left` in the folder.
#[track_caller]
fn nothing_started(w: &World, ran: &Ran, left: &[&str]) {
    assert_eq!(ran.code, Some(1), "{ran:?}");
    assert_eq!(ran.out, "");
    assert_eq!(ran.err, "The run was not prepared.\n");
    assert_eq!(names(w), left);
    assert_eq!(w.guard_rows(RID), Vec::<Value>::new());
}

#[test]
fn an_empty_folder_gets_read_only_copies_and_one_start_row() {
    let w = prepared();
    start(&w, SESSION).allowed();
    assert_eq!(names(&w), ["facts.txt"]);
    let copy = w.work(RID).join("facts.txt");
    assert_eq!(std::fs::read_to_string(&copy).unwrap(), FACTS);
    assert_eq!(mode(&copy), 0o400);
    let rows = w.guard_rows(RID);
    assert_eq!(rows.len(), 1);
    assert_eq!(
        (&rows[0]["row"], &rows[0]["files"]),
        (&json!("start"), &json!(1))
    );
    assert_eq!(rows[0]["session_id"], SESSION);
    // The guard accepts what the start hook copied.
    w.read(RID).allowed();
}

#[test]
fn a_full_folder_gets_no_copies_and_no_start_row() {
    let w = prepared();
    std::fs::write(w.work(RID).join("other.txt"), "x").unwrap();
    nothing_started(&w, &start(&w, SESSION), &["other.txt"]);
}

#[test]
fn a_source_with_another_hash_leaves_no_copies_and_no_start_row() {
    let w = prepared();
    // The first file is good, so its copy must go again.
    std::fs::write(w.state(RID).join("files/more.txt"), "changed\n").unwrap();
    let mut rec = w.record(RID);
    rec["files"] = json!([{"name": "facts.txt", "sha256": FACTS_SHA},
        {"name": "more.txt", "sha256": FACTS_SHA}]);
    w.put_record(RID, &rec);
    nothing_started(&w, &start(&w, SESSION), &[]);
}

#[test]
fn a_symlinked_source_leaves_no_copies_and_no_start_row() {
    let w = prepared();
    let (source, twin) = (w.state(RID).join("files/facts.txt"), w.root.join("twin"));
    std::fs::rename(&source, &twin).unwrap();
    symlink(&twin, &source).unwrap();
    nothing_started(&w, &start(&w, SESSION), &[]);
}

#[test]
fn another_session_prepares_nothing() {
    let w = prepared();
    let ran = start(&w, "99999999-2222-4333-8444-555555555555");
    nothing_started(&w, &ran, &[]);
}

#[test]
fn an_expired_record_prepares_nothing() {
    let w = prepared();
    let mut rec = w.record(RID);
    rec["expires"] = json!(at(-2));
    w.put_record(RID, &rec);
    nothing_started(&w, &start(&w, SESSION), &[]);
}

#[test]
fn a_record_that_is_not_running_prepares_nothing() {
    for state in ["received", "checking", "sent", "held"] {
        let w = prepared();
        let mut rec = w.record(RID);
        rec["state"] = json!(state);
        w.put_record(RID, &rec);
        nothing_started(&w, &start(&w, SESSION), &[]);
    }
}

#[test]
fn a_second_start_prepares_nothing_and_keeps_the_copies() {
    let w = prepared();
    start(&w, SESSION).allowed();
    let again = start(&w, SESSION);
    assert_eq!(again.code, Some(1), "{again:?}");
    assert_eq!(names(&w), ["facts.txt"]);
    assert_eq!(w.guard_rows(RID).len(), 1);
}

#[test]
fn a_start_row_that_cannot_be_written_leaves_no_copies() {
    let w = prepared();
    std::fs::remove_file(w.state(RID).join("guard.jsonl")).unwrap();
    nothing_started(&w, &start(&w, SESSION), &[]);
}

#[test]
fn a_loaded_instruction_file_leaves_a_row_without_its_path() {
    let w = prepared();
    let input = json!({"hook_event_name": "InstructionsLoaded", "session_id": SESSION,
        "file_path": "/etc/ZZTEXT/CLAUDE.md", "memory_type": "User"});
    w.ask("run-start", RID, &input.to_string()).allowed();
    let rows = w.guard_rows(RID);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["row"], "instructions");
    assert_eq!(rows[0]["memory_type"], "User");
    let text = rows[0].to_string();
    assert!(
        !text.contains("ZZTEXT") && !text.contains("CLAUDE"),
        "{text}"
    );
}

#[test]
fn a_faulty_input_prepares_nothing() {
    for input in ["", "{nope", "[]", r#"{"hook_event_name": "Stop"}"#] {
        let w = prepared();
        nothing_started(&w, &w.ask("run-start", RID, input), &[]);
    }
    let w = prepared();
    nothing_started(&w, &w.program(&["run-start"], "{}"), &[]);
}

/// Why: the other tests write the record by hand.
/// What: both hooks work on a record that `create` and `advance` wrote.
/// Test: this test.
#[test]
fn the_hooks_accept_a_record_that_create_made() {
    let w = World::new();
    let run_dir = w.work(RID);
    let new = NewRun {
        request_id: RID,
        sender_id: Some("users/zz-1"),
        channel: "g",
        space: "sp",
        session_id: SESSION,
        seconds: 600,
        run_dir: &run_dir,
        files: &[("facts.txt", FACTS.as_bytes())],
    };
    create(&w.users, &new).unwrap();
    w.read(RID).denied();
    for state in [State::Checking, State::Running] {
        advance(&w.users, RID, state, "").unwrap();
    }
    start(&w, SESSION).allowed();
    w.read(RID).allowed();
    advance(&w.users, RID, State::Sent, "").unwrap();
    w.read(RID).denied();
    assert_eq!(w.last_code(RID), "state");
}
