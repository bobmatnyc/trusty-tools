//! `ListMemo` (#13585): the staleness contract of `dashboard_list_memo.py`,
//! driven on an injected clock. The directory mtime is set a minute back at
//! setup so every later change moves it, whatever the filesystem's tick.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::PyStore;
use super::memo::{LIST_MAX_AGE_NS, LIST_SETTLE_NS};
use crate::pyjson_load::PyValue;
use crate::pyval::get;

/// A hand-moved clock in ns.
type Hand = Arc<Mutex<i128>>;

fn ns(t: SystemTime) -> i128 {
    i128::try_from(
        t.duration_since(UNIX_EPOCH)
            .expect("after epoch")
            .as_nanos(),
    )
    .expect("fits i128")
}

fn advance(h: &Hand, by: i128) {
    *h.lock().expect("clock") += by;
}

/// Sets `path`'s mtime to `secs` before the real now.
fn backdate(path: &Path, secs: u64) {
    let t = SystemTime::now() - Duration::from_secs(secs);
    std::fs::File::open(path)
        .and_then(|f| f.set_modified(t))
        .expect("set mtime");
}

/// `<root>/items` with docs `a`, `b`, `c`, the directory a minute old, and a
/// store whose memo reads the hand clock (starting at the real now).
fn setup(root: &Path) -> (PyStore, Hand) {
    let dir = root.join("items");
    std::fs::create_dir_all(&dir).expect("mkdir");
    for id in ["a", "b", "c"] {
        write(&dir, id, &format!(r#"{{"version": 1, "title": "{id}"}}"#));
    }
    backdate(&dir, 60);
    let hand: Hand = Arc::new(Mutex::new(ns(SystemTime::now())));
    let h = Arc::clone(&hand);
    let store =
        PyStore::for_test(root, "dir").with_memo_clock(Arc::new(move || *h.lock().expect("clock")));
    (store, hand)
}

fn write(dir: &Path, id: &str, text: &str) {
    std::fs::write(dir.join(format!("{id}.json")), text).expect("write doc");
}

/// Replaces `<dir>/<id>.json` atomically (a new inode; the dir mtime moves).
fn replace(dir: &Path, id: &str, text: &str) {
    let tmp = dir.join(format!(".{id}.tmp"));
    std::fs::write(&tmp, text).expect("write tmp");
    std::fs::rename(&tmp, dir.join(format!("{id}.json"))).expect("rename");
}

/// The shared read of `items`: `(id, title)` per doc.
fn read(store: &PyStore) -> Vec<(String, String)> {
    let docs = store
        .list_docs_shared_gen(&PyValue::Str("items".into()), None, None, false, None)
        .expect("shared read")
        .0;
    docs.iter()
        .map(|d| {
            let t = match get(&d.data, "title") {
                Some(PyValue::Str(s)) => s.clone(),
                _ => String::new(),
            };
            (d.id.clone(), t)
        })
        .collect()
}

fn pairs(v: &[(&str, &str)]) -> Vec<(String, String)> {
    v.iter()
        .map(|(a, b)| ((*a).to_owned(), (*b).to_owned()))
        .collect()
}

#[test]
fn a_settled_memo_answers_without_a_load() {
    let tmp = tempfile::tempdir().expect("tmp");
    let (store, _) = setup(tmp.path());
    let items = PyValue::Str("items".into());
    let first = store
        .list_docs_shared_gen(&items, None, None, false, None)
        .expect("read")
        .0;
    assert_eq!(store.memo().loads(), 3, "the first read parses each file");
    let second = store
        .list_docs_shared_gen(&items, None, None, false, None)
        .expect("read")
        .0;
    assert_eq!(store.memo().loads(), 3, "the memo answers");
    assert!(Arc::ptr_eq(&first[0], &second[0]), "a hit shares the doc");
    let plain = store
        .list_docs(&items, None, None, false, None)
        .expect("plain read");
    let shared: Vec<_> = second.iter().map(|d| (**d).clone()).collect();
    assert_eq!(shared, plain, "the shared read equals the plain one");
}

#[test]
fn a_touched_file_is_the_only_one_reread() {
    let tmp = tempfile::tempdir().expect("tmp");
    let (store, hand) = setup(tmp.path());
    let dir = tmp.path().join("items");
    read(&store);
    // An in-place edit moves no directory mtime: the memo answers until aged.
    write(&dir, "b", r#"{"version": 2, "title": "b2"}"#);
    assert_eq!(read(&store)[1].1, "b", "inside the max age");
    advance(&hand, LIST_MAX_AGE_NS);
    assert_eq!(read(&store)[1].1, "b", "the aged memo answers once more");
    store.memo().wait_idle();
    assert_eq!(store.memo().loads(), 4, "only b is parsed again");
    assert_eq!(read(&store), pairs(&[("a", "a"), ("b", "b2"), ("c", "c")]));
    // A touch moves the file's mtime; an atomic rewrite moves the dir's too.
    let f = std::fs::File::options()
        .write(true)
        .open(dir.join("a.json"))
        .expect("open a");
    f.set_modified(SystemTime::now() - Duration::from_secs(5))
        .expect("touch a");
    replace(&dir, "c", r#"{"title": "c2"}"#);
    read(&store);
    store.memo().wait_idle();
    assert_eq!(store.memo().loads(), 6, "a and c are parsed again");
    assert_eq!(read(&store), pairs(&[("a", "a"), ("b", "b2"), ("c", "c2")]));
}

#[test]
fn a_deleted_file_drops_out() {
    let tmp = tempfile::tempdir().expect("tmp");
    let (store, _) = setup(tmp.path());
    read(&store);
    std::fs::remove_file(tmp.path().join("items/c.json")).expect("rm c");
    assert_eq!(read(&store).len(), 3, "the memo answers; a re-scan starts");
    store.memo().wait_idle();
    assert_eq!(read(&store), pairs(&[("a", "a"), ("b", "b")]));
    assert_eq!(store.memo().loads(), 3, "no file parsed again");
}

#[test]
fn a_store_write_invalidates_the_memo() {
    let tmp = tempfile::tempdir().expect("tmp");
    let (store, hand) = setup(tmp.path());
    read(&store);
    store
        .set_json("items", "d", r#"{"title": "d"}"#)
        .expect("store write");
    // The write moved the directory mtime to the real now; past the settle
    // window the request scans and keeps the list.
    advance(&hand, LIST_SETTLE_NS + 1_000_000_000);
    let docs = read(&store);
    assert_eq!(
        docs.last(),
        Some(&("d".to_owned(), "d".to_owned())),
        "{docs:?}"
    );
}

#[test]
fn a_scan_inside_the_settle_window_is_not_kept() {
    let tmp = tempfile::tempdir().expect("tmp");
    let (store, hand) = setup(tmp.path());
    // The directory changed one second before the clock's now.
    let meta = std::fs::metadata(tmp.path().join("items")).expect("stat");
    let mtime = ns(meta.modified().expect("mtime"));
    *hand.lock().expect("clock") = mtime + 1_000_000_000;
    read(&store);
    read(&store);
    assert_eq!(store.memo().loads(), 3, "files are cached either way");
    assert!(
        store.memo().is_empty(),
        "an unsettled request scan keeps no list"
    );
    advance(&hand, LIST_SETTLE_NS);
    read(&store);
    assert!(!store.memo().is_empty(), "a settled scan keeps its list");
}

#[test]
fn a_failed_revalidate_keeps_the_last_good_memo() {
    let tmp = tempfile::tempdir().expect("tmp");
    let (store, _) = setup(tmp.path());
    let dir = tmp.path().join("items");
    let good = pairs(&[("a", "a"), ("b", "b"), ("c", "c")]);
    read(&store);
    // A file that no longer parses: the re-scan fails midway.
    replace(&dir, "b", "{not json");
    assert_eq!(read(&store), good);
    store.memo().wait_idle();
    let err = store.memo().last_error().expect("error recorded");
    assert!(err.contains("unreadable document"), "{err}");
    assert_eq!(read(&store), good, "no partial list, no dropped doc");
    store.memo().wait_idle();
    // The directory itself unreadable: replaced by a plain file.
    std::fs::rename(&dir, tmp.path().join("items.bak")).expect("move dir");
    std::fs::write(&dir, b"").expect("file in its place");
    assert_eq!(read(&store), good);
    store.memo().wait_idle();
    assert!(store.memo().last_error().is_some(), "error recorded");
    assert_eq!(read(&store), good, "the last good memo still answers");
    store.memo().wait_idle();
}

#[test]
fn a_revalidate_waits_for_a_batch_in_progress() {
    // #13585: the background scan takes the shared read lock, as Python's does.
    let tmp = tempfile::tempdir().expect("tmp");
    let (store, _) = setup(tmp.path());
    let store = store.with_lock_wait(Duration::from_millis(50));
    let dir = tmp.path().join("items");
    read(&store);
    replace(&dir, "b", r#"{"title": "b2"}"#);
    let held = crate::dashboard::store::lock::acquire(tmp.path(), Duration::from_secs(5))
        .expect("writer lock");
    assert_eq!(read(&store)[1].1, "b", "the memo answers");
    store.memo().wait_idle();
    let err = store
        .memo()
        .last_error()
        .expect("the scan waited and gave up");
    assert!(err.contains("held by a writer"), "{err}");
    assert_eq!(read(&store)[1].1, "b", "the memo still answers");
    store.memo().wait_idle();
    drop(held);
    read(&store);
    store.memo().wait_idle();
    assert_eq!(store.memo().last_error(), None);
    assert_eq!(read(&store)[1].1, "b2", "the batch is over: the scan runs");
}

#[test]
fn a_generation_moves_with_the_memo() {
    // #13585: the view memo keys its bodies on this generation.
    let tmp = tempfile::tempdir().expect("tmp");
    let (store, _) = setup(tmp.path());
    let items = PyValue::Str("items".into());
    assert_eq!(
        store.list_generation(&items).expect("stat"),
        None,
        "no memo"
    );
    let (_, first) = store
        .list_docs_shared_gen(&items, None, None, false, None)
        .expect("read");
    let first = first.expect("a settled scan draws a generation");
    assert_eq!(store.list_generation(&items).expect("stat"), Some(first));
    replace(&tmp.path().join("items"), "b", r#"{"title": "b2"}"#);
    assert_eq!(
        store.list_generation(&items).expect("stat"),
        Some(first),
        "the memo answers until its re-scan ends"
    );
    store.memo().wait_idle();
    let second = store.list_generation(&items).expect("stat").expect("memo");
    assert_ne!(second, first, "the re-scan drew a new generation");
    store
        .set_json("items", "d", r#"{"title": "d"}"#)
        .expect("store write");
    assert_eq!(
        store.list_generation(&items).expect("stat"),
        None,
        "invalidated"
    );
}

#[test]
fn a_failed_scan_keeps_no_generation() {
    // Fail-open check (#13585): a failed read never advances the generation.
    let tmp = tempfile::tempdir().expect("tmp");
    let (store, _) = setup(tmp.path());
    let items = PyValue::Str("items".into());
    let dir = tmp.path().join("items");
    write(&dir, "b", "{not json");
    backdate(&dir, 60);
    assert!(
        store
            .list_docs_shared_gen(&items, None, None, false, None)
            .is_err()
    );
    assert_eq!(store.list_generation(&items).expect("stat"), None);
    write(&dir, "b", r#"{"title": "b"}"#);
    backdate(&dir, 60);
    let (_, good) = store
        .list_docs_shared_gen(&items, None, None, false, None)
        .expect("read");
    let good = good.expect("generation");
    replace(&dir, "c", "{not json");
    store.list_generation(&items).expect("stat");
    store.memo().wait_idle();
    assert!(store.memo().last_error().is_some(), "the re-scan failed");
    assert_eq!(
        store.list_generation(&items).expect("stat"),
        Some(good),
        "the last good list keeps its generation"
    );
    store.memo().wait_idle();
}
