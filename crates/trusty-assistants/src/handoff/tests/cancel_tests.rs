//! `ta handoff --cancel` against fakes at the target boundary (#12797).

use std::collections::BTreeMap;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use async_trait::async_trait;
use futures::FutureExt as _;

use super::super::approvals::{ApprovalError, approve, propose};
use super::super::cancel::{
    CancelArgs, CancelOutcome, TargetCanceller, cancel, is_stopped, parse_cancel_args,
};
use super::super::clients::CallError;
use super::super::decline::{DeclineVia, decline};
use super::super::ledger::{Ledger, LedgerRecord};
use super::super::status::{LedgerState, LiveState, StatusQuery, TargetReader, status};
use super::super::{Clients, HandoffArgs, HandoffError, Target, handoff};
use super::{FakeArchitect, FakeTc, FakeTm, TestGate, home};
use crate::assistants::AssistantHome;

/// Where the fake target panics, to stand in for a process crash.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Crash {
    /// Before the cancel reaches the target.
    BeforeCall,
    /// After the target stopped the work, before the caller records it.
    AfterCall,
}

/// One target that reads and cancels. It is running until a cancel reaches
/// it. At each cancel it records whether the ledger then held a
/// `cancel_intent` and a `cancelled` row.
#[derive(Default)]
struct FakeTarget {
    running: Mutex<bool>,
    unreadable: Mutex<Option<String>>,
    fail: Mutex<Option<CallError>>,
    crash: Mutex<Option<Crash>>,
    reads: Mutex<Vec<(Target, String)>>,
    cancels: Mutex<Vec<(Target, String)>>,
    /// The ledger file, and `(intent, cancelled)` seen in it at each cancel.
    ledger: Mutex<Option<PathBuf>>,
    rows_at_call: Mutex<Vec<(bool, bool)>>,
}

impl FakeTarget {
    fn running(ledger: &Path) -> Self {
        let fake = Self::default();
        *fake.running.lock().expect("running") = true;
        *fake.ledger.lock().expect("ledger") = Some(ledger.to_path_buf());
        fake
    }

    fn reads(&self) -> usize {
        self.reads.lock().expect("reads").len()
    }

    fn cancels(&self) -> Vec<(Target, String)> {
        self.cancels.lock().expect("cancels").clone()
    }
}

#[async_trait]
impl TargetReader for FakeTarget {
    async fn read(&self, target: Target, handle: &str) -> Result<LiveState, String> {
        self.reads
            .lock()
            .expect("reads")
            .push((target, handle.to_string()));
        if let Some(reason) = self.unreadable.lock().expect("unreadable").clone() {
            return Err(reason);
        }
        let running = *self.running.lock().expect("running");
        let state = if running { "running" } else { "cancelled" };
        Ok(LiveState {
            state: state.into(),
            finished: Some(!running),
            output: None,
        })
    }
}

#[async_trait]
impl TargetCanceller for FakeTarget {
    async fn cancel(&self, target: Target, handle: &str) -> Result<(), CallError> {
        let crash = *self.crash.lock().expect("crash");
        if crash == Some(Crash::BeforeCall) {
            panic!("injected crash before the cancel call");
        }
        let path = self.ledger.lock().expect("ledger").clone();
        let text = path
            .map(|p| std::fs::read_to_string(p).unwrap_or_default())
            .unwrap_or_default();
        self.rows_at_call.lock().expect("rows").push((
            text.contains(r#""kind":"cancel_intent""#),
            text.contains(r#""kind":"cancelled""#),
        ));
        if let Some(e) = self.fail.lock().expect("fail").take() {
            return Err(e);
        }
        self.cancels
            .lock()
            .expect("cancels")
            .push((target, handle.to_string()));
        *self.running.lock().expect("running") = false;
        if crash == Some(Crash::AfterCall) {
            panic!("injected crash after the cancel call");
        }
        Ok(())
    }
}

/// `home` with a project dir, so proposals and tc dispatches are accepted.
fn with_project(home: &AssistantHome) -> tempfile::TempDir {
    let project = tempfile::tempdir().expect("project");
    let config = format!(
        "id = \"assistant\"\nproject_dir = \"{}\"\n",
        project.path().display()
    );
    std::fs::write(home.config_path(), config).expect("config");
    project
}

fn tc_args(key: &str) -> HandoffArgs {
    HandoffArgs {
        instance: "izzie".into(),
        target: Target::Tc,
        key: Some(key.into()),
        task: "build it".into(),
    }
}

/// Hand `build it` to `tc` under `key`.
async fn dispatch(home: &AssistantHome, tc: &FakeTc, key: &str) -> Result<String, HandoffError> {
    let (tm, architect) = (FakeTm::default(), FakeArchitect::default());
    let clients = Clients {
        tm: &tm,
        tc,
        architect: &architect,
    };
    handoff(home, &tc_args(key), clients)
        .await
        .map(|r| r.handle)
}

/// The kinds of the handoff ledger's rows for `key`, in order.
fn kinds(home: &AssistantHome, key: &str) -> Vec<&'static str> {
    let raw = std::fs::read_to_string(Ledger::path_for(home)).expect("read");
    raw.lines()
        .filter_map(|l| serde_json::from_str::<LedgerRecord>(l).ok())
        .filter_map(|r| match r {
            LedgerRecord::Intent { key: k, .. } if k == key => Some("intent"),
            LedgerRecord::Done { key: k, .. } if k == key => Some("done"),
            LedgerRecord::Resolved { key: k, .. } if k == key => Some("resolved"),
            LedgerRecord::CancelIntent { key: k, .. } if k == key => Some("cancel_intent"),
            LedgerRecord::Cancelled { key: k, .. } if k == key => Some("cancelled"),
            _ => None,
        })
        .collect()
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

/// Why: the CLI shape — exactly `<instance> --cancel <key>`.
/// Test: itself.
#[test]
fn cancel_arguments_parse() {
    let words = |w: &[&str]| w.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    assert_eq!(
        parse_cancel_args(&words(&["izzie", "--cancel", "k1"])).expect("parse"),
        CancelArgs {
            instance: "izzie".into(),
            key: "k1".into(),
        }
    );
    for bad in [
        &["izzie", "--cancel"][..],
        &["izzie", "--cancel", "--to"],
        &["izzie", "--cancel", "k1", "extra"],
        &["izzie", "--status", "k1"],
    ] {
        assert!(
            matches!(parse_cancel_args(&words(bad)), Err(HandoffError::Usage)),
            "{bad:?}"
        );
    }
}

/// Why: a tc `finished` flag decides on its own; tm has none, so its state
/// word does.
/// Test: itself.
#[test]
fn a_stopped_target_reads_as_stopped() {
    let live = |state: &str, finished| LiveState {
        state: state.into(),
        finished,
        output: None,
    };
    assert!(is_stopped(&live("cancelled", Some(true))));
    assert!(!is_stopped(&live("running", Some(false))));
    for state in ["stopped", "errored", "decommissioned", "deleted"] {
        assert!(is_stopped(&live(state, None)), "{state}");
    }
    assert!(!is_stopped(&live("active", None)));
}

/// Why: AC1 — a dispatched key is cancelled with one target call, the
/// `cancel_intent` row is on disk before the call and `cancelled` after it.
/// Test: itself.
#[tokio::test]
async fn cancel_calls_the_target_once_between_two_rows() {
    let (_root, home) = home();
    let _project = with_project(&home);
    let tc = FakeTc::default();
    let handle = dispatch(&home, &tc, "k1").await.expect("dispatch");
    let target = FakeTarget::running(&Ledger::path_for(&home));

    let report = cancel(&home, "k1", &target, &target).await.expect("cancel");
    assert_eq!(report.outcome, CancelOutcome::Cancelled);
    assert_eq!(report.handle.as_deref(), Some(handle.as_str()));
    assert_eq!(target.cancels(), vec![(Target::Tc, handle)]);
    assert_eq!(
        *target.rows_at_call.lock().expect("rows"),
        vec![(true, false)],
        "the intent is on disk at the call, the cancelled row is not"
    );
    assert_eq!(
        kinds(&home, "k1"),
        ["intent", "done", "cancel_intent", "cancelled"]
    );
}

/// Why: AC1 — `cancelled` is terminal: `--status` shows it.
/// Test: itself.
#[tokio::test]
async fn status_shows_a_cancelled_key_as_cancelled() {
    let (_root, home) = home();
    let _project = with_project(&home);
    let tc = FakeTc::default();
    dispatch(&home, &tc, "k1").await.expect("dispatch");
    let target = FakeTarget::running(&Ledger::path_for(&home));
    cancel(&home, "k1", &target, &target).await.expect("cancel");

    let report = status(&home, &StatusQuery::Key("k1".into()), &target)
        .await
        .expect("status");
    assert_eq!(report.ledger, Some(LedgerState::Cancelled));
    let snapshot = Ledger::snapshot(&Ledger::path_for(&home)).expect("snapshot");
    assert!(snapshot.open_delegations().is_empty());
}

/// Why: AC1 — after a cancel, neither `ta handoff` with the key nor
/// `ta approve` of it dispatches or replays; a requested cancel alone is
/// enough.
/// Test: itself.
#[tokio::test]
async fn a_cancelled_key_never_dispatches_or_replays() {
    let (_root, home) = home();
    let _project = with_project(&home);
    let tc = FakeTc::default();
    dispatch(&home, &tc, "k1").await.expect("dispatch");
    let target = FakeTarget::running(&Ledger::path_for(&home));
    cancel(&home, "k1", &target, &target).await.expect("cancel");
    let again = dispatch(&home, &tc, "k1").await;
    assert!(
        matches!(&again, Err(HandoffError::Cancelled { key }) if key == "k1"),
        "{again:?}"
    );

    // An intent alone (a cancel in flight or crashed) refuses as well.
    dispatch(&home, &tc, "k2").await.expect("dispatch k2");
    let mut ledger = Ledger::open(&Ledger::path_for(&home)).await.expect("open");
    ledger
        .append(LedgerRecord::CancelIntent {
            v: 1,
            key: "k2".into(),
            at: "2026-01-01T00:00:00Z".into(),
        })
        .expect("append");
    drop(ledger);
    assert!(matches!(
        dispatch(&home, &tc, "k2").await,
        Err(HandoffError::Cancelled { .. })
    ));

    // An approved proposal, cancelled, is not replayed by a second approve.
    propose(&home, Some(home.path()), Target::Tc, Some("p1"), "build it")
        .await
        .expect("propose");
    let (tm, architect, gate) = (
        FakeTm::default(),
        FakeArchitect::default(),
        TestGate::granted(),
    );
    let clients = || Clients {
        tm: &tm,
        tc: &tc,
        architect: &architect,
    };
    approve(&home, Some(home.path()), "p1", clients(), &gate.gate())
        .await
        .expect("approve");
    let target = FakeTarget::running(&Ledger::path_for(&home));
    cancel(&home, "p1", &target, &target)
        .await
        .expect("cancel p1");
    let replay = approve(&home, Some(home.path()), "p1", clients(), &gate.gate()).await;
    assert!(
        matches!(
            replay,
            Err(ApprovalError::Handoff(HandoffError::Cancelled { .. }))
        ),
        "{replay:?}"
    );
    assert_eq!(gate.asked().len(), 1, "no presence prompt for the refusal");
    assert_eq!(tc.seen().len(), 3, "k1, k2 and p1 dispatched once each");
}

/// Why: AC2 and the Fail-Open Check — an unknown, proposed, declined,
/// failed, already cancelled or already finished key calls no cancel and
/// changes no byte; only the unknown key is an error.
/// Test: itself.
#[tokio::test]
async fn every_refusal_calls_nothing_and_writes_nothing() {
    let (_root, home) = home();
    let target = FakeTarget::running(&Ledger::path_for(&home));
    let unknown = cancel(&home, "nope", &target, &target).await;
    assert!(
        matches!(&unknown, Err(HandoffError::UnknownKey { key }) if key == "nope"),
        "{unknown:?}"
    );
    assert!(!home.stores_dir().exists(), "no ledger is created");

    let _project = with_project(&home);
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
    let tc = FakeTc::default();
    tc.fail_next(CallError::NotSent("refused".into()));
    assert!(dispatch(&home, &tc, "failed").await.is_err());
    dispatch(&home, &tc, "done").await.expect("dispatch done");
    cancel(&home, "done", &target, &target)
        .await
        .expect("cancel done");
    dispatch(&home, &tc, "finished").await.expect("dispatch");
    let reads_before = target.reads();
    let cancels_before = target.cancels().len();

    let before = tree(home.path());
    for key in ["proposed", "declined", "failed", "done"] {
        let report = cancel(&home, key, &target, &target).await.expect(key);
        assert_eq!(report.outcome, CancelOutcome::Refused, "{key}");
        assert!(report.reason.is_some(), "{key}");
    }
    assert_eq!(
        target.reads(),
        reads_before,
        "a ledger refusal reads nothing"
    );
    // The target already stopped the work: refused after one read.
    *target.running.lock().expect("running") = false;
    let finished = cancel(&home, "finished", &target, &target)
        .await
        .expect("finished");
    assert_eq!(finished.outcome, CancelOutcome::Refused);
    assert_eq!(target.cancels().len(), cancels_before);
    assert_eq!(tree(home.path()), before, "no byte changed");
}

/// Why: the exit status of `--cancel` must say whether the work was
/// stopped. `run` exits zero exactly when `ends_cancelled` holds and an
/// error (an unknown key) exits non-zero, so each class is checked here:
/// cancelled now and already cancelled end cancelled; proposed, declined,
/// failed, finished and unknown do not, and call and write nothing.
/// Test: itself.
#[tokio::test]
async fn only_a_key_that_ends_cancelled_exits_zero() {
    let (_root, home) = home();
    let _project = with_project(&home);
    let target = FakeTarget::running(&Ledger::path_for(&home));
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
    let tc = FakeTc::default();
    tc.fail_next(CallError::NotSent("refused".into()));
    assert!(dispatch(&home, &tc, "failed").await.is_err());
    dispatch(&home, &tc, "now").await.expect("dispatch now");
    dispatch(&home, &tc, "finished").await.expect("dispatch");

    let now = cancel(&home, "now", &target, &target).await.expect("now");
    assert_eq!(now.outcome, CancelOutcome::Cancelled);
    assert!(now.ends_cancelled(), "cancelled now exits zero");
    assert_eq!(target.cancels().len(), 1);

    let before = tree(home.path());
    let again = cancel(&home, "now", &target, &target).await.expect("again");
    assert!(again.ends_cancelled(), "already cancelled exits zero");
    assert_eq!(
        again.reason.as_deref(),
        Some("it is already cancelled; nothing was sent")
    );
    assert_eq!(target.cancels().len(), 1, "no second call");

    for key in ["proposed", "declined", "failed"] {
        let report = cancel(&home, key, &target, &target).await.expect(key);
        assert!(!report.ends_cancelled(), "{key} exits non-zero");
    }
    *target.running.lock().expect("running") = false;
    let finished = cancel(&home, "finished", &target, &target)
        .await
        .expect("finished");
    assert!(!finished.ends_cancelled(), "finished exits non-zero");
    let unknown = cancel(&home, "nope", &target, &target).await;
    assert!(
        matches!(unknown, Err(HandoffError::UnknownKey { .. })),
        "an unknown key is an error, so non-zero"
    );
    assert_eq!(target.cancels().len(), 1, "no call for any refusal");
    assert_eq!(tree(home.path()), before, "no byte changed");
}

/// Why: AC3 — a crash after the target stopped the work but before
/// `cancelled` was written leaves `cancel_intent` alone; the rerun reads the
/// target, finds it stopped, writes `cancelled` and calls nothing.
/// Test: itself.
#[tokio::test]
async fn a_crash_after_the_call_reconciles_without_a_second_call() {
    let (_root, home) = home();
    let _project = with_project(&home);
    let tc = FakeTc::default();
    dispatch(&home, &tc, "k1").await.expect("dispatch");
    let target = FakeTarget::running(&Ledger::path_for(&home));
    *target.crash.lock().expect("crash") = Some(Crash::AfterCall);

    let crashed = AssertUnwindSafe(cancel(&home, "k1", &target, &target))
        .catch_unwind()
        .await;
    assert!(crashed.is_err(), "the injected crash unwinds");
    assert_eq!(target.cancels().len(), 1);
    assert_eq!(kinds(&home, "k1"), ["intent", "done", "cancel_intent"]);

    *target.crash.lock().expect("crash") = None;
    let report = cancel(&home, "k1", &target, &target).await.expect("rerun");
    assert_eq!(report.outcome, CancelOutcome::Reconciled);
    assert_eq!(target.cancels().len(), 1, "never cancelled twice");
    assert_eq!(
        kinds(&home, "k1"),
        ["intent", "done", "cancel_intent", "cancelled"]
    );
}

/// Why: AC3 — a crash after `cancel_intent` but before the call leaves the
/// work running; the rerun calls once and writes no second intent.
/// Test: itself.
#[tokio::test]
async fn a_crash_before_the_call_calls_once_on_rerun() {
    let (_root, home) = home();
    let _project = with_project(&home);
    let tc = FakeTc::default();
    dispatch(&home, &tc, "k1").await.expect("dispatch");
    let target = FakeTarget::running(&Ledger::path_for(&home));
    *target.crash.lock().expect("crash") = Some(Crash::BeforeCall);

    let crashed = AssertUnwindSafe(cancel(&home, "k1", &target, &target))
        .catch_unwind()
        .await;
    assert!(crashed.is_err(), "the injected crash unwinds");
    assert!(target.cancels().is_empty());

    *target.crash.lock().expect("crash") = None;
    let report = cancel(&home, "k1", &target, &target).await.expect("rerun");
    assert_eq!(report.outcome, CancelOutcome::Cancelled);
    assert_eq!(target.cancels().len(), 1);
    assert_eq!(
        kinds(&home, "k1"),
        ["intent", "done", "cancel_intent", "cancelled"]
    );
}

/// Why: Fail-Open — a failed cancel call is an error, and `cancelled` is
/// never written for it; the key still reads dispatched.
/// Test: itself.
#[tokio::test]
async fn a_failed_call_leaves_the_intent_without_cancelled() {
    let (_root, home) = home();
    let _project = with_project(&home);
    let tc = FakeTc::default();
    dispatch(&home, &tc, "k1").await.expect("dispatch");
    let target = FakeTarget::running(&Ledger::path_for(&home));
    *target.fail.lock().expect("fail") = Some(CallError::Unknown("timed out".into()));

    let failed = cancel(&home, "k1", &target, &target).await;
    assert!(
        matches!(&failed, Err(HandoffError::CancelFailed { detail, .. }) if detail == "timed out"),
        "{failed:?}"
    );
    assert_eq!(kinds(&home, "k1"), ["intent", "done", "cancel_intent"]);
    let report = status(&home, &StatusQuery::Key("k1".into()), &target)
        .await
        .expect("status");
    assert_eq!(report.ledger, Some(LedgerState::Dispatched));
}

/// Why: Fail-Open — when the target's state cannot be read, nothing is
/// called and nothing is written.
/// Test: itself.
#[tokio::test]
async fn an_unreadable_target_calls_nothing_and_writes_nothing() {
    let (_root, home) = home();
    let _project = with_project(&home);
    let tc = FakeTc::default();
    dispatch(&home, &tc, "k1").await.expect("dispatch");
    let target = FakeTarget::running(&Ledger::path_for(&home));
    *target.unreadable.lock().expect("unreadable") = Some("socket refused".into());
    let before = tree(home.path());

    let out = cancel(&home, "k1", &target, &target).await;
    assert!(
        matches!(&out, Err(HandoffError::CancelUnverified { detail, .. }) if detail == "socket refused"),
        "{out:?}"
    );
    assert!(target.cancels().is_empty());
    assert_eq!(tree(home.path()), before, "no byte changed");
}

/// Why: the fold — `cancel_intent` sets `cancel_requested` once, `cancelled`
/// sets `cancelled`, and a cancelled key is not an open delegation.
/// Test: itself.
#[tokio::test]
async fn cancel_records_fold_into_the_entry() {
    let (_root, home) = home();
    let _project = with_project(&home);
    let tc = FakeTc::default();
    dispatch(&home, &tc, "k1").await.expect("dispatch");
    let mut ledger = Ledger::open(&Ledger::path_for(&home)).await.expect("open");
    for (at, done) in [("t1", false), ("t2", false), ("t3", true)] {
        let (v, key, at) = (1, "k1".to_string(), at.to_string());
        let record = if done {
            LedgerRecord::Cancelled { v, key, at }
        } else {
            LedgerRecord::CancelIntent { v, key, at }
        };
        ledger.append(record).expect("append");
    }
    let entry = ledger.entries().remove("k1").expect("entry");
    assert_eq!(entry.cancel_requested.as_deref(), Some("t1"));
    assert_eq!(entry.cancelled.as_deref(), Some("t3"));
    assert!(entry.cancel_recorded());
    drop(ledger);
    let snapshot = Ledger::snapshot(&Ledger::path_for(&home)).expect("snapshot");
    assert!(snapshot.open_delegations().is_empty());
}
