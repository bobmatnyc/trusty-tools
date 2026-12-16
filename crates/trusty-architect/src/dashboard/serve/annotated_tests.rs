//! `serve::annotated` tests (#12717 step 4): the production `annotate_items`
//! over the real store and `tasks.db` readers, counted.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

use super::{
    AnnotatingViews, Refresher, StoreSteps, load_ledger, panic_hook, refresh_pass, transcript_base,
    tree_problem,
};
use crate::FakeClock;
use crate::dashboard::serve::annotate::{Annotator, MessageReader, MsgsDb, ReadError, StepReader};
use crate::dashboard::serve::{
    Attachment, DiskSwr, Exchange, OwnRoute, PaneOutcome, ViewError, Views,
};
use crate::dashboard::store::py::{Options, PyStore};
use crate::tasks::track::annotate::{Movement, MovementInputs};
use crate::tasks::track::event_store::EventStore;
use crate::tasks::track::token_ledger::TokenLedger;

/// A 30 s bucket boundary.
const NOW: f64 = 1_795_176_000.0;
/// T01's real stamp in a built `tasks.db`, ten minutes before `NOW`.
const STAMP_A: i64 = 1_795_175_400;
/// The stamp moved to one minute before `NOW`.
const STAMP_B: i64 = 1_795_175_940;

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

type Seen = Arc<Mutex<Vec<String>>>;
type Scans = Arc<Mutex<usize>>;
/// `Movement::annotate` entries: each one reads its event store's clock.
type Entries = Arc<AtomicUsize>;
type Counted = AnnotatingViews<CountedSteps, CountedMsgs>;

/// A `Movement` over an empty inbox and `<dir>/tasks.db` (absent unless the
/// test builds it), counting its entries.
fn movement(dir: &Path) -> (Movement, Entries) {
    let entries = Entries::default();
    let tick = Arc::clone(&entries);
    let clock = move || {
        tick.fetch_add(1, Ordering::SeqCst);
        NOW
    };
    let events = EventStore::new(&dir.join("inbox"), Box::new(Vec::new), Box::new(clock));
    let inputs = MovementInputs {
        events_db: dir.join("tasks.db"),
        shares: Box::new(BTreeMap::new),
        names: Box::new(BTreeMap::new),
        on_adjust: None,
    };
    (Movement::new(events, inputs, Box::new(|| NOW)), entries)
}

/// The production views over `dir`, with the real readers and the
/// movement's entries counted.
fn counted_views(dir: &Path) -> (Counted, Seen, Scans, Entries) {
    let (seen, scans) = (Seen::default(), Scans::default());
    let steps = CountedSteps(StoreSteps(Arc::new(store(dir))), Arc::clone(&seen));
    let msgs = CountedMsgs(MsgsDb(dir.join("tasks.db")), Arc::clone(&scans));
    let (mv, entries) = movement(dir);
    let v = AnnotatingViews::new(
        Arc::new(Inner),
        Annotator::new(steps, msgs),
        mv,
        dir.join("mpm"),
        Arc::new(FakeClock::new(NOW)),
    );
    (v, seen, scans, entries)
}

/// The production views over `dir`, with the real readers counted.
fn views(dir: &Path) -> (Counted, Seen, Scans) {
    let (v, seen, scans, _) = counted_views(dir);
    (v, seen, scans)
}

/// Runs `sql` on `<dir>/tasks.db` with the host `sqlite3`, which the readers
/// under test spawn too.
fn run_sql(dir: &Path, sql: &str) {
    let status = std::process::Command::new("sqlite3")
        .arg(dir.join("tasks.db"))
        .arg(sql)
        .status()
        .expect("sqlite3 runs");
    assert!(status.success(), "fixture SQL: {sql}");
}

/// A synthetic `tasks.db`: the `events` columns `last_real_stamps` reads,
/// with one real stamp of T01 at `stamp`, and an empty `msgs` table.
fn tasks_db(dir: &Path, stamp: i64) {
    run_sql(
        dir,
        &format!(
            "CREATE TABLE events (eid INTEGER PRIMARY KEY, ts REAL NOT NULL, kind TEXT NOT NULL, \
             real INTEGER NOT NULL, task TEXT, src TEXT NOT NULL); \
             CREATE TABLE msgs (task_id TEXT, col TEXT, ts REAL, out_tokens INTEGER); \
             INSERT INTO events (ts, kind, real, task, src) VALUES ({stamp}, 'commit', 1, 'T01', 'stamp');"
        ),
    );
}

/// Moves T01's stamp to `stamp` and puts `tasks.db`'s mtime back, so its
/// `(mtime, size)` (all the movement key sees of it) is unchanged: only a
/// fresh `tasks.db` read can show the new stamp.
fn restamp_unseen(dir: &Path, stamp: i64) {
    let db = dir.join("tasks.db");
    let sig = |p: &Path| {
        let m = std::fs::metadata(p).expect("db metadata");
        (m.len(), m.modified().expect("mtime"))
    };
    let before = sig(&db);
    run_sql(
        dir,
        &format!("UPDATE events SET ts = {stamp} WHERE task = 'T01';"),
    );
    std::fs::File::options()
        .write(true)
        .open(&db)
        .expect("open db")
        .set_modified(before.1)
        .expect("mtime restored");
    assert_eq!(sig(&db), before, "tasks.db signature unchanged");
}

/// Moves `tasks.db`'s mtime one second on: the movement key changes.
fn touch(dir: &Path) {
    let f = std::fs::File::options()
        .write(true)
        .open(dir.join("tasks.db"))
        .expect("open db");
    let at = f
        .metadata()
        .expect("db metadata")
        .modified()
        .expect("mtime");
    f.set_modified(at + Duration::from_secs(1))
        .expect("mtime moved");
}

/// The tasks view's list: open T01 (a dash id, so its stamp counts).
fn tasks_view() -> String {
    json!([doc(
        "T01",
        json!({"kind": "task", "status": "open", "title": "synthetic"})
    )])
    .to_string()
}

/// The decisions view's list: no task at all.
fn decisions_view() -> String {
    json!([doc(
        "d1",
        json!({"kind": "decision", "status": "open", "title": "pick one"})
    )])
    .to_string()
}

/// T01's `movement.stamp_at` in one tasks-view answer.
fn stamp_at(v: &Counted) -> Value {
    let out = parse(&v.annotate_items(tasks_view()).expect("annotate"));
    out[0]["data"]["movement"]["stamp_at"].clone()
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

#[test]
fn production_decisions_view_never_enters_movement() {
    // #12717: a real `tasks.db` with a stamp and a `msgs` table is present;
    // a list with no open task reads no step doc, scans no messages and
    // never enters `Movement::annotate`, whose first entry reads the stamps.
    let tmp = tempfile::tempdir().expect("tmp");
    tasks_db(tmp.path(), STAMP_A);
    let (v, seen, scans, entries) = counted_views(tmp.path());
    let history = json!([doc(
        "T02",
        json!({"kind": "task", "status": "done", "title": "closed"})
    )])
    .to_string();
    for list in [decisions_view(), history] {
        let out = v.annotate_items(list.clone()).expect("annotate");
        assert_eq!(parse(&out), parse(&list), "list unchanged");
    }
    assert!(seen.lock().expect("seen").is_empty(), "no step read");
    assert_eq!(*scans.lock().expect("scans"), 0, "no messages scan");
    assert_eq!(entries.load(Ordering::SeqCst), 0, "no stamp read");

    // The same views read both for the tasks view: every count can move.
    assert!(stamp_at(&v).is_string(), "T01's stamp was read");
    assert!(entries.load(Ordering::SeqCst) > 0, "movement entered");
    assert_eq!(*scans.lock().expect("scans"), 1, "one messages scan");
}

#[test]
fn decisions_poll_adds_no_tasks_db_read() {
    // #12717: T01's stamp moves from A to B with `tasks.db`'s signature
    // kept, so a tasks-view answer showing B is a fresh `tasks.db` read.
    let run = |decisions_between: bool| {
        let tmp = tempfile::tempdir().expect("tmp");
        tasks_db(tmp.path(), STAMP_A);
        let (v, _, scans, _) = counted_views(tmp.path());
        let first = stamp_at(&v);
        restamp_unseen(tmp.path(), STAMP_B);
        if decisions_between {
            v.annotate_items(decisions_view()).expect("decisions");
        }
        let second = stamp_at(&v);
        touch(tmp.path());
        let third = stamp_at(&v);
        let scans = *scans.lock().expect("scans");
        (first, second, third, scans)
    };
    let back_to_back = run(false);
    assert!(
        back_to_back.0.is_string(),
        "the first call read T01's stamp"
    );
    assert_eq!(back_to_back.1, back_to_back.0, "no read on the second call");
    // The probe can fail: a changed signature is a fresh read that sees B.
    assert_ne!(back_to_back.2, back_to_back.0, "a fresh read shows B");
    assert_eq!(
        run(true),
        back_to_back,
        "a decisions poll between adds no read"
    );
}

/// #13508: a ledger over `<dir>/transcripts` (created, so it lists),
/// refreshed once at `NOW`.
fn ledger(dir: &Path) -> super::SharedLedger {
    let base = dir.join("transcripts");
    std::fs::create_dir_all(&base).expect("transcripts");
    let mut led = TokenLedger::new(&base, None, Box::new(|| NOW));
    led.refresh(None);
    Arc::new(Mutex::new(led))
}

/// `movement.tokens` of the open task t1 (aliased to `zz-T01`).
fn tokens_of(v: &Counted) -> Value {
    let list = json!([doc(
        "t1",
        json!({"kind": "task", "status": "open", "title": "synthetic one", "il": "zz-T01"})
    )]);
    let out = parse(&v.annotate_items(list.to_string()).expect("annotate"));
    let movement = out[0]["data"]["movement"].clone();
    assert!(movement.is_object(), "t1 carries a movement: {out:?}");
    movement
        .get("tokens")
        .cloned()
        .expect("movement.tokens key")
}

#[test]
fn no_ledger_keeps_tokens_null() {
    // #13508: the Python server with no ledger (`token_base` None) emits null.
    let tmp = tempfile::tempdir().expect("tmp");
    let (v, _, _) = views(tmp.path());
    assert_eq!(tokens_of(&v), Value::Null);
}

#[test]
fn a_ledger_without_task_rows_gives_the_zeroed_block() {
    // #13508: a ledger with no rows for the task: the oracle's zeroed block.
    let tmp = tempfile::tempdir().expect("tmp");
    let (v, _, _) = views(tmp.path());
    let v = v.with_tokens(Some(ledger(tmp.path())));
    let want = json!({
        "spent": 0, "budget": 10_000_000, "pct": 0, "in": 0, "out": 0, "cc": 0,
        "read": 0, "turns": 0, "seed": "default", "checkpoint": null,
        "scope": "task", "adjustments": 0, "unattr_pct": null, "closed": false,
    });
    assert_eq!(tokens_of(&v), want);
}

#[test]
fn ledger_rows_populate_the_tokens_block() {
    // #13508: one main transcript: a `Task: zz-T01` prompt, then one
    // assistant turn with usage, both inside the ledger's horizon.
    let tmp = tempfile::tempdir().expect("tmp");
    let proj = tmp.path().join("transcripts").join("proj");
    std::fs::create_dir_all(&proj).expect("project dir");
    let prompt = json!({"type": "user", "timestamp": "2026-11-20T11:50:00Z",
                        "message": {"content": "Task: zz-T01"}});
    let turn = json!({"type": "assistant", "timestamp": "2026-11-20T11:55:00Z",
                      "message": {"id": "m1", "usage": {"input_tokens": 10, "output_tokens": 5}}});
    std::fs::write(proj.join("sess1.jsonl"), format!("{prompt}\n{turn}\n")).expect("transcript");
    let (v, _, _) = views(tmp.path());
    let v = v.with_tokens(Some(ledger(tmp.path())));
    let t = tokens_of(&v);
    assert_eq!(
        (&t["in"], &t["out"], &t["turns"], &t["scope"]),
        (&json!(10), &json!(5), &json!(1), &json!("task")),
        "{t}"
    );
}

#[test]
fn tree_problem_tells_missing_from_unreadable() {
    // #13508: Fail-Open Check. A missing tree is an empty one (Python's
    // `discover` answers [] on OSError), so no warning; a tree that cannot
    // be listed gets the warn line naming the path.
    let tmp = tempfile::tempdir().expect("tmp");
    assert_eq!(tree_problem(tmp.path()), None, "a listing tree");
    assert_eq!(
        tree_problem(&tmp.path().join("absent")),
        None,
        "a missing tree"
    );
    let file = tmp.path().join("not-a-dir");
    std::fs::write(&file, "x").expect("file");
    let line = tree_problem(&file).expect("a file does not list");
    assert!(line.contains(&file.display().to_string()), "{line}");
}

#[test]
fn a_missing_tree_gives_the_zeroed_block_and_is_picked_up_later() {
    // #13508: Python builds the ledger whenever `token_base` is set
    // (dashboard-serve.py:1433), its `discover` answers [] for a missing
    // tree (task_tokens.py:134-137) and `refresh` rediscovers while the list
    // is empty (task_tokens.py:296), so the block is zeroed at first and the
    // tree is read once it appears.
    let tmp = tempfile::tempdir().expect("tmp");
    let base = tmp.path().join("transcripts");
    let b = base.to_string_lossy().into_owned();
    let env = move |k: &str| (k == "TRANSCRIPT_BASE").then(|| b.clone());
    let (led, at) = load_ledger(&env, Arc::new(FakeClock::new(NOW))).expect("a ledger");
    assert_eq!(at, base);
    assert_eq!(
        refresh_pass(&led, &base),
        Ok(false),
        "a missing tree is a good pass"
    );
    let (v, _, _) = views(tmp.path());
    let v = v.with_tokens(Some(Arc::clone(&led)));
    assert_eq!(tokens_of(&v)["turns"], json!(0), "the zeroed block");
    assert!(tokens_of(&v).is_object());

    let proj = base.join("proj");
    std::fs::create_dir_all(&proj).expect("the tree appears");
    let prompt = json!({"type": "user", "timestamp": "2026-11-20T11:50:00Z",
                        "message": {"content": "Task: zz-T01"}});
    let turn = json!({"type": "assistant", "timestamp": "2026-11-20T11:55:00Z",
                      "message": {"id": "m1", "usage": {"input_tokens": 3, "output_tokens": 2}}});
    std::fs::write(proj.join("sess1.jsonl"), line(&prompt) + &line(&turn)).expect("transcript");
    assert_eq!(refresh_pass(&led, &base), Ok(false), "the next pass");
    assert_eq!(turns(&led), 1, "the new tree was read");
    // `movement` caches by the ledger generation, which the read moved.
    assert_eq!(tokens_of(&v)["turns"], json!(1));
}

#[test]
fn transcript_base_follows_the_env_then_home() {
    // #13508: `task_tokens.TRANSCRIPT_BASE`: the env value, else the
    // claude-config projects dir under the config dir (HOME by default).
    let env = |k: &str| (k == "TRANSCRIPT_BASE").then(|| "/tmp/tb".to_owned());
    assert_eq!(transcript_base(&env), Ok(Some(PathBuf::from("/tmp/tb"))));
    let tmp = tempfile::tempdir().expect("tmp");
    let home = tmp.path().to_string_lossy().into_owned();
    let env = move |k: &str| (k == "HOME").then(|| home.clone());
    let want = tmp
        .path()
        .join(".trusty-tools/trusty-mpm/claude-config/projects");
    assert_eq!(transcript_base(&env), Ok(Some(want)));
    assert_eq!(
        transcript_base(&|_: &str| -> Option<String> { None }),
        Ok(None)
    );
}

/// #13508: one transcript line of session `sess1` as JSON text.
fn line(v: &Value) -> String {
    format!("{v}\n")
}

/// The turns the ledger holds for `zz-T01`.
fn turns(led: &super::SharedLedger) -> i64 {
    let led = led
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    led.task_rows("zz-T01")
        .iter()
        .map(|(_, _, c)| c.get(5).copied().unwrap_or(0))
        .sum()
}

/// Polls `cond` every 10 ms for up to 2 s.
fn eventually(what: &str, cond: impl Fn() -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while !cond() {
        assert!(std::time::Instant::now() < deadline, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn refresher_survives_a_bad_pass_and_recovers() {
    // #13508 rung 5: the transcript tree turns unreadable while the thread
    // runs (a file where the directory was). The pass reports the warn line
    // naming the path, keeps the rows, and the thread keeps running; once
    // the tree is back, the next pass reads the new turn.
    let tmp = tempfile::tempdir().expect("tmp");
    let base = tmp.path().join("transcripts");
    let proj = base.join("proj");
    std::fs::create_dir_all(&proj).expect("project dir");
    let file = proj.join("sess1.jsonl");
    let turn = |id: &str, ts: &str| {
        json!({"type": "assistant", "timestamp": ts,
               "message": {"id": id, "usage": {"input_tokens": 1, "output_tokens": 1}}})
    };
    let prompt = json!({"type": "user", "timestamp": "2026-11-20T11:50:00Z",
                        "message": {"content": "Task: zz-T01"}});
    let first = line(&prompt) + &line(&turn("m1", "2026-11-20T11:55:00Z"));
    std::fs::write(&file, first).expect("transcript");
    let led = TokenLedger::new(&base, None, Box::new(|| NOW));
    let led: super::SharedLedger = Arc::new(Mutex::new(led));
    let pause = Duration::from_millis(20);
    let r = Refresher::spawn_every(&led, base.clone(), pause).expect("thread starts");
    eventually("the first pass reads one turn", || turns(&led) == 1);

    let moved = tmp.path().join("moved");
    std::fs::rename(&base, &moved).expect("move the tree away");
    std::fs::write(&base, "not a directory").expect("a file in its place");
    let warn = refresh_pass(&led, &base).expect_err("an unreadable tree is a bad pass");
    assert!(warn.contains(&base.display().to_string()), "{warn}");
    std::thread::sleep(pause * 10);
    assert!(r.is_running(), "a bad pass does not end the thread");
    assert_eq!(turns(&led), 1, "a bad pass keeps the rows");

    std::fs::remove_file(&base).expect("drop the file");
    std::fs::rename(&moved, &base).expect("restore the tree");
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(&file)
        .expect("open transcript");
    std::io::Write::write_all(&mut f, line(&turn("m2", "2026-11-20T11:56:00Z")).as_bytes())
        .expect("append a turn");
    drop(f);
    eventually("the next good pass reads the new turn", || turns(&led) == 2);
    assert!(r.is_running());
    drop(r);
    assert_eq!(
        Arc::strong_count(&led),
        1,
        "the stopped thread let go of the ledger"
    );
}

#[test]
fn refresher_survives_a_panicking_pass() {
    // #13508: the first pass panics (the test hook, under the ledger lock,
    // so the lock is poisoned too); the thread logs it and the next pass
    // reads the transcript, as `_token_loop` survives any exception.
    let tmp = tempfile::tempdir().expect("tmp");
    let base = tmp.path().join("transcripts");
    let proj = base.join("proj");
    std::fs::create_dir_all(&proj).expect("project dir");
    let prompt = json!({"type": "user", "timestamp": "2026-11-20T11:50:00Z",
                        "message": {"content": "Task: zz-T01"}});
    let turn = json!({"type": "assistant", "timestamp": "2026-11-20T11:55:00Z",
                      "message": {"id": "m1", "usage": {"input_tokens": 1, "output_tokens": 1}}});
    std::fs::write(proj.join("sess1.jsonl"), line(&prompt) + &line(&turn)).expect("transcript");
    let led: super::SharedLedger =
        Arc::new(Mutex::new(TokenLedger::new(&base, None, Box::new(|| NOW))));
    panic_hook::arm(&base);
    let r = Refresher::spawn_every(&led, base.clone(), Duration::from_millis(20))
        .expect("thread starts");
    eventually("the next pass after the panic reads the turn", || {
        turns(&led) == 1
    });
    assert!(!panic_hook::armed(&base), "the panic fired");
    assert!(r.is_running(), "the panic did not end the thread");
    drop(r);
    assert_eq!(
        Arc::strong_count(&led),
        1,
        "the stopped thread let go of the ledger"
    );
}
