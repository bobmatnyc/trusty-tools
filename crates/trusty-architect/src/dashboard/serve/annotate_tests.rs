//! Reader-cost tests for `serve::annotate` (#12717 step 2): counting readers,
//! one per view.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Mutex};
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};

use super::{AnnotateError, Annotator, MessageReader, ReadError, StepReader};
use crate::tasks::track::annotate::{Movement, MovementInputs};
use crate::tasks::track::event_store::EventStore;

/// A 30 s bucket boundary.
const NOW: f64 = 1_795_176_000.0;

/// Records every id it is asked for; `fail` refuses every read.
#[derive(Clone, Default)]
struct Steps {
    seen: Arc<Mutex<Vec<String>>>,
    fail: bool,
}

impl StepReader for Steps {
    fn step_progress(&self, id: &str) -> Result<Option<Value>, ReadError> {
        self.seen.lock().expect("seen").push(id.to_owned());
        if self.fail {
            return Err(ReadError("store offline".into()));
        }
        Ok((id == "t1").then(|| json!({"updated": "2026-11-20T08:00:00Z", "done": 1})))
    }
}

/// Counts scans; answers `reply`, after `delay`, or fails.
#[derive(Clone)]
struct Msgs {
    calls: Arc<AtomicUsize>,
    reply: Result<String, ReadError>,
    delay: Duration,
}

impl Msgs {
    fn new(reply: Result<&str, &str>) -> Self {
        Self {
            calls: Arc::default(),
            reply: reply.map(str::to_owned).map_err(|e| ReadError(e.into())),
            delay: Duration::ZERO,
        }
    }
    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl MessageReader for Msgs {
    fn activity(
        &self,
        _items: &[(String, BTreeSet<String>)],
        _now: f64,
    ) -> Result<String, ReadError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        thread::sleep(self.delay);
        self.reply.clone()
    }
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

fn doc(id: &str, data: Value) -> Value {
    json!({"id": id, "version": 1, "data": data})
}

/// The decisions view, plus a closed task as the history view shows it.
fn decisions_docs() -> String {
    json!([
        doc(
            "d1",
            json!({"kind": "decision", "status": "open", "title": "pick a db"})
        ),
        doc(
            "b1",
            json!({"kind": "blocker", "status": "open", "title": "waiting"})
        ),
        doc(
            "t9",
            json!({"kind": "task", "status": "done", "title": "shipped"})
        ),
    ])
    .to_string()
}

/// The tasks view: two open tasks, one closed task and a note.
fn tasks_docs() -> String {
    json!([
        doc(
            "t1",
            json!({"kind": "task", "status": "open", "title": "a", "il": "il7", "task": "T001"})
        ),
        doc("t2", json!({"kind": "task", "title": "b"})),
        doc(
            "t3",
            json!({"kind": "task", "status": "cancelled", "title": "c"})
        ),
        doc("n1", json!({"kind": "note", "task": "T001", "title": "d"})),
    ])
    .to_string()
}

const ACTIVITY: &str = r#"{"t1": {"n_24h": 1, "n_7d": 2, "tokens_7d": 30, "ids": ["T001", "il7", "t1"], "last_at": "2026-11-20T08:00:00Z"}}"#;

fn parse(text: &str) -> Vec<Value> {
    serde_json::from_str(text).expect("annotated list")
}

#[test]
fn decisions_view_reads_nothing() {
    let tmp = tempfile::tempdir().expect("tmp");
    let (steps, msgs) = (Steps::default(), Msgs::new(Ok(ACTIVITY)));
    let an = Annotator::new(steps.clone(), msgs.clone());
    let out = an
        .annotate_items(&mut movement(tmp.path()), &decisions_docs(), NOW, None)
        .expect("annotate");
    assert!(steps.seen.lock().expect("seen").is_empty(), "no step read");
    assert_eq!(msgs.calls(), 0, "no messages scan without an open task");
    assert_eq!(parse(&out), parse(&decisions_docs()), "list unchanged");
}

#[test]
fn tasks_view_reads_open_steps_only() {
    let tmp = tempfile::tempdir().expect("tmp");
    let (steps, msgs) = (Steps::default(), Msgs::new(Ok(ACTIVITY)));
    let an = Annotator::new(steps.clone(), msgs.clone());
    let out = an
        .annotate_items(&mut movement(tmp.path()), &tasks_docs(), NOW, None)
        .expect("annotate");
    assert_eq!(*steps.seen.lock().expect("seen"), ["t1", "t2"]);
    assert_eq!(msgs.calls(), 1);
    let out = parse(&out);
    let mv = |i: usize| out[i]["data"].get("movement").cloned();
    assert_eq!(mv(0).expect("t1 movement")["messages"]["n_7d"], 2);
    assert!(mv(1).is_some_and(|m| m.get("messages").is_none()));
    assert!(mv(2).is_none() && mv(3).is_none(), "closed task and note");
}

#[test]
fn one_messages_scan_per_bucket() {
    let tmp = tempfile::tempdir().expect("tmp");
    let msgs = Msgs::new(Ok(ACTIVITY));
    let an = Annotator::new(Steps::default(), msgs.clone());
    let mut mv = movement(tmp.path());
    for dt in [0.0, 1.0, 29.5] {
        an.annotate_items(&mut mv, &tasks_docs(), NOW + dt, None)
            .expect("annotate");
    }
    assert_eq!(msgs.calls(), 1, "one scan in one bucket");
    an.annotate_items(&mut mv, &tasks_docs(), NOW + 30.0, None)
        .expect("annotate");
    assert_eq!(msgs.calls(), 2, "the next bucket scans again");
}

#[test]
fn concurrent_calls_share_one_scan() {
    let tmp = tempfile::tempdir().expect("tmp");
    let mut msgs = Msgs::new(Ok(ACTIVITY));
    msgs.delay = Duration::from_millis(100);
    let an = Arc::new(Annotator::new(Steps::default(), msgs.clone()));
    let gate = Arc::new(Barrier::new(3));
    let workers: Vec<_> = (0..3)
        .map(|i| {
            let (an, gate) = (Arc::clone(&an), Arc::clone(&gate));
            let dir = tmp.path().join(format!("w{i}"));
            thread::spawn(move || {
                let mut mv = movement(&dir);
                gate.wait();
                an.annotate_items(&mut mv, &tasks_docs(), NOW, None)
            })
        })
        .collect();
    for w in workers {
        w.join().expect("join").expect("annotate");
    }
    assert_eq!(msgs.calls(), 1, "three polls in one bucket, one scan");
}

#[test]
fn reader_errors_fail_closed() {
    // #12717 Fail-Open Check: the script served the list unannotated on a
    // reader error; the port returns the error.
    let tmp = tempfile::tempdir().expect("tmp");
    let steps = Steps {
        fail: true,
        ..Steps::default()
    };
    let msgs = Msgs::new(Ok(ACTIVITY));
    let an = Annotator::new(steps, msgs.clone());
    let err = an
        .annotate_items(&mut movement(tmp.path()), &tasks_docs(), NOW, None)
        .expect_err("a step read error is an error");
    assert!(matches!(err, AnnotateError::Steps { ref id, .. } if id == "t1"));
    assert_eq!(msgs.calls(), 0);

    let msgs = Msgs::new(Err("database is locked"));
    let an = Annotator::new(Steps::default(), msgs.clone());
    let mut mv = movement(tmp.path());
    for _ in 0..2 {
        let err = an
            .annotate_items(&mut mv, &tasks_docs(), NOW, None)
            .expect_err("a scan error is an error");
        assert_eq!(err.to_string(), "message activity: database is locked");
    }
    assert_eq!(msgs.calls(), 2, "a failed scan is not cached");
}
