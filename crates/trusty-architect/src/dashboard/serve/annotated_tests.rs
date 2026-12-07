//! `serve::annotated` tests (#12717 step 4): the production `annotate_items`
//! over the real store and `tasks.db` readers, counted.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use super::{AnnotatingViews, StoreSteps};
use crate::FakeClock;
use crate::dashboard::serve::annotate::{Annotator, MessageReader, MsgsDb, ReadError, StepReader};
use crate::dashboard::serve::{
    Attachment, DiskSwr, Exchange, OwnRoute, PaneOutcome, ViewError, Views,
};
use crate::dashboard::store::py::{Options, PyStore};
use crate::tasks::track::annotate::{Movement, MovementInputs};
use crate::tasks::track::event_store::EventStore;

/// A 30 s bucket boundary.
const NOW: f64 = 1_795_176_000.0;

/// The real store reader, recording every id it is asked for.
struct CountedSteps(StoreSteps, Arc<Mutex<Vec<String>>>);

impl StepReader for CountedSteps {
    fn step_progress(&self, id: &str) -> Result<Option<Value>, ReadError> {
        self.1.lock().expect("seen").push(id.to_owned());
        self.0.step_progress(id)
    }
}

/// The real `tasks.db` scan, counted.
struct CountedMsgs(MsgsDb, Arc<Mutex<usize>>);

impl MessageReader for CountedMsgs {
    fn activity(
        &self,
        items: &[(String, BTreeSet<String>)],
        now: f64,
    ) -> Result<String, ReadError> {
        *self.1.lock().expect("calls") += 1;
        self.0.activity(items, now)
    }
}

/// The host's other views: every call fails, so a delegated
/// `annotate_items` would fail the test.
struct Inner;

fn unused<T>() -> Result<T, ViewError> {
    Err(ViewError::Failed("not used by the annotate test".into()))
}

impl Views for Inner {
    fn il(&self) -> Result<String, ViewError> {
        unused()
    }
    fn architect_ctx(&self, _: &Path, _: Option<&str>) -> Result<String, ViewError> {
        unused()
    }
    fn pane(&self, _: &str, _: Option<&str>) -> Result<PaneOutcome, ViewError> {
        unused()
    }
    fn fleet_il(&self, _: &str) -> Result<String, ViewError> {
        unused()
    }
    fn projects(&self, _: &str) -> Result<String, ViewError> {
        unused()
    }
    fn key_names(&self, _: bool) -> Result<String, ViewError> {
        unused()
    }
    fn cli_profiles(&self, _: bool) -> Result<Result<String, String>, ViewError> {
        unused()
    }
    fn build(&self, _: i64) -> Result<String, ViewError> {
        unused()
    }
    fn build_items(&self) -> Result<String, ViewError> {
        unused()
    }
    fn cancel_run(&self, _: &str, _: &str) -> (bool, String) {
        (false, "not used".into())
    }
    fn write_refusal(
        &self,
        _: &str,
        _: &str,
        _: &dyn Fn(&str) -> Option<String>,
    ) -> Option<(u16, String, String)> {
        None
    }
    fn tasks_stream(&self, _: Option<f64>) -> Result<String, ViewError> {
        unused()
    }
    fn tasks(&self, _: i64) -> Result<String, ViewError> {
        unused()
    }
    fn viz(&self, _: &DiskSwr, _: i64) -> Result<String, ViewError> {
        unused()
    }
    fn annotate_items(&self, _: String) -> Result<String, ViewError> {
        unused()
    }
    fn media_rows(&self, _: &[String]) -> Result<String, ViewError> {
        unused()
    }
    fn brief_rows(&self) -> Result<String, ViewError> {
        unused()
    }
    fn resolve_media(&self, _: &str, _: &[String]) -> Option<(PathBuf, String)> {
        None
    }
    fn archive_roots(&self, _: &str, _: &[String]) -> Vec<PathBuf> {
        Vec::new()
    }
    fn archive_media(&self, _: &str) -> Result<String, ViewError> {
        unused()
    }
    fn doc_sync(&self, _: &Path, _: bool) -> Result<Option<String>, ViewError> {
        unused()
    }
    fn attachment(&self, _: &str, _: &str) -> Result<Attachment, ViewError> {
        unused()
    }
    fn attach_max_bytes(&self) -> u64 {
        0
    }
    fn attach_upload(&self, _: &str, _: &str, _: &[u8], _: &str) -> Result<String, ViewError> {
        unused()
    }
    fn check_updates(&self, _: &str) -> Result<String, ViewError> {
        unused()
    }
    fn handle(&self, _: OwnRoute, _: &[String], ex: &mut dyn Exchange) -> io::Result<()> {
        ex.err(404, "not_found", "not used")
    }
}

/// Writes `<store>/<coll>/<id>.json` as the dir format holds it.
fn put(store: &Path, coll: &str, id: &str, text: &str) {
    let dir = store.join(coll);
    std::fs::create_dir_all(&dir).expect("mkdir");
    std::fs::write(dir.join(format!("{id}.json")), text).expect("write doc");
}

/// A dir-format store over `<dir>/store` with synthetic items and steps:
/// open tasks t1 and t5, each with step progress.
fn store(dir: &Path) -> PyStore {
    let root = dir.join("store");
    let task =
        |title: &str| json!({"version": 1, "kind": "task", "status": "open", "title": title});
    put(&root, "items", "t1", &task("synthetic one").to_string());
    put(&root, "items", "t5", &task("synthetic five").to_string());
    let step = json!({"version": 1, "updated": "2026-11-20T08:00:00Z", "done": 1}).to_string();
    put(&root, "step_progress", "t1", &step);
    put(&root, "step_progress", "t5", &step);
    let opts = Options {
        fmt: Some("dir".into()),
        ..Options::default()
    };
    PyStore::new(
        &root.to_string_lossy(),
        opts,
        &|_| None,
        dir,
        dir.join("schemas"),
        Arc::new(FakeClock::new(NOW)),
    )
    .expect("store opens")
}

/// A `Movement` over an empty inbox and no `tasks.db`.
fn movement(dir: &Path) -> Movement {
    let events = EventStore::new(&dir.join("inbox"), Box::new(Vec::new), Box::new(|| NOW));
    let inputs = MovementInputs {
        events_db: dir.join("tasks.db"),
        shares: Box::new(BTreeMap::new),
        names: Box::new(BTreeMap::new),
        on_adjust: None,
    };
    Movement::new(events, inputs, Box::new(|| NOW))
}

type Seen = Arc<Mutex<Vec<String>>>;
type Scans = Arc<Mutex<usize>>;

/// The production views over `dir`, with the real readers counted.
fn views(dir: &Path) -> (AnnotatingViews<CountedSteps, CountedMsgs>, Seen, Scans) {
    let (seen, scans) = (Seen::default(), Scans::default());
    let steps = CountedSteps(StoreSteps(Arc::new(store(dir))), Arc::clone(&seen));
    let msgs = CountedMsgs(MsgsDb(dir.join("tasks.db")), Arc::clone(&scans));
    let v = AnnotatingViews::new(
        Arc::new(Inner),
        Annotator::new(steps, msgs),
        movement(dir),
        dir.join("mpm"),
        Arc::new(FakeClock::new(NOW)),
    );
    (v, seen, scans)
}

fn doc(id: &str, data: Value) -> Value {
    json!({"id": id, "version": 1, "data": data})
}

/// The message of a `ViewError::Failed` (the route's 500); panics otherwise.
fn failed(r: Result<String, ViewError>) -> String {
    match r {
        Err(ViewError::Failed(m)) => m,
        other => panic!("not a 500: {other:?}"),
    }
}

fn parse(text: &str) -> Vec<Value> {
    serde_json::from_str(text).expect("annotated list")
}

#[test]
fn production_views_read_open_steps_only() {
    // #12717: the store holds open tasks t1 and t5; each list is what
    // `/api/items?view=` hands over, and only its open tasks are read.
    let tmp = tempfile::tempdir().expect("tmp");
    let (v, seen, scans) = views(tmp.path());

    let decisions = json!([
        doc(
            "d1",
            json!({"kind": "decision", "status": "open", "title": "pick one"})
        ),
        doc(
            "b1",
            json!({"kind": "blocker", "status": "open", "title": "waiting"})
        ),
    ])
    .to_string();
    let out = v.annotate_items(decisions.clone()).expect("annotate");
    assert!(seen.lock().expect("seen").is_empty(), "no step read");
    assert_eq!(*scans.lock().expect("scans"), 0, "no messages scan");
    assert_eq!(parse(&out), parse(&decisions), "list unchanged");

    let tasks = json!([
        doc(
            "t1",
            json!({"kind": "task", "status": "open", "title": "synthetic one"})
        ),
        doc(
            "t3",
            json!({"kind": "task", "status": "done", "title": "synthetic three"})
        ),
    ])
    .to_string();
    let out = parse(&v.annotate_items(tasks).expect("annotate"));
    assert_eq!(*seen.lock().expect("seen"), ["t1"], "t5 is not in the list");
    assert_eq!(*scans.lock().expect("scans"), 1, "one scan for the list");
    assert!(out[0]["data"].get("movement").is_some(), "t1 movement");
    assert!(out[1]["data"].get("movement").is_none(), "closed task");
}

#[test]
fn production_views_fail_closed_on_a_reader_error() {
    // #12717: an unreadable step doc is the route's 500, not a bare list.
    let tmp = tempfile::tempdir().expect("tmp");
    let (v, _, scans) = views(tmp.path());
    put(
        &tmp.path().join("store"),
        "step_progress",
        "t1",
        "{not json",
    );
    let tasks = json!([doc(
        "t1",
        json!({"kind": "task", "status": "open", "title": "one"})
    )]);
    let m = failed(v.annotate_items(tasks.to_string()));
    assert!(
        m.starts_with("annotate items: step progress for t1:"),
        "{m}"
    );
    assert_eq!(*scans.lock().expect("scans"), 0);

    // A `tasks.db` that is not a database fails the messages scan.
    let tmp = tempfile::tempdir().expect("tmp");
    let (v, _, scans) = views(tmp.path());
    std::fs::write(tmp.path().join("tasks.db"), "not a database").expect("write db");
    let m = failed(v.annotate_items(tasks.to_string()));
    assert!(m.starts_with("annotate items: message activity:"), "{m}");
    assert_eq!(*scans.lock().expect("scans"), 1);
}
