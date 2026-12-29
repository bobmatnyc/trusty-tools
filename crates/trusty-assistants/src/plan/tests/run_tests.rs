//! `ta plan run`'s loop, its wait and its store watch (#12836, #13293).
//! Test: this file IS the test.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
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
use crate::ask::ThreadRef;
use crate::assistants::{AssistantHome, STORES_DIR};
use crate::handoff::notify::NotifyPass;
use crate::plan::rule::{Rule, parse_every};
use crate::plan::run::{RunEnd, SAFETY_CHECK, run_loop, run_loop_guarded, wait_for};
use crate::plan::store::{NewPlan, PlanStore, RunState};
use crate::plan::tick::{Poster, TickReport};
use crate::plan::watch::{
    EventSink, NotifyWatch, Signal, StoreEvents, StoreFilter, StoreWatch, WATCH_FAILED,
};

/// One report the loop handed out: how many runs, and its error lines.
type Seen = (usize, Vec<String>);

/// A watch that arms without a filesystem; it counts arms and disarms,
/// refuses the first `fail_first` arms, and holds the sink of its live arm.
#[derive(Clone, Default)]
pub(super) struct FakeWatch {
    arms: Arc<AtomicUsize>,
    disarms: Arc<AtomicUsize>,
    fail_first: usize,
    live: Arc<Mutex<Option<EventSink>>>,
}

impl FakeWatch {
    fn arms(&self) -> usize {
        self.arms.load(Ordering::SeqCst)
    }

    fn disarms(&self) -> usize {
        self.disarms.load(Ordering::SeqCst)
    }

    /// A store changes: the live watch, if any, wakes the loop.
    fn change(&self) {
        if let Some(sink) = self.live.lock().expect("live").as_ref() {
            sink.wake();
        }
    }

    /// The watch dies without an error event, as a watcher thread that
    /// stops.
    fn die(&self) {
        *self.live.lock().expect("live") = None;
    }
}

impl StoreWatch for FakeWatch {
    fn arm(&mut self, sink: &EventSink) -> Result<(), String> {
        let n = self.arms.fetch_add(1, Ordering::SeqCst);
        if n < self.fail_first {
            Err(format!("fake arm {n} refused"))
        } else {
            *self.live.lock().expect("live") = Some(sink.clone());
            Ok(())
        }
    }

    fn disarm(&mut self) {
        self.disarms.fetch_add(1, Ordering::SeqCst);
        *self.live.lock().expect("live") = None;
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
///
/// #13293: the home has its `stores` directory, as every home made by
/// `AssistantHome::ensure` does. A store written into a directory created in
/// the same instant can beat notify's watch on it; that miss belongs to the
/// safety check, not to a 60 s pickup test.
fn root_with_home() -> (tempfile::TempDir, PathBuf) {
    let root = tempfile::tempdir().expect("root");
    let home = root.path().join("demo-a");
    std::fs::create_dir_all(home.join(STORES_DIR)).expect("home");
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

/// The first report of a loop on a real watch: a refused arm (a host
/// inotify limit, say) is that report's error, so it fails here with the OS
/// error instead of as a missing wake later (#13293).
async fn first_pass_on_a_real_watch(run: &mut Running) {
    let (_, errors) = run.next().await;
    assert!(
        errors.is_empty(),
        "the real watch must arm before the first pass: {errors:?}"
    );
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

// #13293 (Du6): the one periodic timer is never shorter than ten minutes.
#[test]
fn the_safety_check_is_at_least_ten_minutes() {
    assert!(SAFETY_CHECK >= Duration::from_secs(600), "{SAFETY_CHECK:?}");
}

// #13293 AC2/AC4: with nothing due and no store change, the only pass after
// the first is the safety check, once per ten minutes; the old loop re-read
// the stores every 30 s (60 passes in 30 minutes).
#[tokio::test(start_paused = true)]
async fn only_the_safety_check_runs_without_a_change_or_a_due_plan() {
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
    tokio::time::sleep(SAFETY_CHECK - Duration::from_secs(1)).await;
    assert_eq!(
        run.drain(),
        Vec::<Seen>::new(),
        "no pass before the safety check without a change or a due plan"
    );
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(run.drain(), vec![(0, Vec::new())], "one safety check");
    tokio::time::sleep(SAFETY_CHECK * 2).await;
    assert_eq!(
        run.drain().len(),
        2,
        "one safety check per interval over 30 minutes, no busy loop"
    );
    assert_eq!(
        watch.arms(),
        4,
        "armed before the first pass, re-armed at each of three safety checks"
    );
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
        Some(Signal::Wake),
        "a new stores directory"
    );
    assert_eq!(
        filter.classify(&event(folder, &root.join("demo-b"))),
        Some(Signal::Wake),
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

// #13293: a watcher error is reported once, disarms the watch and runs one
// pass at once; the re-arm waits for the next safety check, never a backoff
// timer of its own. A burst of errors is one fault.
#[tokio::test(start_paused = true)]
async fn a_watcher_error_runs_one_pass_and_rearms_at_the_safety_check() {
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
    assert_eq!(watch.disarms(), 1);
    tokio::time::sleep(SAFETY_CHECK - Duration::from_secs(1)).await;
    assert_eq!(run.drain(), Vec::<Seen>::new(), "quiet until the check");
    assert_eq!(watch.arms(), 1, "no re-arm before the safety check");
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(run.drain(), vec![(0, Vec::new())], "the safety check");
    assert_eq!(watch.arms(), 2, "re-armed at the safety check");
    tokio::time::sleep(SAFETY_CHECK).await;
    assert_eq!(run.drain().len(), 1, "one more safety check");
    assert_eq!(watch.arms(), 3, "re-armed at every safety check");
    run.stop().await;
}

// #13293: a watch that cannot be armed is reported, and the arm is retried
// only at each safety check.
#[tokio::test(start_paused = true)]
async fn a_failing_arm_is_retried_only_at_the_safety_check() {
    let root = tempfile::tempdir().expect("root");
    let watch = FakeWatch {
        fail_first: 2,
        ..FakeWatch::default()
    };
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
    tokio::time::sleep(SAFETY_CHECK - Duration::from_secs(1)).await;
    assert_eq!(watch.arms(), 1, "no retry before the safety check");
    tokio::time::sleep(Duration::from_secs(2)).await;
    let seen = run.drain();
    assert_eq!(seen.len(), 2, "a report and the safety pass: {seen:?}");
    assert!(seen[0].1[0].contains(WATCH_FAILED), "{seen:?}");
    assert_eq!(watch.arms(), 2);
    tokio::time::sleep(SAFETY_CHECK).await;
    assert_eq!(run.drain(), vec![(0, Vec::new())], "armed, no report");
    assert_eq!(watch.arms(), 3, "three tries, the third armed");
    run.stop().await;
}

// #13293 (Du6): a plan written with no change event (a missed wake) is still
// posted, by the safety check, within one interval and not before it.
#[tokio::test(start_paused = true)]
async fn a_missed_wake_is_caught_by_the_safety_check() {
    let (root, home) = root_with_home();
    let poster = Arc::new(FakePoster::default());
    let mut run = start(
        root.path(),
        Arc::clone(&poster),
        StoreEvents::new(),
        FakeWatch::default(),
    );
    run.next().await;

    // A daily slot one minute overdue, written with no event: due now, next
    // due a day away.
    PlanStore::at(home.join("stores").join("plans.jsonl"))
        .add(
            NewPlan {
                rule: Rule::Every {
                    secs: parse_every("24h").expect("24h"),
                },
                ..every_minute()
            },
            Utc::now() - chrono::Duration::hours(24) - chrono::Duration::minutes(1),
        )
        .await
        .expect("add");
    tokio::time::sleep(SAFETY_CHECK - Duration::from_secs(1)).await;
    assert!(
        poster.keys().is_empty(),
        "no wake, no timer yet: not posted"
    );
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(
        run.drain(),
        vec![(1_usize, Vec::<String>::new())],
        "the safety check posted the missed plan"
    );
    assert_eq!(poster.keys().len(), 1);
    run.stop().await;
}

// #12836, #13293: the real watcher; the safety check is ten minutes away, so
// only the store-change event can wake the loop for the new plan in 60 s.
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
    first_pass_on_a_real_watch(&mut run).await;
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

// #13293 (critic): a runner started before the assistants root exists
// creates it and watches it, so a home made later and its due plan post
// within 60 s, not at the ten-minute safety check.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_runner_started_on_a_missing_root_picks_up_a_new_home() {
    let parent = tempfile::tempdir().expect("parent");
    let root = parent.path().join("assistants");
    let poster = Arc::new(FakePoster::default());
    let mut run = start(
        &root,
        Arc::clone(&poster),
        StoreEvents::new(),
        NotifyWatch::new(&root),
    );
    first_pass_on_a_real_watch(&mut run).await;
    assert!(root.is_dir(), "the arm created the root");

    // A new home, as `AssistantHome::ensure` makes it; its directory event
    // wakes the loop. notify's inotify backend watches the new directory
    // just after that event, so the plan is written a moment later.
    let home = root.join("demo-a");
    std::fs::create_dir_all(home.join(STORES_DIR)).expect("home");
    std::fs::write(home.join("instructions.md"), "You help.\n").expect("md");
    let woke = tokio::time::timeout(Duration::from_secs(60), run.next()).await;
    assert!(woke.is_ok(), "the new home woke the loop within 60 s");
    tokio::time::sleep(Duration::from_millis(500)).await;
    run.drain();

    PlanStore::at(home.join(STORES_DIR).join("plans.jsonl"))
        .add(every_minute(), Utc::now() - chrono::Duration::minutes(2))
        .await
        .expect("add");
    assert!(
        within(Duration::from_secs(60), || !poster.keys().is_empty()).await,
        "the runner posted the new home's plan within 60 s"
    );
    run.stop().await;
    assert_eq!(poster.keys().len(), 1);
}

// #13293 (critic): a watch that dies with no error event is replaced at the
// next safety check, and a change after that wakes the loop again.
#[tokio::test(start_paused = true)]
async fn a_silently_dead_watch_is_rearmed_at_the_next_safety_check() {
    let root = tempfile::tempdir().expect("root");
    let watch = FakeWatch::default();
    let mut run = start(
        root.path(),
        Arc::new(FakePoster::default()),
        StoreEvents::new(),
        watch.clone(),
    );
    run.next().await;
    let quick = Duration::from_secs(1);

    // The check can fail: a live watch wakes the loop well before the check.
    watch.change();
    assert!(
        tokio::time::timeout(quick, run.next()).await.is_ok(),
        "a live watch wakes the loop"
    );

    watch.die();
    watch.change();
    assert!(
        tokio::time::timeout(quick, run.next()).await.is_err(),
        "a dead watch wakes nothing and reports nothing"
    );
    assert_eq!(watch.arms(), 1);

    tokio::time::sleep(SAFETY_CHECK).await;
    assert_eq!(run.drain(), vec![(0, Vec::new())], "the safety check");
    assert_eq!(watch.arms(), 2, "the safety check re-armed the watch");

    watch.change();
    assert!(
        tokio::time::timeout(quick, run.next()).await.is_ok(),
        "a change wakes the loop through the new watch"
    );
    run.stop().await;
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
    first_pass_on_a_real_watch(&mut run).await;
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

/// A poster that answers until one call, which never returns: post number
/// `hang_post` (from 1), or with none the first hand-off notice pass.
#[derive(Default)]
struct HangingPoster {
    hang_post: Option<usize>,
    posts: AtomicUsize,
    /// Holds a permit once the hanging call has begun.
    hanging: tokio::sync::Notify,
}

#[async_trait::async_trait]
impl Poster for HangingPoster {
    async fn post(
        &self,
        _assistant: &str,
        _text: &str,
        _thread: &ThreadRef,
    ) -> Result<String, String> {
        let number = self.posts.fetch_add(1, Ordering::SeqCst) + 1;
        if self.hang_post == Some(number) {
            self.hanging.notify_one();
            std::future::pending::<()>().await;
        }
        Ok("ok".to_string())
    }

    async fn notify_finished(&self, _home: &AssistantHome) -> NotifyPass {
        if self.hang_post.is_none() {
            self.hanging.notify_one();
            std::future::pending::<()>().await;
        }
        NotifyPass::default()
    }
}

/// Add a due plan to the store of `home`; the store and the plan's id.
async fn add_due(home: &Path, instruction: &str) -> (PlanStore, String) {
    let store = PlanStore::at(home.join(STORES_DIR).join("plans.jsonl"));
    let mut new = every_minute();
    // #13284: two equal creates in one store are one plan.
    new.instruction = instruction.to_string();
    // An hour, so no second slot falls due while the test runs.
    new.rule = Rule::Every {
        secs: parse_every("1h").expect("1h"),
    };
    let created = Utc::now() - chrono::Duration::minutes(61);
    let plan = store.add(new, created).await.expect("add");
    (store, plan.id)
}

/// The last run state of plan `id` in `store`.
async fn last_state(store: &PlanStore, id: &str) -> Option<RunState> {
    let fold = store.fold().await.expect("fold");
    fold.get(id).expect("plan").last_state
}

/// Run the loop, stop it once `poster` hangs, and return the reported runs.
async fn runs_at_stop(root: &Path, poster: &HangingPoster) -> Vec<(String, RunState)> {
    let mut runs = Vec::new();
    let report = |r: &TickReport| {
        assert!(r.errors.is_empty(), "{:?}", r.errors);
        runs.extend(r.runs.iter().map(|run| (run.id.clone(), run.state)));
    };
    let run = run_loop(
        root,
        poster,
        StoreEvents::new(),
        FakeWatch::default(),
        poster.hanging.notified(),
        report,
    );
    tokio::time::timeout(Duration::from_secs(20), run)
        .await
        .expect("the loop stops while the call hangs");
    runs
}

// #14492: the slot is settled before the home's hand-off notices, so a stop
// while they hang must not lose its line.
#[tokio::test]
async fn a_stop_during_the_handoff_notices_keeps_the_line_of_a_settled_plan() {
    let (root, home) = root_with_home();
    let (store, id) = add_due(&home, "brief").await;
    let runs = runs_at_stop(root.path(), &HangingPoster::default()).await;
    assert_eq!(last_state(&store, &id).await, Some(RunState::Done));
    assert_eq!(runs, [(id, RunState::Done)]);
}

// #14492: a post that hangs, for another home or for a second plan of the
// same home, must not lose the line of the plan settled before it; its own
// claim stays `running` and has no line.
#[tokio::test]
async fn a_stop_during_a_later_post_keeps_the_line_of_a_settled_plan() {
    for second_home in ["demo-b", "demo-a"] {
        let (root, home) = root_with_home();
        let other = root.path().join(second_home);
        std::fs::create_dir_all(other.join(STORES_DIR)).expect("home");
        std::fs::write(other.join("instructions.md"), "You help.\n").expect("md");
        let plans = [
            add_due(&home, "first").await,
            add_due(&other, "second").await,
        ];
        let poster = HangingPoster {
            hang_post: Some(2),
            ..HangingPoster::default()
        };
        let runs = runs_at_stop(root.path(), &poster).await;
        let mut done = Vec::new();
        let mut running = 0;
        for (store, id) in &plans {
            match last_state(store, id).await {
                Some(RunState::Done) => done.push((id.clone(), RunState::Done)),
                Some(RunState::Running) => running += 1,
                state => panic!("{second_home}: unexpected state {state:?}"),
            }
        }
        assert_eq!((done.len(), running), (1, 1), "{second_home}");
        assert_eq!(runs, done, "{second_home}");
    }
}

// #14729: a guard that refuses ends the loop before its pass, so
// a due slot is neither claimed nor posted, and the loop returns at once.
#[tokio::test]
async fn a_refusing_guard_ends_the_loop_before_any_claim() {
    let (root, home) = root_with_home();
    let (_store, _id) = add_due(&home, "brief").await;
    let poster = HangingPoster::default();
    let mut asked = 0;
    let run = run_loop_guarded(
        root.path(),
        &poster,
        StoreEvents::new(),
        FakeWatch::default(),
        std::future::pending::<()>(),
        |_| {},
        || {
            asked += 1;
            Some("dev".to_string())
        },
    );
    let end = tokio::time::timeout(Duration::from_secs(5), run)
        .await
        .expect("a refusal returns at once");
    assert_eq!(end, RunEnd::Refused("dev".to_string()));
    assert_eq!(asked, 1, "asked once, before the first pass");
    assert_eq!(poster.posts.load(Ordering::SeqCst), 0, "nothing posted");
    let text = std::fs::read_to_string(home.join(STORES_DIR).join("plans.jsonl")).expect("store");
    assert!(!text.contains("\"fired\""), "no slot claimed: {text}");
}
