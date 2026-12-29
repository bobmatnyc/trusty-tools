//! The finished-handoff turn the plan tick posts, against fakes (#12797).
//!
//! The poster stands in for the ask daemon: it writes the instance's real
//! thread file through `ThreadStore::begin`, so a repeated key is answered
//! from the stored reply exactly as the daemon answers it.
//! Test: this file IS the test.

use std::collections::{BTreeMap, HashMap};
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use async_trait::async_trait;
use futures::FutureExt as _;

use super::super::Target;
use super::super::approvals::propose;
use super::super::decline::{DeclineVia, decline};
use super::super::ledger::{Ledger, LedgerRecord, Outcome};
use super::super::notify::{
    FinishPoster, NO_OUTPUT, NotifyPass, TcFinishReader, notify_home, thread_for, turn_text,
};
use super::super::status::{LiveState, TargetReader};
use super::home;
use crate::ask::threads::{Begin, OpenTurns, ThreadRef, ThreadStore};
use crate::ask::{AskOrigin, Origin};
use crate::assistants::{AssistantHome, AssistantInstanceId};

/// A reader that answers per handle and records every read.
#[derive(Default)]
struct FakeReader {
    states: Mutex<HashMap<String, Result<LiveState, String>>>,
    reads: Mutex<Vec<(Target, String)>>,
}

impl FakeReader {
    fn set(&self, handle: &str, state: Result<LiveState, String>) {
        self.states
            .lock()
            .expect("states")
            .insert(handle.to_string(), state);
    }

    fn reads(&self) -> Vec<(Target, String)> {
        self.reads.lock().expect("reads").clone()
    }
}

#[async_trait]
impl TargetReader for FakeReader {
    async fn read(&self, target: Target, handle: &str) -> Result<LiveState, String> {
        self.reads
            .lock()
            .expect("reads")
            .push((target, handle.to_string()));
        self.states
            .lock()
            .expect("states")
            .get(handle)
            .cloned()
            .unwrap_or_else(|| Err(format!("no state for {handle}")))
    }
}

fn finished(output: Option<&str>) -> Result<LiveState, String> {
    Ok(LiveState {
        state: "completed".into(),
        finished: Some(true),
        output: output.map(str::to_string),
    })
}

fn running() -> Result<LiveState, String> {
    Ok(LiveState {
        state: "running".into(),
        finished: Some(false),
        output: None,
    })
}

/// How the next post misbehaves, once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fault {
    /// Panic before the daemon writes anything.
    CrashBefore,
    /// The daemon wrote and answered the turn; panic before the caller
    /// records it.
    CrashAfter,
    /// The daemon is unreachable.
    Fail,
}

/// A poster that writes `home`'s real thread file, as the daemon does.
struct ThreadPoster {
    home: AssistantHome,
    fault: Mutex<Option<Fault>>,
    posts: Mutex<Vec<(String, String, ThreadRef)>>,
}

impl ThreadPoster {
    fn new(home: &AssistantHome) -> Self {
        Self {
            home: home.clone(),
            fault: Mutex::new(None),
            posts: Mutex::new(Vec::new()),
        }
    }

    fn fail_next(&self, fault: Fault) {
        *self.fault.lock().expect("fault") = Some(fault);
    }

    fn posts(&self) -> Vec<(String, String, ThreadRef)> {
        self.posts.lock().expect("posts").clone()
    }
}

#[async_trait]
impl FinishPoster for ThreadPoster {
    async fn post_finished(
        &self,
        assistant: &str,
        text: &str,
        thread: &ThreadRef,
    ) -> Result<String, String> {
        self.posts.lock().expect("posts").push((
            assistant.to_string(),
            text.to_string(),
            thread.clone(),
        ));
        let fault = self.fault.lock().expect("fault").take();
        match fault {
            Some(Fault::CrashBefore) => panic!("injected crash before the post"),
            Some(Fault::Fail) => return Err("the ask daemon is unreachable".into()),
            Some(Fault::CrashAfter) | None => {}
        }
        let store = ThreadStore::for_home(&self.home);
        let reply = match store.begin(thread, text, OpenTurns::Refuse) {
            Ok(Begin::Answered(reply)) => reply,
            Ok(Begin::Run(open)) => {
                open.done("noted").map_err(|e| e.to_string())?;
                "noted".to_string()
            }
            Err(e) => return Err(e.to_string()),
        };
        if fault == Some(Fault::CrashAfter) {
            panic!("injected crash after the post");
        }
        Ok(reply)
    }
}

/// Append `records` to `home`'s handoff ledger.
async fn write(home: &AssistantHome, records: Vec<LedgerRecord>) {
    let mut ledger = Ledger::open(&Ledger::path_for(home)).await.expect("open");
    for record in records {
        ledger.append(record).expect("append");
    }
}

fn intent(key: &str, target: Target) -> LedgerRecord {
    LedgerRecord::Intent {
        v: 1,
        key: key.into(),
        at: "2026-01-01T00:00:00Z".into(),
        target,
        task: "build it".into(),
        managed_session_id: None,
    }
}

fn done(key: &str, result: Outcome) -> LedgerRecord {
    LedgerRecord::Done {
        v: 1,
        key: key.into(),
        // #13619: stamped now; a dispatch past the age limit gets no turn.
        at: super::super::ledger::now(),
        result,
    }
}

fn dispatched(handle: &str) -> Outcome {
    Outcome::Dispatched {
        handle: handle.into(),
        tm_session: None,
    }
}

/// `key` dispatched to `target` as `handle`.
async fn dispatch(home: &AssistantHome, key: &str, target: Target, handle: &str) {
    write(
        home,
        vec![intent(key, target), done(key, dispatched(handle))],
    )
    .await;
}

/// The kinds of the ledger's notify rows for `key`, in order.
fn notify_kinds(home: &AssistantHome, key: &str) -> Vec<&'static str> {
    let raw = std::fs::read_to_string(Ledger::path_for(home)).expect("read");
    raw.lines()
        .filter_map(|l| serde_json::from_str::<LedgerRecord>(l).ok())
        .filter_map(|r| match r {
            LedgerRecord::NotifyIntent { key: k, .. } if k == key => Some("notify_intent"),
            LedgerRecord::Notified { key: k, .. } if k == key => Some("notified"),
            _ => None,
        })
        .collect()
}

/// The turns `key`'s finished thread holds.
fn turns(home: &AssistantHome, key: &str) -> usize {
    ThreadStore::for_home(home)
        .load(&thread_for(key))
        .expect("load")
        .map_or(0, |t| t.turns.len())
}

/// Every file under `dir` with its bytes.
fn tree(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).expect("read dir") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                stack.push(path);
            } else {
                out.insert(path.clone(), std::fs::read(&path).expect("read file"));
            }
        }
    }
    out
}

/// Why: the fold keeps the first `notify_intent` text and the `notified`
/// stamp; neither is cleared.
/// Test: itself.
#[tokio::test]
async fn notify_records_fold_into_the_entry() {
    let (_root, home) = home();
    dispatch(&home, "k1", Target::Tc, "tc-1").await;
    let row = |text: &str| LedgerRecord::NotifyIntent {
        v: 1,
        key: "k1".into(),
        at: "2026-01-01T00:00:02Z".into(),
        text: text.into(),
    };
    write(&home, vec![row("first"), row("second")]).await;
    let entry = Ledger::snapshot(&Ledger::path_for(&home))
        .expect("snapshot")
        .entries()
        .remove("k1")
        .expect("k1");
    assert_eq!(entry.notify_text.as_deref(), Some("first"));
    assert_eq!(entry.notified, None);
    write(
        &home,
        vec![LedgerRecord::Notified {
            v: 1,
            key: "k1".into(),
            at: "2026-01-01T00:00:03Z".into(),
        }],
    )
    .await;
    let entry = Ledger::snapshot(&Ledger::path_for(&home))
        .expect("snapshot")
        .entries()
        .remove("k1")
        .expect("k1");
    assert_eq!(entry.notified.as_deref(), Some("2026-01-01T00:00:03Z"));
    assert_eq!(entry.outcome, dispatched("tc-1"));
}

/// Why: AC1 — a finished tc key gets exactly one turn in the owning
/// instance's thread, carrying the key, the state word and the output; the
/// `notify_intent` row is on disk before the post and `notified` after it.
/// A repeat tick reads nothing, posts nothing and writes nothing.
/// Test: itself.
#[tokio::test]
async fn a_finished_key_posts_one_turn_and_records_it() {
    let (_root, home) = home();
    dispatch(&home, "k1", Target::Tc, "tc-1").await;
    let reader = FakeReader::default();
    reader.set("tc-1", finished(Some("built and tested")));
    let poster = ThreadPoster::new(&home);

    let pass = notify_home(&home, &reader, &poster).await;
    assert!(pass.errors.is_empty(), "{pass:?}");
    assert_eq!(pass.posted.len(), 1, "{pass:?}");
    let posts = poster.posts();
    assert_eq!(posts.len(), 1);
    let (assistant, text, thread) = &posts[0];
    assert_eq!(assistant, "izzie");
    assert_eq!(thread, &thread_for("k1"));
    assert_eq!(thread.origin, Origin::Event);
    for want in ["`k1`", "tc", "State: completed", "built and tested"] {
        assert!(text.contains(want), "missing {want:?} in {text:?}");
    }
    assert_eq!(notify_kinds(&home, "k1"), ["notify_intent", "notified"]);
    assert_eq!(turns(&home, "k1"), 1);

    let before = tree(home.path());
    let again = notify_home(&home, &reader, &poster).await;
    assert_eq!(again, NotifyPass::default());
    assert_eq!(reader.reads().len(), 1, "a notified key is not read again");
    assert_eq!(poster.posts().len(), 1);
    assert_eq!(tree(home.path()), before, "no byte changed");

    let empty = LiveState {
        state: "completed".into(),
        finished: Some(true),
        output: Some("  ".into()),
    };
    assert!(turn_text("k9", Target::Tc, &empty).ends_with(NO_OUTPUT));
}

/// Why: #14124 — a turn posted to `architect` is always refused, so its
/// finished handoffs post nothing and write no row, instead of failing on
/// every tick.
/// Test: itself.
#[tokio::test]
async fn a_relay_only_instance_gets_no_finished_turn() {
    let (_root, izzie) = home();
    let root = izzie.path().parent().expect("root");
    let id = AssistantInstanceId::new("architect").expect("id");
    let home = AssistantHome::under(root, id);
    std::fs::create_dir_all(home.path()).expect("home dir");
    dispatch(&home, "k1", Target::Tc, "tc-1").await;
    let reader = FakeReader::default();
    reader.set("tc-1", finished(Some("built and tested")));
    let poster = ThreadPoster::new(&home);
    let before = tree(home.path());

    let pass = notify_home(&home, &reader, &poster).await;
    assert_eq!(pass, NotifyPass::default());
    assert!(poster.posts().is_empty());
    assert_eq!(tree(home.path()), before, "no byte changed");
}

/// Why: AC2 — an unfinished, cancelled (requested or done), resolved,
/// failed or unknown-outcome key, a tm or Architect key, and a proposed or
/// declined proposal post nothing and change no byte; a home with no
/// handoff ledger gets none.
/// Test: itself.
#[tokio::test]
async fn every_other_key_posts_nothing_and_writes_nothing() {
    let (_root, home) = home();
    let reader = FakeReader::default();
    let poster = ThreadPoster::new(&home);
    assert_eq!(
        notify_home(&home, &reader, &poster).await,
        NotifyPass::default()
    );
    assert!(!home.stores_dir().exists(), "no ledger is created");

    let project = tempfile::tempdir().expect("project");
    let config = format!(
        "id = \"assistant\"\nproject_dir = \"{}\"\n",
        project.path().display()
    );
    std::fs::write(home.config_path(), config).expect("config");
    propose(
        &home,
        Some(home.path()),
        Target::Tc,
        Some("proposed"),
        "plan it",
    )
    .await
    .expect("propose");
    propose(
        &home,
        Some(home.path()),
        Target::Tc,
        Some("declined"),
        "plan it",
    )
    .await
    .expect("propose");
    decline(&home, "declined", DeclineVia::Cli)
        .await
        .expect("decline");
    let at = || "2026-01-01T00:00:02Z".to_string();
    dispatch(&home, "running", Target::Tc, "tc-run").await;
    reader.set("tc-run", running());
    for (key, handle) in [
        ("cancelled", "tc-c"),
        ("cancel-requested", "tc-cr"),
        ("resolved", "tc-r"),
    ] {
        dispatch(&home, key, Target::Tc, handle).await;
        reader.set(handle, finished(Some("done")));
    }
    write(
        &home,
        vec![
            LedgerRecord::CancelIntent {
                v: 1,
                key: "cancelled".into(),
                at: at(),
            },
            LedgerRecord::Cancelled {
                v: 1,
                key: "cancelled".into(),
                at: at(),
            },
            LedgerRecord::CancelIntent {
                v: 1,
                key: "cancel-requested".into(),
                at: at(),
            },
            LedgerRecord::Resolved {
                v: 1,
                key: "resolved".into(),
                at: at(),
                note: None,
            },
            intent("failed", Target::Tc),
            done("failed", Outcome::Failed { error: "no".into() }),
            intent("unknown-outcome", Target::Tc),
        ],
    )
    .await;
    dispatch(&home, "tm-key", Target::Tm, "tm-1").await;
    reader.set("tm-1", finished(Some("done")));
    dispatch(&home, "architect-key", Target::Architect, "arch-1").await;
    reader.set("arch-1", finished(Some("done")));

    let before = tree(home.path());
    let pass = notify_home(&home, &reader, &poster).await;
    assert_eq!(pass, NotifyPass::default());
    assert!(poster.posts().is_empty());
    assert_eq!(
        reader.reads(),
        vec![(Target::Tc, "tc-run".to_string())],
        "only the dispatched, live tc key is read"
    );
    assert_eq!(tree(home.path()), before, "no byte changed");
}

/// Why: AC1 — a crash after the daemon took the turn but before `notified`
/// was written; the next tick finds the done turn in the thread file,
/// writes `notified` and posts nothing.
/// Test: itself.
#[tokio::test]
async fn a_crash_after_the_post_never_posts_a_second_turn() {
    let (_root, home) = home();
    dispatch(&home, "k1", Target::Tc, "tc-1").await;
    let reader = FakeReader::default();
    reader.set("tc-1", finished(Some("built")));
    let poster = ThreadPoster::new(&home);
    poster.fail_next(Fault::CrashAfter);

    let crashed = AssertUnwindSafe(notify_home(&home, &reader, &poster))
        .catch_unwind()
        .await;
    assert!(crashed.is_err(), "the injected crash unwinds");
    assert_eq!(notify_kinds(&home, "k1"), ["notify_intent"]);
    assert_eq!(turns(&home, "k1"), 1);

    // The target's output changed since; the recorded text is what counts.
    reader.set("tc-1", finished(Some("something else")));
    let pass = notify_home(&home, &reader, &poster).await;
    assert!(pass.errors.is_empty(), "{pass:?}");
    assert_eq!(pass.posted.len(), 1, "{pass:?}");
    assert_eq!(poster.posts().len(), 1, "never posted twice");
    assert_eq!(reader.reads().len(), 1, "the reconcile reads no target");
    assert_eq!(notify_kinds(&home, "k1"), ["notify_intent", "notified"]);
    assert_eq!(turns(&home, "k1"), 1);
}

/// Why: AC1 — a crash after `notify_intent` but before the post; the next
/// tick posts the recorded text once and writes no second intent.
/// Test: itself.
#[tokio::test]
async fn a_crash_before_the_post_posts_once_on_the_next_tick() {
    let (_root, home) = home();
    dispatch(&home, "k1", Target::Tc, "tc-1").await;
    let reader = FakeReader::default();
    reader.set("tc-1", finished(Some("built")));
    let poster = ThreadPoster::new(&home);
    poster.fail_next(Fault::CrashBefore);

    let crashed = AssertUnwindSafe(notify_home(&home, &reader, &poster))
        .catch_unwind()
        .await;
    assert!(crashed.is_err(), "the injected crash unwinds");
    assert_eq!(notify_kinds(&home, "k1"), ["notify_intent"]);
    assert_eq!(turns(&home, "k1"), 0);

    let pass = notify_home(&home, &reader, &poster).await;
    assert_eq!(pass.posted.len(), 1, "{pass:?}");
    let posts = poster.posts();
    assert_eq!(posts.len(), 2, "the crashed attempt and the one post");
    assert_eq!(posts[0].1, posts[1].1, "the recorded text is posted");
    assert_eq!(notify_kinds(&home, "k1"), ["notify_intent", "notified"]);
    assert_eq!(turns(&home, "k1"), 1);
}

/// Why: Fail-Open — a target whose state cannot be read gets no post and no
/// write; the next tick reads it again.
/// Test: itself.
#[tokio::test]
async fn an_unreadable_target_posts_nothing_and_writes_nothing() {
    let (_root, home) = home();
    dispatch(&home, "k1", Target::Tc, "tc-1").await;
    let reader = FakeReader::default();
    reader.set("tc-1", Err("tcode session.status: dial failed".into()));
    let poster = ThreadPoster::new(&home);

    let before = tree(home.path());
    let pass = notify_home(&home, &reader, &poster).await;
    assert_eq!(pass, NotifyPass::default());
    assert!(poster.posts().is_empty());
    assert_eq!(tree(home.path()), before, "no byte changed");

    reader.set("tc-1", finished(None));
    let pass = notify_home(&home, &reader, &poster).await;
    assert_eq!(pass.posted.len(), 1, "{pass:?}");
    assert_eq!(reader.reads().len(), 2, "read again on the next tick");
}

/// Why: Fail-Open — a failed post is reported, leaves `notify_intent`
/// without `notified`, and the next tick posts the recorded text once.
/// Test: itself.
#[tokio::test]
async fn a_failed_post_leaves_the_intent_without_notified() {
    let (_root, home) = home();
    dispatch(&home, "k1", Target::Tc, "tc-1").await;
    let reader = FakeReader::default();
    reader.set("tc-1", finished(Some("built")));
    let poster = ThreadPoster::new(&home);
    poster.fail_next(Fault::Fail);

    let pass = notify_home(&home, &reader, &poster).await;
    assert!(pass.posted.is_empty(), "{pass:?}");
    assert_eq!(pass.errors.len(), 1, "{pass:?}");
    assert!(pass.errors[0].contains("not posted"), "{pass:?}");
    assert_eq!(notify_kinds(&home, "k1"), ["notify_intent"]);
    assert_eq!(turns(&home, "k1"), 0);

    let pass = notify_home(&home, &reader, &poster).await;
    assert_eq!(pass.posted.len(), 1, "{pass:?}");
    assert_eq!(notify_kinds(&home, "k1"), ["notify_intent", "notified"]);
    assert_eq!(turns(&home, "k1"), 1);
    assert_eq!(reader.reads().len(), 1, "the retry reads no target");
}

/// Why: AC3 — the finished turn's origin is not an owner channel, gets the
/// read-only tool scope in any thread, and keeps its wire spelling.
/// Test: itself.
#[test]
fn a_finished_turn_origin_grants_no_owner_scope() {
    use crate::ask::tools::{ToolScope, scope_for, scope_for_turn};
    let origin = Some(AskOrigin::HandoffFinished);
    assert!(!AskOrigin::is_owner_channel(origin));
    assert_eq!(scope_for(origin), ToolScope::ReadOnly);
    for thread in [None, Some(Origin::Event), Some(Origin::Task)] {
        assert_eq!(
            scope_for_turn(origin, thread),
            ToolScope::ReadOnly,
            "{thread:?}"
        );
    }
    let izzie = AssistantInstanceId::new("izzie").expect("id");
    let thread = thread_for("k1");
    let turn = crate::ask::turn_for(&izzie, Some(&thread), None, "yes", origin);
    assert!(turn.from_engine() && !turn.owner_channel(), "{turn:?}");
    assert_eq!(
        serde_json::to_string(&AskOrigin::HandoffFinished).expect("json"),
        "\"handoff_finished\""
    );
    let parsed: crate::ask::daemon::AskRequest =
        serde_json::from_str(r#"{"protocol":1,"question":"q","origin":"handoff_finished"}"#)
            .expect("parse");
    assert_eq!(parsed.origin, origin);
}

/// Why: AC4 — the tick path has no send route and no credential: the plan
/// poster holds only its daemon launcher and the finish reader, the reader
/// holds only a socket path, and neither file names a dispatch, cancel,
/// send or credential path outside comments.
/// Test: itself.
#[test]
fn the_tick_path_holds_no_send_route_and_no_credential() {
    let notify = include_str!("../notify.rs");
    let tick = include_str!("../../plan/tick.rs");
    let fields = |source: &str, head: &str| -> Vec<String> {
        let body = source.split_once(head).expect(head).1;
        let body = body.split_once("\n}").expect("struct end").0;
        body.lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with("//"))
            .map(str::to_string)
            .collect()
    };
    assert_eq!(
        fields(tick, "pub struct DaemonPoster {"),
        [
            "launcher: crate::ask::daemon::DaemonLauncher,",
            "finish: TcFinishReader,"
        ]
    );
    assert_eq!(
        fields(notify, "pub struct TcFinishReader {"),
        ["socket: Result<PathBuf, String>,"]
    );
    const FORBIDDEN: &[&str] = &[
        "StdioTm",
        "UdsTc",
        "TmClient",
        "TcClient",
        "TargetCanceller",
        "LiveTargets",
        "ArchitectClient",
        "session_new",
        "session_send",
        "session_stop",
        "session.cancel",
        "task.run",
        "task_run",
        "handoff_with_proof",
        "approve",
        "slack",
        "Slack",
        "keychain",
        "Keychain",
        "credential",
        "secret",
        "token",
        "Token",
        "API_KEY",
    ];
    for (file, source) in [("handoff/notify.rs", notify), ("plan/tick.rs", tick)] {
        for line in source.lines().filter(|l| !l.trim_start().starts_with("//")) {
            for word in FORBIDDEN {
                assert!(!line.contains(word), "{file}: `{word}` in {line:?}");
            }
        }
    }
}

/// Why: AC4 — the runner's reader reads tc only; tm and the Architect are
/// refused without a call, and an unreachable tcode is an error, never a
/// finish.
/// Test: itself.
#[tokio::test]
async fn the_runner_reader_reads_tc_only() {
    let dir = tempfile::tempdir().expect("dir");
    let reader = TcFinishReader::at(dir.path().join("absent.sock"));
    for target in [Target::Tm, Target::Architect] {
        let read = reader.read(target, "h").await;
        assert!(
            matches!(&read, Err(e) if e.contains("no per-task end")),
            "{target:?}: {read:?}"
        );
    }
    let tc = reader.read(Target::Tc, "tc-1").await;
    assert!(
        matches!(&tc, Err(e) if e.contains("session.status")),
        "{tc:?}"
    );
}

/// A plan poster whose finished pass runs over the fakes.
struct TickPoster {
    reader: FakeReader,
    poster: ThreadPoster,
}

#[async_trait]
impl crate::plan::tick::Poster for TickPoster {
    async fn post(&self, _: &str, _: &str, _: &ThreadRef) -> Result<String, String> {
        Err("no plan is due in this test".into())
    }

    async fn notify_finished(&self, home: &AssistantHome) -> NotifyPass {
        notify_home(home, &self.reader, &self.poster).await
    }
}

/// Why: AC1 — the plan tick runs the finished pass for each home after its
/// plan slots and reports the posted turn; a home with no plans still gets
/// it.
/// Test: itself.
#[tokio::test]
async fn the_tick_posts_a_finished_handoff_after_the_plan_slots() {
    let (_root, home) = home();
    dispatch(&home, "k1", Target::Tc, "tc-1").await;
    let tick = TickPoster {
        reader: FakeReader::default(),
        poster: ThreadPoster::new(&home),
    };
    tick.reader.set("tc-1", finished(Some("built")));

    let homes = [home.clone()];
    let report = crate::plan::tick::tick_homes(&homes, &tick, chrono::Utc::now()).await;
    assert!(report.runs.is_empty() && report.errors.is_empty());
    assert_eq!(report.handoffs.len(), 1, "{report:?}");
    assert!(report.handoff_errors.is_empty(), "{report:?}");
    assert_eq!(turns(&home, "k1"), 1);

    let again = crate::plan::tick::tick_homes(&homes, &tick, chrono::Utc::now()).await;
    assert!(again.handoffs.is_empty(), "{again:?}");
    assert_eq!(tick.poster.posts().len(), 1);
}

/// `key` dispatched to tc as `handle`, its `done` row stamped `at`.
async fn dispatch_at(home: &AssistantHome, key: &str, handle: &str, at: String) {
    let row = LedgerRecord::Done {
        v: 1,
        key: key.into(),
        at,
        result: dispatched(handle),
    };
    write(home, vec![intent(key, Target::Tc), row]).await;
}

/// RFC 3339 time `hours` and `minutes` before now.
fn ago(hours: i64, minutes: i64) -> String {
    let at =
        chrono::Utc::now() - chrono::Duration::hours(hours) - chrono::Duration::minutes(minutes);
    at.to_rfc3339()
}

/// The reason `key`'s finished turn was skipped: its `notify_intent` text
/// after the `skipped: ` marker, read from the raw line.
fn skipped_reason(home: &AssistantHome, key: &str) -> Option<String> {
    let raw = std::fs::read_to_string(Ledger::path_for(home)).expect("read");
    raw.lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .find(|v| v["kind"] == "notify_intent" && v["key"] == key)
        .and_then(|v| {
            v["text"]
                .as_str()?
                .strip_prefix("skipped: ")
                .map(str::to_string)
        })
}

/// Why: #13619 — the first tick after an install posted a model turn for a
/// handoff that finished days earlier. A key dispatched more than 24 h
/// before the tick gets no turn and no target read; it is recorded as
/// notified, with the reason in its `notify_intent` row, and a later tick
/// reads and writes nothing.
/// Test: itself.
#[tokio::test]
async fn a_key_dispatched_before_the_age_limit_gets_no_turn() {
    let (_root, home) = home();
    dispatch_at(&home, "old", "tc-old", ago(24, 1)).await;
    let reader = FakeReader::default();
    reader.set("tc-old", finished(Some("built days ago")));
    let poster = ThreadPoster::new(&home);

    let pass = notify_home(&home, &reader, &poster).await;
    assert!(poster.posts().is_empty(), "no model turn: {pass:?}");
    assert!(pass.posted.is_empty() && pass.errors.is_empty(), "{pass:?}");
    assert!(reader.reads().is_empty(), "the target is not read");
    assert_eq!(turns(&home, "old"), 0);
    assert_eq!(notify_kinds(&home, "old"), ["notify_intent", "notified"]);
    let reason = skipped_reason(&home, "old").expect("the skip records its reason");
    assert!(reason.contains("24 h"), "{reason}");

    let before = tree(home.path());
    let again = notify_home(&home, &reader, &poster).await;
    assert_eq!(again, NotifyPass::default());
    assert_eq!(tree(home.path()), before, "no byte changed");
    assert!(poster.posts().is_empty());
}

/// Why: #13619 — the other side of the limit: a key dispatched just inside
/// it, still running at one tick and finished at the next, gets exactly one
/// turn and no skip reason.
/// Test: itself.
#[tokio::test]
async fn a_key_dispatched_inside_the_age_limit_gets_exactly_one_turn() {
    let (_root, home) = home();
    dispatch_at(&home, "recent", "tc-recent", ago(23, 59)).await;
    let reader = FakeReader::default();
    reader.set("tc-recent", running());
    let poster = ThreadPoster::new(&home);

    let pass = notify_home(&home, &reader, &poster).await;
    assert_eq!(pass, NotifyPass::default());
    assert!(notify_kinds(&home, "recent").is_empty(), "nothing written");

    reader.set("tc-recent", finished(Some("built")));
    let pass = notify_home(&home, &reader, &poster).await;
    assert_eq!(pass.posted.len(), 1, "{pass:?}");
    assert_eq!(notify_kinds(&home, "recent"), ["notify_intent", "notified"]);
    assert_eq!(skipped_reason(&home, "recent"), None);

    let again = notify_home(&home, &reader, &poster).await;
    assert_eq!(again, NotifyPass::default());
    assert_eq!(poster.posts().len(), 1, "exactly one turn");
    assert_eq!(turns(&home, "recent"), 1);
}

/// Why: #13619, no fail-open — a dispatch stamp that does not parse never
/// causes a turn; the key is recorded as notified with the reason.
/// Test: itself.
#[tokio::test]
async fn an_unreadable_dispatch_time_gets_no_turn() {
    let (_root, home) = home();
    dispatch_at(&home, "bad", "tc-bad", "not a time".into()).await;
    let reader = FakeReader::default();
    reader.set("tc-bad", finished(Some("built")));
    let poster = ThreadPoster::new(&home);

    let pass = notify_home(&home, &reader, &poster).await;
    assert!(poster.posts().is_empty(), "no model turn: {pass:?}");
    assert!(reader.reads().is_empty(), "the target is not read");
    assert_eq!(notify_kinds(&home, "bad"), ["notify_intent", "notified"]);
    let reason = skipped_reason(&home, "bad").expect("the skip records its reason");
    assert!(reason.contains("not a time"), "{reason}");
}

/// Why: #13619 — a crash between the skip's `notify_intent` and its
/// `notified` row: the next tick records `notified` and posts nothing, as
/// for a crash after a real post.
/// Test: itself.
#[tokio::test]
async fn a_skip_interrupted_before_notified_never_posts() {
    let (_root, home) = home();
    dispatch_at(&home, "old", "tc-old", ago(48, 0)).await;
    let skip = LedgerRecord::NotifyIntent {
        v: 1,
        key: "old".into(),
        at: super::super::ledger::now(),
        text: "skipped: dispatched more than 24 h before this tick".into(),
    };
    write(&home, vec![skip]).await;
    let reader = FakeReader::default();
    reader.set("tc-old", finished(Some("built")));
    let poster = ThreadPoster::new(&home);

    let pass = notify_home(&home, &reader, &poster).await;
    assert!(poster.posts().is_empty(), "no model turn: {pass:?}");
    assert!(pass.errors.is_empty(), "{pass:?}");
    assert!(reader.reads().is_empty(), "the target is not read");
    assert_eq!(notify_kinds(&home, "old"), ["notify_intent", "notified"]);
    assert_eq!(turns(&home, "old"), 0);
}
