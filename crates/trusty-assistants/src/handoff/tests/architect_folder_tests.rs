//! The Architect's files, read from made-up copies (#14492).
//!
//! No test reads the real folder.
//! Test: this file IS the test.

use std::collections::HashSet;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde_json::{Value, json};

use super::super::architect_folder::{
    ARCHIVE_FILE, ArchitectFolder, ENV_ARCHITECT_DIR, REPLIES_FILE, STATE_FILE,
};

/// A made-up Architect checkout: no replies, no task.
pub(crate) struct MadeUp {
    root: tempfile::TempDir,
}

impl MadeUp {
    pub fn new() -> Self {
        let made = Self {
            root: tempfile::tempdir().expect("tempdir"),
        };
        std::fs::create_dir_all(made.root().join("inbox")).expect("inbox");
        std::fs::create_dir_all(made.tasks_dir()).expect("tasks");
        std::fs::write(made.replies(), "").expect("replies");
        std::fs::write(made.tasks_dir().join(ARCHIVE_FILE), "").expect("archive");
        made.set_live(&[]);
        made
    }

    pub fn root(&self) -> &Path {
        self.root.path()
    }

    pub fn folder(&self) -> ArchitectFolder {
        ArchitectFolder::at(self.root())
    }

    pub fn replies(&self) -> PathBuf {
        self.root().join("inbox").join(REPLIES_FILE)
    }

    pub fn tasks_dir(&self) -> PathBuf {
        self.root().join("local/il/.trusty-mpm/datg")
    }

    /// Append one reply of the Architect.
    pub fn reply(&self, id: &str, ts: &str, text: &str) {
        let row = json!({ "ts": ts, "id": id, "from": "architect", "text": text });
        append(&self.replies(), &format!("{row}\n"));
    }

    /// The live tasks, as `(id, status)`.
    pub fn set_live(&self, tasks: &[(&str, &str)]) {
        let tasks: Vec<Value> = tasks
            .iter()
            .map(|(id, status)| json!({ "id": id, "status": status, "title": "t" }))
            .collect();
        let state = json!({ "code": "ar", "tasks": tasks, "items": [] });
        std::fs::write(self.tasks_dir().join(STATE_FILE), state.to_string()).expect("state");
    }

    /// Append one finished task.
    pub fn close(&self, id: &str, closed_at: &str) {
        let row = json!({ "archived_at": closed_at, "closed_at": closed_at, "kind": "task",
                          "item": { "id": id, "status": "done" }, "cv": 1 });
        append(&self.tasks_dir().join(ARCHIVE_FILE), &format!("{row}\n"));
    }
}

fn append(path: &Path, text: &str) {
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(path)
        .expect("open");
    file.write_all(text.as_bytes()).expect("append");
}

fn ids<'a>(ids: &[&'a str]) -> HashSet<&'a str> {
    ids.iter().copied().collect()
}

fn time(at: &str) -> DateTime<Utc> {
    at.parse().expect("time")
}

/// Only the wanted ids come back, and a second read starts where the first
/// one ended.
#[test]
fn only_what_is_new_is_read() {
    let made = MadeUp::new();
    made.reply("a1", "t1", "first");
    made.reply("other", "t2", "not mine");
    append(&made.replies(), "not json\n");
    let first = made.folder().replies_after(None, &ids(&["a1"])).unwrap();
    assert_eq!(first.replies.len(), 1);
    assert_eq!(first.replies[0].text, "first");
    assert_eq!((first.bad, first.restarted), (1, false));
    let len = std::fs::metadata(made.replies()).unwrap().len();
    assert_eq!(first.position.offset, len);

    made.reply("a1", "t3", "second");
    let next = made
        .folder()
        .replies_after(Some(&first.position), &ids(&["a1"]))
        .unwrap();
    let texts: Vec<&str> = next.replies.iter().map(|r| r.text.as_str()).collect();
    assert_eq!(texts, ["second"]);
    assert_eq!((next.bad, next.restarted), (0, false));
}

/// A file that got shorter, and one replaced by another of at least the same
/// length, are both read from the start.
#[test]
fn a_cut_or_replaced_file_is_read_from_its_start() {
    let made = MadeUp::new();
    made.reply("a1", "t1", "first");
    made.reply("a1", "t2", "second");
    let at = made
        .folder()
        .replies_after(None, &ids(&["a1"]))
        .unwrap()
        .position;

    std::fs::write(made.replies(), "").unwrap();
    made.reply("a1", "t3", "after the cut");
    let cut = made
        .folder()
        .replies_after(Some(&at), &ids(&["a1"]))
        .unwrap();
    assert!(cut.restarted);
    assert_eq!(cut.replies.len(), 1);

    made.reply("a1", "t4", &"long ".repeat(200));
    let replaced = made
        .folder()
        .replies_after(Some(&at), &ids(&["a1"]))
        .unwrap();
    assert!(replaced.restarted, "a longer file with other bytes");
    assert_eq!(replaced.replies.len(), 2);
}

/// A line without its newline is still being written.
#[test]
fn a_line_still_being_written_waits() {
    let made = MadeUp::new();
    made.reply("a1", "t1", "first");
    append(&made.replies(), "{\"ts\":\"t2\",\"id\":\"a1\",");
    let first = made.folder().replies_after(None, &ids(&["a1"])).unwrap();
    assert_eq!((first.replies.len(), first.bad), (1, 0));
    append(
        &made.replies(),
        "\"from\":\"architect\",\"text\":\"second\"}\n",
    );
    let next = made
        .folder()
        .replies_after(Some(&first.position), &ids(&["a1"]))
        .unwrap();
    assert_eq!(next.replies[0].text, "second");
}

/// The Architect uses an id again: a close before the message says nothing
/// about the task the message named.
#[test]
fn a_task_is_closed_only_when_it_closed_after_the_message() {
    let made = MadeUp::new();
    made.set_live(&[("ar-x07", "parked"), ("ar-x08", "done")]);
    made.close("ar-x09", "2026-10-01T08:00Z");
    made.close("ar-x10", "2026-10-01T08:00Z");
    made.close("ar-x10", "2026-12-27T10:05Z");
    made.close("ar-x07", "2026-12-27T11:00Z");
    let tasks = made.folder().tasks().unwrap();
    let sent = time("2026-12-27T10:05:30Z");
    assert!(tasks.closed_since("ar-x10", sent));
    assert!(tasks.closed_since("ar-x10@1227", sent), "a date part");
    assert!(tasks.closed_since("ar-x08", sent));
    assert!(!tasks.closed_since("ar-x09", sent), "closed before");
    assert!(!tasks.closed_since("ar-x07", sent), "live again");
    assert!(!tasks.closed_since("ar-x11", sent), "not there");
}

/// A partly read task list could show a closed task as open.
#[test]
fn a_task_file_that_cannot_be_read_is_an_error() {
    let made = MadeUp::new();
    append(&made.tasks_dir().join(ARCHIVE_FILE), "{\"kind\":\n");
    let bad = made.folder().tasks().unwrap_err();
    assert!(bad.contains(ARCHIVE_FILE), "{bad}");
    std::fs::remove_file(made.tasks_dir().join(STATE_FILE)).unwrap();
    let gone = made.folder().tasks().unwrap_err();
    assert!(gone.contains(STATE_FILE), "{gone}");
    let root = made.root().display().to_string();
    assert!(!gone.contains(&root) && !bad.contains(&root), "a path");
}

/// With no folder named, the bridge would queue the message in its working
/// directory, so there is no folder at all.
#[test]
fn with_no_folder_named_there_is_no_folder() {
    let none = ArchitectFolder::from_env(|_| None).unwrap_err();
    assert!(none.contains(ENV_ARCHITECT_DIR), "{none}");
    let made = MadeUp::new();
    let root = made.root().display().to_string();
    let named = |name: &str| (name == ENV_ARCHITECT_DIR).then(|| root.clone());
    assert_eq!(ArchitectFolder::from_env(named), Ok(made.folder()));
}
