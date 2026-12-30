//! Declining a pending write action (`pa-` id) (#13369).
//!
//! Why: a proposed write could only be approved; the owner had no way to
//! refuse one, so a write he did not want stayed pending.
//! What: `decline_action` records a decline in `pending_actions.jsonl`; a
//! declined action never runs, no longer reads as pending, survives a fresh
//! open of the store, and refuses a later approve, including one racing the
//! decline. A repeated decline writes nothing. A failed decline leaves the
//! action pending. `ta decline` and the owner's chat reply route a `pa-` id
//! to the action store first. No Keychain, prompt or account is reached; the
//! stores live in a temp dir.
//! Test: this module IS the test surface.

use std::sync::Arc;

use serde::Deserialize;
use serde_json::{Value, json};

use super::approved_write_tests::FakeRunner;
use super::{Scripted, empty_servers, instance, text};
use crate::ask::tasks::TASKS_TOOL_NAME;
use crate::ask::tools::approved_write::decline::{ActionDecline, DECLINED_ERROR, decline_action};
use crate::ask::tools::approved_write::store::{
    ActionRecord, ActionState, PENDING_ACTION_RECORD_VERSION, ProposeRequest, fold,
    propose_blocking, store_path,
};
use crate::ask::tools::approved_write::{
    ActionError, ActionOutcome, ActionStep, approve_action_step,
};
use crate::ask::{AskEngine, AskError, AskOrigin};
use crate::assistants::AssistantHome;
use crate::handoff::Target;
use crate::handoff::approval_gate::PresenceGate;
use crate::handoff::approvals::{Approvals, propose};
use crate::handoff::decline::{DeclineReport, DeclineVia, Declined, test_seam};
use crate::handoff::ledger::LockedJsonl;
use crate::handoff::tests::TestGate;

/// The plain-ask thread of the test instance `izzie`.
const THREAD: &str = "ta-ask:izzie";

/// An approve-class `own_tasks` delete.
fn milk() -> Value {
    json!({ "action": "delete", "fields": { "title": "Buy milk", "due": "2026-12-12" } })
}

/// The Google account `FakeRunner::ok` is bound to at approve time.
const ACCOUNT: &str = "acct-a";

/// Record a pending `own_tasks` action with `args` and return its id.
///
/// #13369: `own_tasks` is a Google write (#13317), so the proposal records
/// the bound account, as the wrapper does; approve then passes its account
/// check.
pub(super) fn proposed_with(home: &AssistantHome, args: Value) -> String {
    let request = ProposeRequest {
        tool: TASKS_TOOL_NAME.to_string(),
        args,
        thread_id: THREAD.to_string(),
        session: "ta-ask:test".to_string(),
        account: Some(ACCOUNT.to_string()),
        facts_check: None,
    };
    propose_blocking(home, request).expect("propose").id
}

/// Record the pending [`milk`] action and return its id.
fn proposed(home: &AssistantHome) -> String {
    proposed_with(home, milk())
}

/// Every store line of `home`, from a fresh open (a restarted daemon).
fn records(home: &AssistantHome) -> Vec<ActionRecord> {
    LockedJsonl::<ActionRecord>::open_blocking(&store_path(home))
        .expect("open store")
        .records()
        .to_vec()
}

/// The state of action `id` as a fresh open of the store folds it.
pub(super) fn state(home: &AssistantHome, id: &str) -> ActionState {
    fold(&records(home))
        .remove(id)
        .expect("stored action")
        .state
}

/// The raw store bytes of `home`.
fn raw(home: &AssistantHome) -> String {
    std::fs::read_to_string(store_path(home)).expect("store")
}

/// Decline `id` and expect it recorded.
async fn declined(home: &AssistantHome, id: &str, via: DeclineVia) -> DeclineReport {
    match decline_action(home, id, via).await.expect("decline") {
        ActionDecline::Declined(report) => report,
        ActionDecline::NotAnAction => panic!("`{id}` is not an action"),
    }
}

/// Whether any `approved` line is in `home`'s store.
fn any_approved(home: &AssistantHome) -> bool {
    records(home)
        .iter()
        .any(|r| matches!(r, ActionRecord::Approved { .. }))
}

/// Why: #13369 criteria 1, 2 and 4 — a CLI decline is one `decided` line
/// marked declined; a fresh open of the store reads it as declined, not
/// pending, and an identical later call is a new proposal.
/// Test: itself.
#[tokio::test]
async fn a_declined_action_is_recorded_and_no_longer_pending() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let id = proposed(&home);

    let report = declined(&home, &id, DeclineVia::Cli).await;
    assert_eq!(report.key, id);

    let lines = records(&home);
    assert_eq!(lines.len(), 2, "{lines:?}");
    match &lines[1] {
        ActionRecord::Decided {
            id: line_id,
            at,
            outcome,
            declined,
            ..
        } => {
            assert_eq!(line_id, &id);
            assert_eq!(at, &report.declined_at);
            assert_eq!(
                outcome,
                &ActionOutcome::Failed {
                    error: DECLINED_ERROR.to_string()
                }
            );
            assert_eq!(
                declined,
                &Some(Declined {
                    via: DeclineVia::Cli
                })
            );
        }
        other => panic!("expected a decided line, got {other:?}"),
    }
    assert_eq!(
        state(&home, &id),
        ActionState::Declined {
            at: report.declined_at.clone(),
            via: DeclineVia::Cli,
        }
    );
    // Criterion 2: the same call is no longer matched as pending.
    assert_ne!(proposed(&home), id);
}

/// Why: #13369 criteria 1 and 3 — approving a declined action is refused
/// before any prompt and runs nothing; the review shows it as declined.
/// Test: itself.
#[tokio::test]
async fn approving_a_declined_action_is_refused_and_runs_nothing() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let id = proposed(&home);
    declined(&home, &id, DeclineVia::Cli).await;
    let gate = TestGate::granted();
    let runner = FakeRunner::ok();

    let out = approve_action_step(&home, &id, true, &gate.gate(), &runner).await;
    assert!(
        matches!(out, Err(ActionError::Declined { ref id }) if id.starts_with("pa-")),
        "{out:?}"
    );
    assert!(gate.asked().is_empty());
    assert!(runner.seen().is_empty());
    assert!(!any_approved(&home));

    let step = approve_action_step(&home, &id, false, &gate.gate(), &runner)
        .await
        .expect("review");
    let ActionStep::Review(review) = step else {
        panic!("expected a review, got {step:?}");
    };
    assert!(review.contains("status: declined"), "{review}");
}

/// Why: #13369 criterion 5 — a second decline, by CLI or chat, writes
/// nothing and reports the first decline.
/// Test: itself.
#[tokio::test]
async fn declining_an_action_twice_is_a_no_op_with_the_same_answer() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let id = proposed(&home);
    let first = declined(&home, &id, DeclineVia::Cli).await;
    let body = raw(&home);

    let again = declined(&home, &id, DeclineVia::Chat).await;
    assert_eq!(again, first);
    assert_eq!(raw(&home), body);
    assert!(
        matches!(
            state(&home, &id),
            ActionState::Declined {
                via: DeclineVia::Cli,
                ..
            }
        ),
        "the first decline stands"
    );
}

/// Why: #13369 criteria 6 and 8 — a decline whose append fails (the store
/// opened) is `DeclineNotRecorded`, writes nothing, and leaves the action
/// pending; approve then runs it as before.
/// Test: itself.
#[tokio::test]
async fn a_failed_decline_append_records_nothing_and_approve_still_runs() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let id = proposed(&home);
    let body = raw(&home);
    test_seam::FAIL_APPEND.with(|fail| fail.set(true));

    let out = decline_action(&home, &id, DeclineVia::Cli).await;
    let err = match out {
        Err(err) => err,
        Ok(other) => panic!("a failed append must not decline: {other:?}"),
    };
    assert!(
        matches!(err, ActionError::DeclineNotRecorded { ref id, .. } if id.starts_with("pa-")),
        "{err}"
    );
    assert!(err.to_string().contains("not declined"), "{err}");
    assert!(
        !test_seam::FAIL_APPEND.with(|fail| fail.get()),
        "seam not reached"
    );
    assert_eq!(raw(&home), body);
    assert_eq!(state(&home, &id), ActionState::Pending);

    let gate = TestGate::granted();
    let runner = FakeRunner::ok();
    let step = approve_action_step(&home, &id, true, &gate.gate(), &runner)
        .await
        .expect("approve after a failed decline");
    assert!(matches!(step, ActionStep::Ran { .. }), "{step:?}");
    assert_eq!(runner.seen(), vec![milk()]);
}

/// Why: #13369 criterion 6 — a store that cannot be opened (mode 0400) is
/// `DeclineNotRecorded`; nothing is declined.
/// Test: itself.
#[cfg(unix)]
#[tokio::test]
async fn a_failed_decline_open_reports_the_error_and_records_nothing() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let id = proposed(&home);
    let path = store_path(&home);
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o400)).expect("chmod");
    // A superuser writes through the mode; the failure cannot be staged.
    if std::fs::OpenOptions::new().append(true).open(&path).is_ok() {
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("chmod");
        eprintln!("skipped: the store stays writable at mode 0400 for this user");
        return;
    }
    let out = decline_action(&home, &id, DeclineVia::Cli).await;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("chmod");
    assert!(
        matches!(out, Err(ActionError::DeclineNotRecorded { .. })),
        "{out:?}"
    );
    assert_eq!(state(&home, &id), ActionState::Pending);
}

/// The `decided` line as the store module read it before #13369.
#[derive(Debug, Deserialize)]
#[serde(tag = "rec", rename_all = "snake_case")]
enum OlderRecord {
    Proposed {},
    Approved {},
    Decided {
        v: u32,
        id: String,
        outcome: ActionOutcome,
    },
}

/// Why: #13369 criterion 7 — a binary that predates the decline mark reads
/// every line of the store, and reads the decline as a final failure, which
/// it refuses to approve.
/// Test: itself.
#[tokio::test]
async fn an_older_reader_reads_a_decline_as_a_final_failure() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let id = proposed(&home);
    declined(&home, &id, DeclineVia::Chat).await;
    let lines: Vec<OlderRecord> = raw(&home)
        .lines()
        .map(|line| serde_json::from_str(line).expect("an older reader parses the line"))
        .collect();
    assert_eq!(lines.len(), 2);
    assert!(matches!(lines[0], OlderRecord::Proposed {}), "{lines:?}");
    match &lines[1] {
        OlderRecord::Decided {
            v,
            id: line_id,
            outcome,
        } => {
            assert_eq!(*v, PENDING_ACTION_RECORD_VERSION);
            assert_eq!(line_id, &id);
            assert!(
                matches!(outcome, ActionOutcome::Failed { error } if error == DECLINED_ERROR),
                "{outcome:?}"
            );
        }
        other => panic!("expected a decided line, got {other:?}"),
    }
}

/// Why: #13369 — an action that was approved (ran, or started with its
/// outcome lost) cannot be declined, and nothing is written.
/// Test: itself.
#[tokio::test]
async fn an_approved_action_cannot_be_declined() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let id = proposed(&home);
    let gate = TestGate::granted();
    let runner = FakeRunner::ok();
    approve_action_step(&home, &id, true, &gate.gate(), &runner)
        .await
        .expect("approve");

    let body = raw(&home);
    let out = decline_action(&home, &id, DeclineVia::Cli).await;
    assert!(
        matches!(out, Err(ActionError::AlreadyApproved { .. })),
        "{out:?}"
    );
    assert_eq!(raw(&home), body);

    // The `decided` line lost: approved, outcome unknown.
    let kept: Vec<&str> = body.lines().take(2).collect();
    std::fs::write(store_path(&home), format!("{}\n", kept.join("\n"))).expect("drop decided");
    assert_eq!(state(&home, &id), ActionState::OutcomeUnknown);
    let out = decline_action(&home, &id, DeclineVia::Chat).await;
    assert!(
        matches!(out, Err(ActionError::AlreadyApproved { .. })),
        "{out:?}"
    );
    assert_eq!(state(&home, &id), ActionState::OutcomeUnknown);
}

/// Why: #13369 criterion 3 — a decline recorded while the approve prompt
/// shows wins: the locked re-check refuses, no `approved` line is written,
/// and nothing runs.
/// Test: itself.
#[tokio::test]
async fn a_decline_during_the_approve_prompt_runs_nothing() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let id = proposed(&home);
    let path = store_path(&home);
    let racing = id.clone();
    // The prompt's `show` step: the decline lands while the owner looks.
    let decline_now = move |_: &str| {
        LockedJsonl::<ActionRecord>::open_blocking(&path)
            .expect("open store")
            .append(ActionRecord::Decided {
                v: PENDING_ACTION_RECORD_VERSION,
                id: racing.clone(),
                at: "2026-12-12T00:00:00Z".to_string(),
                outcome: ActionOutcome::Failed {
                    error: DECLINED_ERROR.to_string(),
                },
                declined: Some(Declined {
                    via: DeclineVia::Chat,
                }),
            })
            .expect("append");
    };
    let test_gate = TestGate::granted();
    let env = |_: &str| -> Option<std::ffi::OsString> { None };
    let clock = || -> i64 { 1_800_000_000 };
    let gate = PresenceGate {
        presence: &test_gate.presence,
        owner: &*test_gate.owner,
        keys: &test_gate.keys,
        nonces: &*test_gate.nonces,
        env: &env,
        clock: &clock,
        show: &decline_now,
    };
    let runner = FakeRunner::ok();
    let out = approve_action_step(&home, &id, true, &gate, &runner).await;
    assert!(matches!(out, Err(ActionError::Declined { .. })), "{out:?}");
    assert!(runner.seen().is_empty());
    assert!(!any_approved(&home));
    assert!(matches!(state(&home, &id), ActionState::Declined { .. }));
}

/// Why: #13369 — only a `pa-` id the store holds is an action: a handoff
/// key, an id with no store (none is created) and an unknown id fall
/// through; an action of another instance is refused and nothing is written.
/// Test: itself.
#[tokio::test]
async fn decline_routes_only_this_instances_actions() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    for key in ["a-handoff-key", "pa-0000000000"] {
        let out = decline_action(&home, key, DeclineVia::Cli).await;
        assert!(
            matches!(out, Ok(ActionDecline::NotAnAction)),
            "{key}: {out:?}"
        );
    }
    assert!(!store_path(&home).exists(), "a decline created the store");
    proposed(&home);
    let out = decline_action(&home, "pa-0000000000", DeclineVia::Cli).await;
    assert!(matches!(out, Ok(ActionDecline::NotAnAction)), "{out:?}");

    let args = milk();
    let other = "pa-00000000bb";
    LockedJsonl::<ActionRecord>::open_blocking(&store_path(&home))
        .expect("open store")
        .append(ActionRecord::Proposed {
            v: PENDING_ACTION_RECORD_VERSION,
            id: other.to_string(),
            at: "2026-12-11T00:00:00Z".to_string(),
            tool: TASKS_TOOL_NAME.to_string(),
            args_sha256: crate::ask::approval::payload_hash(&args),
            args,
            instance: "someone-else".to_string(),
            thread_id: THREAD.to_string(),
            session: "ta-ask:test".to_string(),
            account: Some(ACCOUNT.to_string()),
            facts_check: None,
        })
        .expect("append");
    let body = raw(&home);
    let out = decline_action(&home, other, DeclineVia::Cli).await;
    assert!(
        matches!(out, Err(ActionError::InstanceMismatch { .. })),
        "{out:?}"
    );
    assert_eq!(raw(&home), body);
}

/// Why: #13369 — `ta decline` declines a `pa-` id in the action store, a
/// handoff key in the approvals ledger, and refuses an id both hold, as
/// approve does, writing nothing.
/// Test: itself.
#[tokio::test]
async fn ta_decline_routes_an_action_a_handoff_and_refuses_an_ambiguous_id() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let id = proposed(&home);
    let report = crate::cli::decline_routed(&home, &id)
        .await
        .expect("decline the action");
    assert_eq!(report.key, id);
    assert!(matches!(
        state(&home, &id),
        ActionState::Declined {
            via: DeclineVia::Cli,
            ..
        }
    ));

    propose(
        &home,
        None,
        Target::Architect,
        Some("k-1"),
        "Export my drafts.",
    )
    .await
    .expect("propose handoff");
    let report = crate::cli::decline_routed(&home, "k-1")
        .await
        .expect("decline the handoff");
    assert_eq!(report.key, "k-1");

    let both = proposed_with(
        &home,
        json!({ "action": "delete", "fields": { "title": "Both" } }),
    );
    propose(
        &home,
        None,
        Target::Architect,
        Some(both.as_str()),
        "Export my notes.",
    )
    .await
    .expect("propose handoff under the action id");
    let body = raw(&home);
    let out = decline_action(&home, &both, DeclineVia::Cli).await;
    assert!(matches!(out, Err(ActionError::Ambiguous { .. })), "{out:?}");
    assert!(crate::cli::decline_routed(&home, &both).await.is_err());
    assert_eq!(raw(&home), body);
    assert_eq!(state(&home, &both), ActionState::Pending);
    let handoff = Approvals::open(&Approvals::path_for(&home))
        .await
        .expect("approvals")
        .proposals()
        .remove(&both)
        .expect("proposal");
    assert_eq!(handoff.declined_at, None);
}

/// Why: #13369 — a decline sends nothing, so `ta decline` works on a
/// stopped instance.
/// Test: itself.
#[tokio::test]
async fn a_stopped_instance_can_still_decline_an_action() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let id = proposed(&home);
    std::fs::write(home.path().join(crate::lifecycle::STOPPED_FILE), "not json")
        .expect("stop marker");
    assert!(crate::lifecycle::refusal(&home).is_some());
    declined(&home, &id, DeclineVia::Cli).await;
    assert!(matches!(state(&home, &id), ActionState::Declined { .. }));
}

/// Ask `question` from `origin` with `llm`.
async fn ask_from(
    home: &AssistantHome,
    tmp: &tempfile::TempDir,
    llm: Arc<Scripted>,
    origin: Option<AskOrigin>,
    question: &str,
) -> Result<String, AskError> {
    AskEngine::new(home.clone(), llm)
        .with_mcp_config(empty_servers(tmp))
        .with_origin(origin)
        .ask(question)
        .await
}

/// Why: #13369 criteria 1 and 5 — the owner's chat reply `decline <pa-id>`
/// declines the action with no model call; a later `no <pa-id>` answers
/// the same and writes nothing.
/// Test: itself.
#[tokio::test]
async fn an_owner_decline_reply_declines_a_write_action_and_runs_no_model() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let id = proposed(&home);
    let llm = Arc::new(Scripted::new(vec![]));

    let first = ask_from(
        &home,
        &tmp,
        llm.clone(),
        Some(AskOrigin::Cli),
        &format!("decline {id}"),
    )
    .await
    .expect("decline reply");
    assert!(first.contains(&id) && first.contains("declined"), "{first}");
    assert!(matches!(
        state(&home, &id),
        ActionState::Declined {
            via: DeclineVia::Chat,
            ..
        }
    ));
    let body = raw(&home);

    let again = ask_from(
        &home,
        &tmp,
        llm.clone(),
        Some(AskOrigin::Cli),
        &format!("No {id}."),
    )
    .await
    .expect("repeated reply");
    assert_eq!(again, first);
    assert_eq!(raw(&home), body);
    assert!(
        llm.requests().is_empty(),
        "a decline reply reached the model"
    );
}

/// Why: #13369 — off the owner channel the same words are an ordinary
/// question and decline nothing.
/// Test: itself.
#[tokio::test]
async fn a_write_action_decline_reply_off_the_owner_channel_declines_nothing() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let id = proposed(&home);
    for origin in [None, Some(AskOrigin::Mcp)] {
        let llm = Arc::new(Scripted::new(vec![text("ok")]));
        let answer = ask_from(&home, &tmp, llm.clone(), origin, &format!("decline {id}"))
            .await
            .expect("answer");
        assert_eq!(answer, "ok");
        assert_eq!(llm.requests().len(), 1);
    }
    assert_eq!(state(&home, &id), ActionState::Pending);
}

/// Why: #13369 criterion 6 — a chat decline whose append fails is an ask
/// error, never a "declined" reply; no model runs and the action stays
/// pending.
/// Test: itself.
#[tokio::test]
async fn a_failed_write_action_decline_reply_is_an_error_and_records_nothing() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let id = proposed(&home);
    let llm = Arc::new(Scripted::new(vec![text("declined it")]));
    test_seam::FAIL_APPEND.with(|fail| fail.set(true));

    let result = ask_from(
        &home,
        &tmp,
        llm.clone(),
        Some(AskOrigin::Cli),
        &format!("cancel {id}"),
    )
    .await;
    let err = result.expect_err("a failed decline must not answer");
    assert!(matches!(err, AskError::Decline(_)), "{err}");
    assert!(err.to_string().contains("not declined"), "{err}");
    assert!(
        !test_seam::FAIL_APPEND.with(|fail| fail.get()),
        "seam not reached"
    );
    assert!(llm.requests().is_empty());
    assert_eq!(state(&home, &id), ActionState::Pending);
}
