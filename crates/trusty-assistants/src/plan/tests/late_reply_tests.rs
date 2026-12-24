//! A turn the daemon finished and the tick did not hear about (#13876).
//!
//! Why: a tick that stops waiting, dies, or loses the daemon must record what
//! the turn really ended as, and must never guess `done`.
//! What: [`FakeDaemon`] keeps real thread files in the home, as the ask
//! daemon does; the post limit runs on Tokio's paused clock.
//! Test: this file IS the test.

use std::sync::atomic::{AtomicUsize, Ordering};

use chrono::{DateTime, TimeDelta, Utc};
use chrono_tz::Tz;
use tokio::sync::Notify;

use super::tick_tests::{FakePoster, daily, home_store, plan, settled_for};
use super::utc;
use crate::ask::threads::{Begin, OpenTurns, TurnState};
use crate::ask::{Origin, ThreadRef, ThreadStore};
use crate::assistants::AssistantHome;
use crate::plan::rule::Rule;
use crate::plan::store::{PlanStore, RunState};
use crate::plan::tick::{
    CANCELLED, NOT_SETTLED, POST_TIMEOUT, Poster, RETRY_AFTER, slot_key, tick_homes,
};

const SLOT: &str = "2027-01-01T09:00:00Z";
const GONE: &str = "the daemon closed the connection";

/// What the thread file holds when the daemon stops working on a turn.
#[derive(Debug, Clone, Copy, PartialEq)]
enum End {
    Done,
    Open,
    Failed,
    /// Finished, but the file is cut short.
    Unreadable,
    /// Finished, but for another text than the one posted.
    OtherText,
}

/// What the client sees of it.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Link {
    /// The reply never arrives; only the client's limit ends the post.
    Silent,
    /// The connection ends without a reply.
    Gone,
}

/// An ask daemon with the real thread files and a counted model.
struct FakeDaemon {
    threads: ThreadStore,
    end: End,
    link: Link,
    posts: AtomicUsize,
    model_runs: AtomicUsize,
    /// Signalled once the turn's end is in its thread file.
    ended: Notify,
}

impl FakeDaemon {
    fn new(home: &AssistantHome, end: End, link: Link) -> Self {
        Self {
            threads: ThreadStore::for_home(home),
            end,
            link,
            posts: AtomicUsize::new(0),
            model_runs: AtomicUsize::new(0),
            ended: Notify::new(),
        }
    }

    /// Posts received, and model runs they cost.
    fn counts(&self) -> (usize, usize) {
        (
            self.posts.load(Ordering::SeqCst),
            self.model_runs.load(Ordering::SeqCst),
        )
    }

    /// Run the turn to `end`; its stored reply when it was done before.
    fn turn(&self, thread: &ThreadRef, text: &str) -> Option<String> {
        let begun = self.threads.begin(thread, text, OpenTurns::RecoverOrphan);
        let open = match begun.expect("begin") {
            Begin::Answered(reply) => return Some(reply),
            Begin::Run(open) => open,
        };
        self.model_runs.fetch_add(1, Ordering::SeqCst);
        match self.end {
            End::Done | End::Unreadable | End::OtherText => open.done("noted").expect("done"),
            End::Failed => open.failed("the model is unavailable").expect("failed"),
            // Dropping it would write `failed`.
            End::Open => std::mem::forget(open),
        }
        let id = crate::ask::threads::thread_id(thread.origin, &thread.key);
        let path = self.threads.path_of(&id);
        let body = std::fs::read_to_string(&path).expect("thread file");
        let body = match self.end {
            End::Unreadable => body[..body.len() / 2].to_string(),
            End::OtherText => body.replace("Summarise the inbox", "Something else"),
            End::Done | End::Open | End::Failed => return None,
        };
        std::fs::write(&path, body).expect("rewrite");
        None
    }
}

#[async_trait::async_trait]
impl Poster for FakeDaemon {
    async fn post(&self, _: &str, text: &str, thread: &ThreadRef) -> Result<String, String> {
        self.posts.fetch_add(1, Ordering::SeqCst);
        if let Some(stored) = self.turn(thread, text) {
            return Ok(stored);
        }
        self.ended.notify_one();
        match self.link {
            Link::Silent => std::future::pending().await,
            Link::Gone => Err(GONE.to_string()),
        }
    }
}

fn key_of(id: &str, slot: DateTime<Utc>) -> ThreadRef {
    ThreadRef {
        origin: Origin::Task,
        key: slot_key(id, slot),
    }
}

async fn last_state(store: &PlanStore, id: &str) -> Option<RunState> {
    let fold = store.fold().await.expect("fold");
    fold.get(id).expect("plan").last_state
}

/// A home with one plan of `rule`, whose tick at `slot` was killed after the
/// daemon ended the turn and before the tick recorded anything.
async fn killed_tick(
    rule: Rule,
    created: &str,
    slot: DateTime<Utc>,
    end: End,
) -> (tempfile::TempDir, Vec<AssistantHome>, PlanStore, String) {
    let (root, homes, store) = home_store();
    let p = store
        .add(plan(rule, Tz::UTC), utc(created))
        .await
        .expect("add");
    let daemon = FakeDaemon::new(&homes[0], end, Link::Silent);
    tokio::select! {
        report = tick_homes(&homes, &daemon, slot) => panic!("the tick ended: {report:?}"),
        () = daemon.ended.notified() => {}
    }
    assert_eq!(daemon.counts(), (1, 1));
    assert_eq!(last_state(&store, &p.id).await, Some(RunState::Running));
    assert!(settled_for(&store, &p.id, slot).is_empty());
    (root, homes, store, p.id)
}

fn replay_at(slot: DateTime<Utc>) -> DateTime<Utc> {
    slot + RETRY_AFTER + TimeDelta::minutes(1)
}

#[tokio::test(start_paused = true)]
async fn a_turn_finished_in_the_daemon_is_settled_done_without_its_reply() {
    for link in [Link::Silent, Link::Gone] {
        let (_root, homes, store) = home_store();
        let p = store
            .add(plan(daily("09:00"), Tz::UTC), utc("2027-01-01T00:00:00Z"))
            .await
            .expect("add");
        let daemon = FakeDaemon::new(&homes[0], End::Done, link);
        let slot = utc(SLOT);
        let began = tokio::time::Instant::now();
        let report = tick_homes(&homes, &daemon, slot).await;
        let took = began.elapsed();
        assert!(
            took <= POST_TIMEOUT + std::time::Duration::from_secs(1),
            "{link:?}: {took:?}"
        );
        assert!(report.errors.is_empty(), "{link:?}: {:?}", report.errors);
        assert_eq!(report.runs.len(), 1, "{link:?}");
        assert_eq!(report.runs[0].state, RunState::Done, "{link:?}");
        assert_eq!(report.runs[0].error, None, "{link:?}");

        let later = tick_homes(&homes, &daemon, replay_at(slot)).await;
        assert!(later.runs.is_empty(), "{link:?}: delivered once");
        assert_eq!(daemon.counts(), (1, 1), "{link:?}: one post, one model run");
        assert_eq!(
            settled_for(&store, &p.id, slot),
            vec![(RunState::Done, None)],
            "{link:?}"
        );
        let thread = daemon.threads.load(&key_of(&p.id, slot)).expect("load");
        let turns = thread.expect("thread").turns;
        assert_eq!(turns.len(), 1, "{link:?}");
        assert_eq!(turns[0].reply.as_deref(), Some("noted"), "{link:?}");
    }
}

/// Fail-open check: only a finished turn with this text is a success.
#[tokio::test(start_paused = true)]
async fn a_turn_without_a_finished_record_is_settled_failed_as_before() {
    for end in [End::Open, End::Failed, End::Unreadable, End::OtherText] {
        for (link, want) in [(Link::Silent, "no reply within 150 s"), (Link::Gone, GONE)] {
            let (_root, homes, store) = home_store();
            let p = store
                .add(plan(daily("09:00"), Tz::UTC), utc("2027-01-01T00:00:00Z"))
                .await
                .expect("add");
            let daemon = FakeDaemon::new(&homes[0], end, link);
            let slot = utc(SLOT);
            let report = tick_homes(&homes, &daemon, slot).await;
            assert_eq!(report.runs.len(), 1, "{end:?} {link:?}");
            let later = tick_homes(&homes, &daemon, replay_at(slot)).await;
            assert!(later.runs.is_empty(), "{end:?} {link:?}: reported once");
            assert_eq!(daemon.counts(), (1, 1), "{end:?} {link:?}");
            assert_eq!(
                settled_for(&store, &p.id, slot),
                vec![(RunState::Failed, Some(want.to_string()))],
                "{end:?} {link:?}"
            );
        }
    }
}

/// The replay after a killed tick, with the daemon back and with it gone.
#[tokio::test(start_paused = true)]
async fn a_tick_killed_before_its_settle_is_recovered_from_the_finished_turn() {
    let slot = utc(SLOT);
    for reachable in [true, false] {
        let (_root, homes, store, id) =
            killed_tick(daily("09:00"), "2027-01-01T00:00:00Z", slot, End::Done).await;
        let daemon = FakeDaemon::new(&homes[0], End::Done, Link::Silent);
        let unreachable = FakePoster {
            fail: true,
            ..FakePoster::default()
        };
        let poster: &dyn Poster = if reachable { &daemon } else { &unreachable };
        let report = tick_homes(&homes, poster, replay_at(slot)).await;
        assert_eq!(report.runs.len(), 1, "reachable={reachable}");
        assert_eq!(
            settled_for(&store, &id, slot),
            vec![(RunState::Done, None)],
            "reachable={reachable}"
        );
        assert_eq!(daemon.counts().1, 0, "no second model run");
        let again = tick_homes(&homes, poster, replay_at(replay_at(slot))).await;
        assert!(again.runs.is_empty(), "reachable={reachable}: once");
    }
}

/// No daemon and no finished turn: the slot ends `failed`, not `running`.
#[tokio::test(start_paused = true)]
async fn a_killed_tick_whose_turn_never_finished_is_settled_failed() {
    let slot = utc(SLOT);
    let (_root, homes, store, id) =
        killed_tick(daily("09:00"), "2027-01-01T00:00:00Z", slot, End::Open).await;
    let unreachable = FakePoster {
        fail: true,
        ..FakePoster::default()
    };
    tick_homes(&homes, &unreachable, replay_at(slot)).await;
    assert_eq!(last_state(&store, &id).await, Some(RunState::Failed));
}

/// A plan paused after its killed tick posts nothing; its slot says what the
/// turn ended as.
#[tokio::test(start_paused = true)]
async fn a_plan_paused_after_a_killed_tick_keeps_its_finished_turn() {
    let slot = utc(SLOT);
    for (end, want) in [
        (End::Done, (RunState::Done, None)),
        (End::Open, (RunState::Failed, Some(CANCELLED.to_string()))),
    ] {
        let (_root, homes, store, id) =
            killed_tick(daily("09:00"), "2027-01-01T00:00:00Z", slot, end).await;
        store
            .pause(&id, slot + TimeDelta::minutes(1))
            .await
            .expect("pause");
        let poster = FakePoster::default();
        tick_homes(&homes, &poster, replay_at(slot)).await;
        assert!(poster.keys().is_empty(), "{end:?}: a paused plan is silent");
        assert_eq!(settled_for(&store, &id, slot), vec![want], "{end:?}");
    }
}

/// The next slot fires before the retry age: a finished turn is no miss.
#[tokio::test(start_paused = true)]
async fn a_finished_turn_is_done_and_no_miss_when_the_next_slot_fires_first() {
    let slot = utc("2027-01-01T09:05:00Z");
    let next = utc("2027-01-01T09:10:00Z");
    for (end, want, misses) in [
        (End::Done, (RunState::Done, None), 0),
        (
            End::Open,
            (RunState::Failed, Some(NOT_SETTLED.to_string())),
            1,
        ),
    ] {
        let every = Rule::Every { secs: 300 };
        let (_root, homes, store, id) = killed_tick(every, "2027-01-01T09:00:00Z", slot, end).await;
        let poster = FakePoster::default();
        tick_homes(&homes, &poster, next).await;
        assert_eq!(poster.keys(), vec![slot_key(&id, next)], "{end:?}");
        assert_eq!(settled_for(&store, &id, slot), vec![want], "{end:?}");
        let fold = store.fold().await.expect("fold");
        assert_eq!(fold.get(&id).expect("plan").misses, misses, "{end:?}");
    }
}

/// Lines as the previous version wrote them. A slot it recorded `failed`
/// stays so, even beside a finished turn, and the file is not rewritten.
#[tokio::test]
async fn a_failed_record_of_the_previous_version_keeps_its_meaning() {
    const ID: &str = "0123456789ab";
    const OLD: &str = concat!(
        r#"{"kind":"created","v":1,"id":"0123456789ab","at":"2027-01-01T00:00:00Z","#,
        r#""assistant":"demo-a","title":"brief","instruction":"Summarise the inbox","#,
        r#""rule":{"kind":"daily","at":"09:00"},"tz":"UTC","next_run":"2027-01-01T09:00:00Z"}"#,
        "\n",
        r#"{"kind":"fired","v":1,"id":"0123456789ab","at":"2027-01-01T09:00:00Z","#,
        r#""slot":"2027-01-01T09:00:00Z","key":"plan_0123456789ab@1798794000","#,
        r#""thread":"thr_0123456789abcdef","next_run":"2027-01-02T09:00:00Z"}"#,
        "\n",
        r#"{"kind":"settled","v":1,"id":"0123456789ab","at":"2027-01-01T09:02:30Z","#,
        r#""slot":"2027-01-01T09:00:00Z","state":"failed","error":"no reply within 150 s"}"#,
        "\n",
    );
    let (_root, homes, store) = home_store();
    std::fs::create_dir_all(store.path().parent().expect("stores")).expect("stores");
    std::fs::write(store.path(), OLD).expect("old store");
    let slot = utc(SLOT);
    let daemon = FakeDaemon::new(&homes[0], End::Done, Link::Silent);
    let text = "Scheduled plan \"brief\" (0123456789ab), run for \
                2027-01-01T09:00:00+00:00.\n\nSummarise the inbox";
    assert_eq!(daemon.turn(&key_of(ID, slot), text), None);

    let poster = FakePoster::default();
    let report = tick_homes(&homes, &poster, replay_at(slot)).await;
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert!(report.runs.is_empty() && poster.keys().is_empty());
    assert_eq!(std::fs::read_to_string(store.path()).expect("store"), OLD);
    let fold = store.fold().await.expect("fold");
    let old = fold.get(ID).expect("plan");
    assert_eq!(old.last_state, Some(RunState::Failed));
    assert_eq!(old.last_error.as_deref(), Some("no reply within 150 s"));
    let thread = daemon.threads.load(&key_of(ID, slot)).expect("load");
    let turn = thread.expect("thread").turns.pop().expect("turn");
    assert_eq!(turn.state, TurnState::Done);
}
