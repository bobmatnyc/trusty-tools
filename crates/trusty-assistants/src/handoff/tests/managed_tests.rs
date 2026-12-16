//! #13648: a tc handoff stores a managed session id in its intent row before
//! it dispatches, sends it as `managed_session_id`, and a replay reads tcode
//! by it before it would run again.

use serde_json::Value;

use super::super::{
    CallError, Clients, HandoffArgs, HandoffError, HandoffReport, Ledger, LedgerEntry, Outcome,
    Target, handoff,
};
use super::{FakeArchitect, FakeTc, FakeTm, home, project_home};
use crate::assistants::AssistantHome;

const TASK: &str = "build it";

async fn run(home: &AssistantHome, tc: &FakeTc, key: &str) -> Result<HandoffReport, HandoffError> {
    let (tm, architect) = (FakeTm::default(), FakeArchitect::default());
    let args = HandoffArgs {
        instance: "izzie".into(),
        target: Target::Tc,
        key: Some(key.into()),
        task: TASK.into(),
    };
    let clients = Clients {
        tm: &tm,
        tc,
        architect: &architect,
    };
    handoff(home, &args, clients).await
}

async fn entry(home: &AssistantHome, key: &str) -> LedgerEntry {
    Ledger::open(&Ledger::path_for(home))
        .await
        .expect("ledger")
        .entries()
        .remove(key)
        .expect("key")
}

/// The `managed_session_id` of every intent row for `key`, in file order.
fn intent_ids(home: &AssistantHome, key: &str) -> Vec<Option<String>> {
    let text = std::fs::read_to_string(Ledger::path_for(home)).unwrap_or_default();
    text.lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|v| v["kind"] == "intent" && v["key"] == key)
        .map(|v| v["managed_session_id"].as_str().map(str::to_string))
        .collect()
}

fn echoing() -> FakeTc {
    FakeTc {
        echo: true,
        ..FakeTc::default()
    }
}

/// Why: #13648 A — the managed id is on disk in the intent row before
/// `task.run` is called, `task.run` carries it, and it is the handle.
/// Test: itself.
#[tokio::test]
async fn a_tc_handoff_stores_its_managed_id_before_dispatch_and_uses_it_as_the_handle() {
    let (_root, home) = home();
    let tc = FakeTc {
        peek: Some(Ledger::path_for(&home)),
        ..echoing()
    };
    let report = run(&home, &tc, "k1").await.expect("dispatched");
    let id = entry(&home, "k1")
        .await
        .managed_session_id
        .expect("a managed id");
    uuid::Uuid::parse_str(&id).expect("a UUID");
    assert_eq!(tc.log(), vec![format!("run:{id}")]);
    let peeked = tc.peeked.lock().expect("peeked").clone();
    assert!(
        peeked[0].contains(&format!("\"managed_session_id\":\"{id}\"")),
        "the intent row was not on disk before task.run: {peeked:?}"
    );
    assert_eq!(report.handle, id);
    assert!(matches!(
        entry(&home, "k1").await.outcome,
        Outcome::Dispatched { handle, .. } if handle == id
    ));
}

/// Why: #13648 B — tcode took the run but its reply was lost. A replay of
/// the same key reads tcode by the stored id first, finds the session, and
/// records it without a second `task.run`. The read needs a `project_dir`.
/// Test: itself.
#[tokio::test]
async fn a_replay_after_a_lost_reply_reads_first_and_runs_once() {
    let (_root, _project, home) = project_home();
    let tc = echoing();
    tc.fail_next(CallError::Unknown("tcode task.run: reply lost".into()));
    let lost = run(&home, &tc, "k1").await.expect_err("reply lost");
    assert!(
        matches!(lost, HandoffError::OutcomeUnknown { .. }),
        "{lost}"
    );
    let id = entry(&home, "k1")
        .await
        .managed_session_id
        .expect("a managed id");

    let replay = run(&home, &tc, "k1").await.expect("reconciled");
    assert_eq!(
        (replay.handle.as_str(), replay.replayed),
        (id.as_str(), true)
    );
    let again = run(&home, &tc, "k1").await.expect("replayed");
    assert!(again.replayed);
    assert_eq!(tc.log(), vec![format!("run:{id}"), format!("lookup:{id}")]);
    assert_eq!(intent_ids(&home, "k1"), vec![Some(id)]);
}

/// Why: #13648 C — tcode refuses the managed id while trusty-memory is
/// down. The handoff reports not dispatched, keeps the same id for the
/// retry, and never runs without it.
/// Test: itself.
#[tokio::test]
async fn memory_down_refuses_keeps_the_id_and_never_runs_unmanaged() {
    let (_root, home) = home();
    let tc = echoing();
    let refusal = "not dispatched: tcode task.run refused because trusty-memory is unavailable";
    tc.fail_next(CallError::NotSent(refusal.into()));
    let err = run(&home, &tc, "k1").await.expect_err("refused");
    assert!(
        matches!(&err, HandoffError::Failed { detail, .. } if detail == refusal),
        "{err}"
    );
    let id = entry(&home, "k1")
        .await
        .managed_session_id
        .expect("a managed id");

    let read = "not dispatched: tcode session.status refused because trusty-memory is unavailable";
    tc.lookup_fail
        .lock()
        .expect("fail")
        .push_back(CallError::NotSent(read.into()));
    let err = run(&home, &tc, "k1").await.expect_err("still down");
    assert!(
        matches!(&err, HandoffError::Failed { detail, .. } if detail == read),
        "{err}"
    );

    let report = run(&home, &tc, "k1").await.expect("memory is back");
    assert_eq!(
        (report.handle.as_str(), report.replayed),
        (id.as_str(), false)
    );
    let (run_id, lookup) = (format!("run:{id}"), format!("lookup:{id}"));
    assert_eq!(
        tc.log(),
        vec![run_id.clone(), lookup.clone(), lookup, run_id]
    );
    assert!(
        intent_ids(&home, "k1")
            .iter()
            .all(|i| i.as_deref() == Some(id.as_str()))
    );
}

/// Why: #13648 D — a key whose rows predate the managed id keeps today's
/// path: an open intent is refused as outcome_unknown, and a failed one is
/// retried without a managed id and without a read first.
/// Test: itself.
#[tokio::test]
async fn an_old_row_without_a_managed_id_keeps_todays_path() {
    let (_root, home) = home();
    let path = Ledger::path_for(&home);
    std::fs::create_dir_all(path.parent().expect("stores")).expect("stores dir");
    let old = [
        r#"{"kind":"intent","v":1,"key":"open","at":"2026-12-01T00:00:00Z","target":"tc","task":"build it"}"#,
        r#"{"kind":"intent","v":1,"key":"failed","at":"2026-12-01T00:00:00Z","target":"tc","task":"build it"}"#,
        r#"{"kind":"done","v":1,"key":"failed","at":"2026-12-01T00:00:01Z","result":{"outcome":"failed","error":"no daemon"}}"#,
    ];
    std::fs::write(&path, format!("{}\n", old.join("\n"))).expect("old ledger");
    let tc = echoing();

    let err = run(&home, &tc, "open").await.expect_err("open intent");
    assert!(matches!(err, HandoffError::OutcomeUnknown { .. }), "{err}");
    let retried = run(&home, &tc, "failed").await.expect("retried");
    assert_eq!(retried.handle, "tc-1");
    assert_eq!(tc.log(), vec!["run:-".to_string()]);
    assert_eq!(intent_ids(&home, "failed"), vec![None, None]);
    assert_eq!(entry(&home, "failed").await.managed_session_id, None);
}
