//! The port's error arms: a failed lock or replace is an error, never a warning (#12029 P2c).

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use super::{Options, PyStore, PyStoreError};
use crate::clock::FakeClock;
use crate::pyjson_load::{PyValue, loads};

impl PyStore {
    /// A store at `root` in `fmt`, schemas off, on a frozen clock.
    pub(crate) fn for_test(root: &Path, fmt: &str) -> Self {
        let opts = Options {
            fmt: Some(fmt.into()),
            schema_mode: Some("off".into()),
            ..Options::default()
        };
        let none = |_: &str| None;
        let root = root.to_string_lossy();
        match PyStore::new(
            &root,
            opts,
            &none,
            Path::new("/"),
            "/nonexistent".into(),
            Arc::new(FakeClock::new(1_795_784_400.0)),
        ) {
            Ok(s) => s,
            Err(e) => panic!("for_test: {e}"),
        }
    }

    /// `set(coll, id, json)` with the body given as JSON text.
    pub(crate) fn set_json(&self, coll: &str, id: &str, body: &str) -> Result<(), PyStoreError> {
        let data = loads(body).map_err(|e| PyStoreError::Store(e.py_str()))?;
        let (c, i) = (PyValue::Str(coll.into()), PyValue::Str(id.into()));
        self.set(&c, &i, Some(&data), None, None).map(|_| ())
    }
}

fn read(p: &Path) -> String {
    std::fs::read_to_string(p).unwrap_or_else(|_| "absent".into())
}

#[test]
fn a_failed_replace_is_an_error_and_restores_the_batch() -> Result<(), Box<dyn std::error::Error>> {
    for fmt in ["dir", "jsonl"] {
        let tmp = tempfile::tempdir()?;
        let store = PyStore::for_test(tmp.path(), fmt);
        store.set_json("items", "A01", r#"{"status": "open"}"#)?;
        store.set_json("fresh", "F01", r#"{"a": 1}"#)?;
        let (items, fresh) = match fmt {
            "dir" => (tmp.path().join("items"), tmp.path().join("fresh/F01.json")),
            _ => (tmp.path().to_path_buf(), tmp.path().join("fresh.jsonl")),
        };
        let fresh_before = read(&fresh);
        let item_file = if fmt == "dir" {
            items.join("A01.json")
        } else {
            items.join("items.jsonl")
        };
        let item_before = read(&item_file);
        // The second write's temp file cannot be created: the replace never happens.
        std::fs::set_permissions(&items, std::fs::Permissions::from_mode(0o555))?;
        let ops = loads(
            r#"[{"op": "update", "collection": "fresh", "id": "F01", "data": {"a": 2}},
                {"op": "set", "collection": "items", "id": "A02", "data": {"status": "done"}}]"#,
        )
        .map_err(|e| e.py_str())?;
        let got = store.batch(&ops, None);
        std::fs::set_permissions(&items, std::fs::Permissions::from_mode(0o755))?;
        assert!(
            matches!(&got, Err(PyStoreError::Os { errno, .. }) if *errno == libc::EACCES),
            "{fmt}: {got:?}"
        );
        assert_eq!(read(&item_file), item_before, "{fmt}");
        if fmt == "dir" {
            assert!(!items.join("A02.json").exists());
            // The earlier write in another directory was restored.
            assert_eq!(read(&fresh), fresh_before, "{fmt}");
        }
        assert!(store.take_stderr().is_empty(), "{fmt}: never a warning");
    }
    Ok(())
}

#[test]
fn a_lock_that_cannot_be_taken_is_an_error_and_writes_nothing()
-> Result<(), Box<dyn std::error::Error>> {
    // The lock file is a directory: opening it fails.
    let tmp = tempfile::tempdir()?;
    std::fs::create_dir(tmp.path().join(".lock"))?;
    let got = PyStore::for_test(tmp.path(), "dir").set_json("items", "A01", "{}");
    assert!(
        matches!(&got, Err(PyStoreError::Os { class, .. }) if class == "IsADirectoryError"),
        "{got:?}"
    );
    assert!(!tmp.path().join("items").exists());
    // A holder that never lets go: the bounded wait ends in an error.
    let tmp = tempfile::tempdir()?;
    let held = crate::ledger::store::lock(&tmp.path().join(".lock"), None)?;
    let store = PyStore::for_test(tmp.path(), "jsonl").with_lock_wait(Duration::from_millis(50));
    let got = store.set_json("items", "A01", "{}");
    drop(held);
    assert!(matches!(&got, Err(PyStoreError::Unavailable(_))), "{got:?}");
    assert!(!tmp.path().join("items.jsonl").exists());
    // The root is a file: makedirs fails before the lock.
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("afile");
    std::fs::write(&root, "x")?;
    let got = PyStore::for_test(&root, "dir").set_json("items", "A01", "{}");
    assert!(
        matches!(&got, Err(PyStoreError::Os { class, .. }) if class == "FileExistsError"),
        "{got:?}"
    );
    Ok(())
}

/// #12029: `add` mints `uuid4().hex[:20]`: version nibble 4, variant 8-b.
#[test]
fn a_jsonl_add_id_has_the_uuid4_shape() -> Result<(), Box<dyn std::error::Error>> {
    let tmp = tempfile::tempdir()?;
    let store = PyStore::for_test(tmp.path(), "jsonl");
    let out = store.add(
        &PyValue::Str("items".into()),
        Some(&loads("{}").map_err(|e| e.py_str())?),
        None,
    )?;
    let id = out.id.as_bytes();
    assert_eq!(id.len(), 20, "{}", out.id);
    assert!(
        id.iter().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')),
        "{}",
        out.id
    );
    assert_eq!(id[12], b'4', "{}", out.id);
    assert!(b"89ab".contains(&id[16]), "{}", out.id);
    Ok(())
}

// ---- #13516: an owner answer is applied once, keyed by `answer_key` ----
// The reference is the Architect's `scripts/test_dashboard_answer_idempotent.py`
// (#13515): the page's `op_id` is stored in the item as `answer_key`.

use crate::pyjson_load::PyInt;

const OPEN: &str = r#"{"status": "open", "title": "Q", "kind": "question"}"#;
const ANSWER: &str = r#"{"status": "answered", "answer": "A: Approve", "answer_note": "",
    "answered_at": "2026-12-14T15:20:00.000Z", "relayed_at": "", "relayed": false,
    "updated": "2026-12-14T15:20:00.000Z", "answer_key": "k-click-1"}"#;

fn val(text: &str) -> PyValue {
    loads(text).expect("test JSON")
}

fn int(n: i64) -> PyValue {
    PyValue::Int(PyInt::Small(n))
}

fn patch(
    store: &PyStore,
    body: &PyValue,
    if_version: Option<i64>,
) -> Result<super::OpOut, PyStoreError> {
    let (c, i) = (PyValue::Str("items".into()), PyValue::Str("D01".into()));
    store.update(&c, &i, Some(body), if_version.map(int).as_ref(), None)
}

fn doc(store: &PyStore) -> super::PyDocOut {
    let (c, i) = (PyValue::Str("items".into()), PyValue::Str("D01".into()));
    store.get(&c, &i).expect("D01 exists")
}

/// Every file under `root` but the lock, by path.
fn files(root: &Path) -> std::collections::BTreeMap<std::path::PathBuf, Vec<u8>> {
    let mut out = std::collections::BTreeMap::new();
    let mut todo = vec![root.to_path_buf()];
    while let Some(d) = todo.pop() {
        for e in std::fs::read_dir(&d)
            .expect("dir")
            .map(|e| e.expect("entry"))
        {
            let p = e.path();
            if e.file_type().expect("type").is_dir() {
                todo.push(p);
            } else if e.file_name() != ".lock" {
                out.insert(p.clone(), std::fs::read(&p).expect("read"));
            }
        }
    }
    out
}

/// Python `test_a_resend_after_a_lost_ack_answers_the_item_once`: the same
/// key twice leaves one answer and one version, whatever `if_version` the
/// resend carries, and a relay between the two is not undone.
#[test]
fn a_repeated_answer_key_leaves_one_answer_and_one_version() {
    for fmt in ["dir", "jsonl"] {
        let tmp = tempfile::tempdir().expect("tempdir");
        let store = PyStore::for_test(tmp.path(), fmt);
        store.set_json("items", "D01", OPEN).expect("seed");
        patch(&store, &val(ANSWER), Some(1)).expect("first answer");
        assert_eq!(doc(&store).version, PyInt::Small(2), "{fmt}");
        let relay = r#"{"relayed_at": "2026-12-14T15:21:00Z", "relayed": true, "answer_note": "Relayed 15:21Z"}"#;
        patch(&store, &val(relay), None).expect("relay");
        let before = files(tmp.path());
        for iv in [Some(1), None] {
            let again = patch(&store, &val(ANSWER), iv);
            assert!(again.is_ok(), "{fmt} if_version {iv:?}: {again:?}");
            assert_eq!(again.expect("ok").version, Some(PyInt::Small(3)), "{fmt}");
        }
        let d = doc(&store);
        assert_eq!(d.version, PyInt::Small(3), "{fmt}: a replay writes nothing");
        assert_eq!(
            crate::pyval::get(&d.data, "relayed"),
            Some(&PyValue::Bool(true))
        );
        assert_eq!(files(tmp.path()), before, "{fmt}: no byte changed");
    }
}

/// Python `test_a_different_stored_answer_is_not_overwritten`: an item
/// already answered with another key, or none, refuses the answer (409).
#[test]
fn a_conflicting_answer_is_409_with_the_stored_answer_and_overwrites_nothing() {
    let stored = [r#"{"answer_key": "k-other-device"}"#, "{}"];
    for fmt in ["dir", "jsonl"] {
        for extra in stored {
            let tmp = tempfile::tempdir().expect("tempdir");
            let store = PyStore::for_test(tmp.path(), fmt);
            let mut body = val(r#"{"status": "answered", "answer": "B: Reject", "title": "Q"}"#);
            if let (PyValue::Dict(b), PyValue::Dict(x)) = (&mut body, val(extra)) {
                b.extend(x);
            }
            let (c, i) = (PyValue::Str("items".into()), PyValue::Str("D01".into()));
            store.set(&c, &i, Some(&body), None, None).expect("seed");
            let before = files(tmp.path());
            for iv in [Some(1), None] {
                let got = patch(&store, &val(ANSWER), iv);
                let want = "items/D01: already answered with answer 'B: Reject'; \
                            answer_key k-click-1 not applied";
                assert!(
                    matches!(&got, Err(PyStoreError::Conflict(m)) if m == want),
                    "{fmt} {extra} if_version {iv:?}: {got:?}"
                );
            }
            assert_eq!(
                files(tmp.path()),
                before,
                "{fmt} {extra}: nothing overwritten"
            );
        }
    }
}

/// A new key on an item that is still open or interactive is a normal write.
#[test]
fn a_new_answer_key_on_an_open_or_interactive_item_is_applied() {
    let seeds = [
        r#"{"status": "open", "title": "Q", "answer_key": "k-old"}"#,
        r#"{"status": "interactive", "answer": "Respond interactively", "title": "Q"}"#,
    ];
    for seed in seeds {
        let tmp = tempfile::tempdir().expect("tempdir");
        let store = PyStore::for_test(tmp.path(), "dir");
        store.set_json("items", "D01", seed).expect("seed");
        patch(&store, &val(ANSWER), Some(1)).expect("applied");
        let d = doc(&store);
        assert_eq!(d.version, PyInt::Small(2), "{seed}");
        let key = crate::pyval::get(&d.data, "answer_key");
        assert_eq!(key, Some(&PyValue::Str("k-click-1".into())), "{seed}");
    }
}

/// Python `test_a_key_that_is_not_a_string_is_refused_and_nothing_is_written`.
#[test]
fn an_answer_key_that_is_not_a_non_empty_string_is_refused() {
    for bad in ["7", r#""""#, "null"] {
        let tmp = tempfile::tempdir().expect("tempdir");
        let store = PyStore::for_test(tmp.path(), "dir");
        store.set_json("items", "D01", OPEN).expect("seed");
        let before = files(tmp.path());
        let body = val(&ANSWER.replace(r#""k-click-1""#, bad));
        let got = patch(&store, &body, Some(1));
        let want = "items/D01: answer_key must be a non-empty string";
        assert!(
            matches!(&got, Err(PyStoreError::Store(m)) if m == want),
            "{bad}: {got:?}"
        );
        assert_eq!(files(tmp.path()), before, "{bad}");
    }
}
