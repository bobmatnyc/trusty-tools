//! `run-start`: the run folder's files, and the start row (#13886).
//!
//! Why: the run must read exactly the files of its record, and the start row
//! proves that this hook, and so the settings that also name `run-tool`, ran.
//! What: on `SessionStart`, [`prepares`] copies the record's files into the
//! empty run folder, each checked against its hash and read-only, then writes
//! the start row. Any fault removes its own copies and writes no row; only a
//! start row that was not synced can stay, see [`start_row`]. On
//! `InstructionsLoaded` it writes one row, for which the answer is held.
//! Test: `tests/secondary_run_start.rs`, and the test here.

use std::path::{Path, PathBuf};
use std::time::Duration;

use super::hook::{run_row, s, token};
use super::locked;
use super::record::{self, Record, State};
use crate::pyjson_load::{PyInt, PyValue, loads};
use crate::pyval::get;
use crate::secondary::fsio::{SyncFn, decode, fsync};
use crate::secondary::time::Stamp;
use crate::sha256::sha256_hex;

/// The copies this call made; dropped, by a panic too, it removes them.
#[derive(Default)]
struct Copies(Vec<PathBuf>);

impl Drop for Copies {
    fn drop(&mut self) {
        for path in &self.0 {
            // Without a start row the answer is held, whatever stays here.
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Why: the hook's one answer (module doc).
/// What: `true` when the event was handled and its row is written.
/// Test: `an_empty_folder_gets_read_only_copies_and_one_start_row`,
/// `a_loaded_instruction_file_leaves_a_row_without_its_path`.
pub(super) fn prepares(users: &Path, id: &str, input: &[u8], wait: Duration) -> bool {
    let Ok(users) = record::resolved(users) else {
        return false;
    };
    locked(&users, wait, || {
        step(&users, id, input, wait, fsync).is_some()
    })
    .unwrap_or(false)
}

fn step(users: &Path, id: &str, input: &[u8], wait: Duration, sync: SyncFn) -> Option<()> {
    let call = loads(&decode(input).ok()?).ok()?;
    let rec = record::load(users, id).ok()?;
    let session = ("session_id", token(get(&call, "session_id")));
    let PyValue::Str(event) = get(&call, "hook_event_name")? else {
        return None;
    };
    match event.as_str() {
        "SessionStart" => {
            let mut copies = copy_files(&call, &rec)?;
            let count = i64::try_from(copies.0.len()).ok()?;
            start_row(users, id, session, count, wait, sync)?;
            copies.0.clear();
            Some(())
        }
        "InstructionsLoaded" => {
            let kind = ("memory_type", token(get(&call, "memory_type")));
            run_row(
                users,
                id,
                "instructions",
                vec![session, kind],
                wait,
                sync,
                || true,
            )
            .ok()
        }
        _ => None,
    }
}

/// Why: a start row that was written but not synced does not start the run, and
/// must not stand alone then.
/// What: writes the start row with the number of `files`. When it was begun and
/// failed, a second row of the same kind follows if it can, with the decision
/// `deny` and the code `unsynced`. That is no guarantee: only a start row with
/// no other after it counts, and only together with exit code 0.
/// Test: `a_start_row_that_cannot_be_synced_is_followed_by_an_unsynced_row`.
fn start_row(
    users: &Path,
    id: &str,
    session: (&'static str, PyValue),
    files: i64,
    wait: Duration,
    sync: SyncFn,
) -> Option<()> {
    let count = ("files", PyValue::Int(PyInt::Small(files)));
    let mut begun = false;
    let go = || {
        begun = true;
        true
    };
    let row = vec![session.clone(), count];
    if run_row(users, id, "start", row, wait, sync, go).is_ok() {
        return Some(());
    }
    if begun {
        let after = vec![
            session,
            ("decision", s("deny")),
            ("rule", s("SU-20")),
            ("code", s("unsynced")),
        ];
        // The run is not prepared, with or without this row.
        let _ = run_row(users, id, "start", after, wait, sync, || true);
    }
    None
}

fn copy_files(call: &PyValue, rec: &Record) -> Option<Copies> {
    let PyValue::Str(session) = get(call, "session_id")? else {
        return None;
    };
    if rec.state != State::Running {
        return None;
    }
    rec.live(session, Stamp::now_utc()).ok()?;
    let dir = rec.real_run_dir().ok()?;
    let mut entries = std::fs::read_dir(&dir).ok()?;
    if entries.next().is_some() {
        return None;
    }
    let mut copies = Copies::default();
    for f in &rec.files {
        let bytes = record::read_plain(&Path::new(&rec.source_dir).join(&f.name)).ok()?;
        if sha256_hex(&bytes) != f.sha256 {
            return None;
        }
        let copy = dir.join(&f.name);
        record::put(&copy, &bytes, 0o400).ok()?;
        copies.0.push(copy);
    }
    Some(copies)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secondary::pyerr::PyErr;
    use crate::secondary::run::{NewRun, advance, create};

    fn failing(_: &std::fs::File, _: &Path) -> Result<(), PyErr> {
        Err(PyErr::value("invented"))
    }

    /// Whether the run started, the number of copies, and the code of each row
    /// (empty without one), after one start with `sync`.
    fn started(sync: SyncFn) -> (bool, usize, Vec<String>) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (users, run_dir) = (root.join("users"), root.join("run"));
        std::fs::create_dir(&users).unwrap();
        let registry = r#"{"version": 1, "enabled": true, "users": [{"name": "zz",
            "status": "active", "sessions": [], "classes": [], "sender_id": "users/zz-1",
            "channels": [{"kind": "g", "id": "sp"}]}]}"#;
        std::fs::write(users.join("registry.json"), registry).unwrap();
        let new = NewRun {
            request_id: "r1",
            sender_id: Some("users/zz-1"),
            channel: "g",
            space: "sp",
            session_id: "s1",
            seconds: 600,
            run_dir: &run_dir,
            files: &[("a.txt", b"text")],
        };
        create(&users, &new).unwrap();
        for state in [State::Checking, State::Running] {
            advance(&users, "r1", state, "").unwrap();
        }
        let input = br#"{"hook_event_name": "SessionStart", "session_id": "s1"}"#;
        let done = step(&users, "r1", input, Duration::from_secs(60), sync).is_some();
        let log = record::state_dir(&users, "r1").join("guard.jsonl");
        let text = std::fs::read_to_string(log).unwrap();
        let codes = text.lines().map(|l| {
            let v: serde_json::Value = serde_json::from_str(l).unwrap();
            assert_eq!(v["row"], "start");
            assert_eq!(v["session_id"], "s1");
            v["code"].as_str().unwrap_or_default().to_owned()
        });
        let copies = std::fs::read_dir(&run_dir).unwrap().count();
        (done, copies, codes.collect())
    }

    #[test]
    fn a_start_row_that_cannot_be_synced_is_followed_by_an_unsynced_row() {
        let codes = |c: &[&str]| c.iter().map(|c| (*c).to_owned()).collect::<Vec<_>>();
        assert_eq!(started(failing), (false, 0, codes(&["", "unsynced"])));
        // The control: a good sync needs no second row.
        assert_eq!(started(fsync), (true, 1, codes(&[""])));
    }
}
