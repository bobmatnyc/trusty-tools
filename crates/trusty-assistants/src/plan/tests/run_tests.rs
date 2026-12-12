//! `ta plan run`'s loop, its wait and its store watch (#12836, #13293).
//! Test: this file IS the test.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use chrono::Utc;
use chrono_tz::Tz;
use notify::event::{
    AccessKind, AccessMode, CreateKind, DataChange, Flag, MetadataKind, ModifyKind, RemoveKind,
    RenameMode,
};
use notify::{Event, EventKind};

use super::tick_tests::FakePoster;
use super::utc;
use crate::plan::rule::{Rule, parse_every};
use crate::plan::run::{run_loop, wait_for};
use crate::plan::store::{NewPlan, PlanStore};
use crate::plan::tick::{Poster, TickReport};
use crate::plan::watch::{
    EventSink, NEW_DIR_SETTLE, NotifyWatch, Signal, StoreEvents, StoreFilter, StoreWatch,
    WATCH_FAILED,
};

/// One report the loop handed out: how many runs, and its error lines.
type Seen = (usize, Vec<String>);

/// A watch that arms without a filesystem; it counts arms and disarms and
/// refuses the first `fail_first` arms.
#[derive(Clone, Default)]
struct FakeWatch {
    arms: Arc<AtomicUsize>,
    disarms: Arc<AtomicUsize>,
    fail_first: usize,
}

impl FakeWatch {
    fn arms(&self) -> usize {
        self.arms.load(Ordering::SeqCst)
    }

    fn disarms(&self) -> usize {
        self.disarms.load(Ordering::SeqCst)
    }
}

impl StoreWatch for FakeWatch {
    fn arm(&mut self, _sink: &EventSink) -> Result<(), String> {
        let n = self.arms.fetch_add(1, Ordering::SeqCst);
        if n < self.fail_first {
            Err(format!("fake arm {n} refused"))
        } else {
            Ok(())
        }
    }

    fn disarm(&mut self) {
        self.disarms.fetch_add(1, Ordering::SeqCst);
    }
}

/// A spawned `run_loop`, its reports and its stop switch.
struct Running {
    stop: tokio::sync::oneshot::Sender<()>,
    task: tokio::task::JoinHandle<()>,
    reports: tokio::sync::mpsc::UnboundedReceiver<Seen>,
}

impl Running {
    /// Every report already handed out and not yet read.
    fn drain(&mut self) -> Vec<Seen> {
        let mut seen = Vec::new();
        while let Ok(report) = self.reports.try_recv() {
            seen.push(report);
        }
        seen
    }

    /// The next report, failing the test if none comes.
    async fn next(&mut self) -> Seen {
        self.reports
            .recv()
            .await
            .expect("the loop handed out a report")
    }

    async fn stop(self) {
        self.stop.send(()).expect("stop");
        tokio::time::timeout(Duration::from_secs(5), self.task)
            .await
            .expect("the loop returns on shutdown")
            .expect("join");
    }
}

/// Spawn `run_loop` over `root`.
fn start<P, W>(root: &Path, poster: Arc<P>, events: StoreEvents, watch: W) -> Running
where
    P: Poster + 'static,
    W: StoreWatch + Send + 'static,
{
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let (tx, reports) = tokio::sync::mpsc::unbounded_channel::<Seen>();
    let root = root.to_path_buf();
    let task = tokio::spawn(async move {
        let shutdown = async move {
            let _ = stopped.await;
        };
        let report = move |r: &TickReport| {
            let _ = tx.send((r.runs.len(), r.errors.clone()));
        };
        run_loop(&root, poster.as_ref(), events, watch, shutdown, report).await;
    });
    Running {
        stop,
        task,
        reports,
    }
}

/// An assistants root holding the instance `demo-a`, and that home.
fn root_with_home() -> (tempfile::TempDir, PathBuf) {
    let root = tempfile::tempdir().expect("root");
    let home = root.path().join("demo-a");
    std::fs::create_dir_all(&home).expect("home");
    std::fs::write(home.join("instructions.md"), "You help.\n").expect("md");
    (root, home)
}

/// An every-minute plan for `demo-a`.
fn every_minute() -> NewPlan {
    NewPlan {
        assistant: "demo-a".to_string(),
        title: "t".to_string(),
        instruction: "i".to_string(),
        rule: Rule::Every {
            secs: parse_every("1m").expect("1m"),
        },
        tz: Tz::UTC,
        monitor: false,
        origin_thread: None,
    }
}

/// Poll `cond` every 100 ms for up to `limit`.
async fn within(limit: Duration, cond: impl Fn() -> bool) -> bool {
    let deadline = tokio::time::Instant::now() + limit;
    while tokio::time::Instant::now() < deadline {
        if cond() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    cond()
}

// #13293: the 30 s rescan is gone; the wait is only the time to the next due
// plan, floored, and never capped.
#[test]
fn a_due_plan_wait_is_floored_and_never_capped() {
    let now = utc("2027-01-01T00:00:00Z");
    assert_eq!(
        wait_for(utc("2027-01-01T00:00:05Z"), now),
        Duration::from_secs(5)
    );
    assert_eq!(
        wait_for(utc("2027-01-02T00:00:00Z"), now),
        Duration::from_secs(86_400),
        "a plan a day away is a day's sleep, not a rescan"
    );
    assert_eq!(
        wait_for(utc("2026-12-31T00:00:00Z"), now),
        Duration::from_secs(1),
        "an overdue run waits the minimum, never zero"
    );
}

// #13293 AC1/AC4: with nothing due and no store change, the loop runs one
// pass and then nothing; the old loop re-read the stores every 30 s.
#[tokio::test(start_paused = true)]
async fn no_pass_runs_without_a_store_change_or_a_due_plan() {
    let root = tempfile::tempdir().expect("root");
    let watch = FakeWatch::default();
    let mut run = start(
        root.path(),
        Arc::new(FakePoster::default()),
        StoreEvents::new(),
        watch.clone(),
    );
    let first = run.next().await;
    assert_eq!(first, (0, Vec::new()), "the first pass");
    tokio::time::sleep(Duration::from_secs(600)).await;
    assert_eq!(
        run.drain(),
        Vec::<Seen>::new(),
        "no pass in 10 minutes without a change or a due plan"
    );
    assert_eq!(watch.arms(), 1, "armed once, before the first pass");
    run.stop().await;
}

// #13293 AC2: a change event wakes the loop and the due plan posts; without
// the event nothing runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_store_change_from_another_writer_wakes_the_loop() {
    let (root, home) = root_with_home();
    let events = StoreEvents::new();
    let sink = events.sink();
    let poster = Arc::new(FakePoster::default());
    let mut run = start(
        root.path(),
        Arc::clone(&poster),
        events,
        FakeWatch::default(),
    );
    run.next().await;

    // Another writer adds a plan whose first slot is already due.
    PlanStore::at(home.join("stores").join("plans.jsonl"))
        .add(every_minute(), Utc::now() - chrono::Duration::minutes(2))
        .await
        .expect("add");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(poster.keys().is_empty(), "no event, so no pass");

    sink.wake();
    assert!(
        within(Duration::from_secs(5), || !poster.keys().is_empty()).await,
        "the change event woke the loop and the due plan posted"
    );
    run.stop().await;
    assert_eq!(poster.keys().len(), 1);
}

/// `kind` on `path`, as the watcher hands it over.
fn event(kind: EventKind, path: &Path) -> notify::Result<Event> {
    Ok(Event::new(kind).add_path(path.to_path_buf()))
}

// #13293 AC2: only a content change to a `plans.jsonl`, or a new store
// directory, wakes the loop; reads, closes and other files do not.
#[test]
fn an_event_for_another_file_does_not_wake_the_loop() {
    let root = PathBuf::from("/srv/assistants");
    let filter = StoreFilter::new(&root);
    let plans = root.join("demo-a").join("stores").join("plans.jsonl");
    let wakes = [
        EventKind::Create(CreateKind::File),
        EventKind::Remove(RemoveKind::File),
        EventKind::Modify(ModifyKind::Data(DataChange::Any)),
        EventKind::Modify(ModifyKind::Any),
        EventKind::Modify(ModifyKind::Name(RenameMode::To)),
    ];
    for kind in wakes {
        assert_eq!(
            filter.classify(&event(kind, &plans)),
            Some(Signal::Wake),
            "{kind:?}"
        );
    }
    let quiet = [
        EventKind::Access(AccessKind::Close(AccessMode::Write)),
        EventKind::Access(AccessKind::Close(AccessMode::Read)),
        EventKind::Access(AccessKind::Open(AccessMode::Any)),
        EventKind::Modify(ModifyKind::Metadata(MetadataKind::Any)),
        EventKind::Other,
    ];
    for kind in quiet {
        assert_eq!(filter.classify(&event(kind, &plans)), None, "{kind:?}");
    }
    let other = root.join("demo-a").join("stores").join("handoff.jsonl");
    assert_eq!(
        filter.classify(&event(
            EventKind::Modify(ModifyKind::Data(DataChange::Any)),
            &other
        )),
        None,
        "another store file"
    );
    let folder = EventKind::Create(CreateKind::Folder);
    assert_eq!(
        filter.classify(&event(folder, &root.join("demo-a").join("stores"))),
        Some(Signal::NewDir),
        "a new stores directory: its plans.jsonl may predate the watch on it"
    );
    assert_eq!(
        filter.classify(&event(folder, &root.join("demo-b"))),
        Some(Signal::NewDir),
        "a new instance home"
    );
    assert_eq!(
        filter.classify(&event(folder, &root.join("demo-a").join("memory"))),
        None,
        "any other new directory"
    );
}

// #13293: an error, a lost-events notice or the root going away is a fault,
// never a plain wake.
#[test]
fn a_watch_error_or_lost_events_is_a_fault() {
    let root = PathBuf::from("/srv/assistants");
    let filter = StoreFilter::new(&root);
    let error: notify::Result<Event> = Err(notify::Error::generic("boom"));
    assert!(matches!(filter.classify(&error), Some(Signal::Fault(_))));
    let overflow: notify::Result<Event> = Ok(Event::new(EventKind::Other).set_flag(Flag::Rescan));
    assert!(matches!(filter.classify(&overflow), Some(Signal::Fault(_))));
    let gone = event(EventKind::Remove(RemoveKind::Folder), &root);
    assert!(matches!(filter.classify(&gone), Some(Signal::Fault(_))));
}

// #13293 (supervisor): a watcher error re-arms once, runs one catch-up pass,
// and then the loop is quiet again; a burst of errors is one fault.
#[tokio::test(start_paused = true)]
async fn a_watcher_error_rearms_and_runs_one_catch_up_pass() {
    let root = tempfile::tempdir().expect("root");
    let events = StoreEvents::new();
    let sink = events.sink();
    let watch = FakeWatch::default();
    let mut run = start(
        root.path(),
        Arc::new(FakePoster::default()),
        events,
        watch.clone(),
    );
    run.next().await;
    for _ in 0..3 {
        sink.fault("inotify queue overflow");
    }
    let (runs, errors) = run.next().await;
    assert_eq!(runs, 0);
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains(WATCH_FAILED), "{errors:?}");
    assert!(errors[0].contains("inotify queue overflow"), "{errors:?}");
    assert_eq!(run.next().await, (0, Vec::new()), "the catch-up pass");
    assert_eq!(watch.arms(), 2, "armed at start, re-armed once");
    assert_eq!(watch.disarms(), 1);
    tokio::time::sleep(Duration::from_secs(600)).await;
    assert_eq!(run.drain(), Vec::<Seen>::new(), "quiet after the catch-up");
    assert_eq!(watch.arms(), 2, "no re-arm while healthy");
    run.stop().await;
}

// #13293: a watch that cannot be armed is reported once, retried with a
// growing backoff, and one catch-up pass follows the arm that works.
#[tokio::test(start_paused = true)]
async fn a_failing_arm_is_reported_once_and_retried_with_backoff() {
    let root = tempfile::tempdir().expect("root");
    let watch = FakeWatch {
        fail_first: 3,
        ..FakeWatch::default()
    };
    let started = tokio::time::Instant::now();
    let mut run = start(
        root.path(),
        Arc::new(FakePoster::default()),
        StoreEvents::new(),
        watch.clone(),
    );
    let (_, errors) = run.next().await;
    assert!(
        errors.len() == 1 && errors[0].contains(WATCH_FAILED),
        "{errors:?}"
    );
    assert_eq!(run.next().await, (0, Vec::new()), "the first pass");
    assert_eq!(run.next().await, (0, Vec::new()), "the catch-up pass");
    assert_eq!(watch.arms(), 4, "three refused, the fourth armed");
    let waited = started.elapsed();
    assert!(
        waited >= Duration::from_secs(7) && waited < Duration::from_secs(8),
        "retries after 1 s, 2 s and 4 s: {waited:?}"
    );
    tokio::time::sleep(Duration::from_secs(600)).await;
    assert_eq!(run.drain(), Vec::<Seen>::new(), "no further fault report");
    assert_eq!(watch.arms(), 4);
    run.stop().await;
}

// #13293 (supervisor): a plan written in a new home before notify watches
// it sends no event; the one delayed catch-up pass after the directory
// event still posts it. A burst of new directories gives one such pass.
#[tokio::test(start_paused = true)]
async fn a_new_home_gets_one_delayed_catch_up_pass() {
    let (root, _) = root_with_home();
    let events = StoreEvents::new();
    let sink = events.sink();
    let poster = Arc::new(FakePoster::default());
    let mut run = start(
        root.path(),
        Arc::clone(&poster),
        events,
        FakeWatch::default(),
    );
    run.next().await;

    // A new home appears; its directory event wakes the loop.
    let home = root.path().join("demo-b");
    std::fs::create_dir_all(&home).expect("home");
    std::fs::write(home.join("instructions.md"), "You help.\n").expect("md");
    sink.new_dir();
    assert_eq!(run.next().await, (0, Vec::new()), "the wake pass");

    // Its plan lands after the wake pass, with no event of its own. A
    // daily slot one minute overdue: due now, next due a day away.
    PlanStore::at(home.join("stores").join("plans.jsonl"))
        .add(
            NewPlan {
                assistant: "demo-b".to_string(),
                rule: Rule::Every {
                    secs: parse_every("24h").expect("24h"),
                },
                ..every_minute()
            },
            Utc::now() - chrono::Duration::hours(24) - chrono::Duration::minutes(1),
        )
        .await
        .expect("add");
    assert!(poster.keys().is_empty(), "nothing posted before the delay");
    tokio::time::sleep(NEW_DIR_SETTLE + Duration::from_millis(500)).await;
    assert_eq!(
        run.drain(),
        vec![(1_usize, Vec::<String>::new())],
        "exactly one catch-up pass, and it posted the plan"
    );
    assert_eq!(poster.keys().len(), 1);
    tokio::time::sleep(Duration::from_secs(600)).await;
    assert_eq!(run.drain(), Vec::<Seen>::new(), "never periodic");

    // A burst of new directories: any number of wake passes now, one
    // catch-up pass after the delay.
    for _ in 0..3 {
        sink.new_dir();
    }
    run.next().await;
    tokio::time::sleep(NEW_DIR_SETTLE / 2).await;
    run.drain();
    tokio::time::sleep(Duration::from_secs(600)).await;
    assert_eq!(
        run.drain(),
        vec![(0_usize, Vec::<String>::new())],
        "one catch-up pass for the burst"
    );
    run.stop().await;
}

// #12836, #13293: the real watcher, no timer at all: only the store-change
// event can wake the loop for the new plan.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn run_picks_up_a_plan_added_by_another_writer() {
    let (root, home) = root_with_home();
    let poster = Arc::new(FakePoster::default());
    let mut run = start(
        root.path(),
        Arc::clone(&poster),
        StoreEvents::new(),
        NotifyWatch::new(root.path()),
    );
    run.next().await;
    assert!(poster.keys().is_empty());

    // Another writer adds a plan whose first slot is already due.
    PlanStore::at(home.join("stores").join("plans.jsonl"))
        .add(every_minute(), Utc::now() - chrono::Duration::minutes(2))
        .await
        .expect("add");
    assert!(
        within(Duration::from_secs(60), || !poster.keys().is_empty()).await,
        "the runner posted the new plan within 60 s"
    );
    run.stop().await;
    assert_eq!(poster.keys().len(), 1);
}

// #13293: reading the store (the runner's own fold, `ta plan list`) is not
// a change; a write is.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_read_only_fold_of_the_store_wakes_nothing() {
    let (root, home) = root_with_home();
    let store = PlanStore::at(home.join("stores").join("plans.jsonl"));
    let plan = store
        .add(
            NewPlan {
                rule: Rule::Every {
                    secs: parse_every("1h").expect("1h"),
                },
                ..every_minute()
            },
            Utc::now(),
        )
        .await
        .expect("add");
    let mut run = start(
        root.path(),
        Arc::new(FakePoster::default()),
        StoreEvents::new(),
        NotifyWatch::new(root.path()),
    );
    run.next().await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    run.drain();

    for _ in 0..3 {
        store.fold().await.expect("fold");
    }
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(run.drain(), Vec::<Seen>::new(), "a fold is not a change");

    // The check can fail: a write does wake the loop.
    store.pause(&plan.id, Utc::now()).await.expect("pause");
    assert!(
        tokio::time::timeout(Duration::from_secs(5), run.next())
            .await
            .is_ok(),
        "a write wakes the loop"
    );
    run.stop().await;
}

/// A poster whose post never returns, as a model turn that hangs.
#[derive(Default)]
struct BlockingPoster {
    called: std::sync::atomic::AtomicBool,
}

#[async_trait::async_trait]
impl crate::plan::tick::Poster for BlockingPoster {
    async fn post(
        &self,
        _assistant: &str,
        _text: &str,
        _thread: &crate::ask::ThreadRef,
    ) -> Result<String, String> {
        self.called.store(true, std::sync::atomic::Ordering::SeqCst);
        std::future::pending().await
    }
}

/// Critic fix 2: a shutdown during a post ends the loop at once, well under
/// the agent's 30 s `ExitTimeOut`; the claim is left to the retry path.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_during_a_post_returns_at_once() {
    let (root, home) = root_with_home();
    PlanStore::at(home.join("stores").join("plans.jsonl"))
        .add(every_minute(), Utc::now() - chrono::Duration::minutes(2))
        .await
        .expect("add");
    let poster = Arc::new(BlockingPoster::default());
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let runner = {
        let root = root.path().to_path_buf();
        let poster = Arc::clone(&poster);
        tokio::spawn(async move {
            let shutdown = async move {
                let _ = stopped.await;
            };
            let watch = FakeWatch::default();
            run_loop(
                &root,
                poster.as_ref(),
                StoreEvents::new(),
                watch,
                shutdown,
                |_| {},
            )
            .await;
        })
    };
    for _ in 0..50 {
        if poster.called.load(std::sync::atomic::Ordering::SeqCst) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        poster.called.load(std::sync::atomic::Ordering::SeqCst),
        "the post started"
    );
    stop.send(()).expect("stop");
    tokio::time::timeout(Duration::from_secs(2), runner)
        .await
        .expect("the loop returns within 2 s of the shutdown")
        .expect("join");
}
