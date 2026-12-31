//! `gmail_archive`: the manual-review rule at screen and recheck, the
//! sender and subject the owner is shown, and the approved run (#13772).
//!
//! Why: #13772 fix round — the owner approves an archive by sender and
//! subject read by code, unknown mail reaches him one message at a time, and
//! every Gmail failure of the run is reported, never a bare failure.
//! What: a synthetic mailbox ([`Mailbox`]) stands in for the provider and a
//! recording [`StubGmail`] for Gmail; the gate is the handoff tests'
//! `TestGate`. No mailbox, Google API, Keychain or prompt is reached.
//! Test: this module IS the test surface.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{Value, json};
use trusty_code::tools::{ToolExecutor, ToolRegistry, ToolResult};
use trusty_common::presence_local::PresenceOutcome;

use super::approved_write_tests::CountingWrite;
use super::provider_facts_tests::{
    ACCT_A, EligibleAsRead, MailRunner, Mailbox, fyi, headers, incomplete, promo, signature_due,
    source,
};
use super::{bound_to, instance};
use crate::ask::archive_eligibility::facts_records::recheck_approved;
use crate::ask::archive_eligibility::provider_facts::{
    ProviderMessage, build_facts, preview_digest, shown_of,
};
use crate::ask::archive_eligibility::{
    ArchivePath, FactsCheck, SharedFacts, Shown, archive_path, screen_call,
};
use crate::ask::bound_account::run_as_approved;
use crate::ask::gw_backend::tests::{ALPHA_ACCOUNT, alpha_row, alpha_source};
use crate::ask::owner_turns::in_turn;
use crate::ask::owner_turns::test_support::engine_turn;
use crate::ask::tools::approved_write::decline::decline_action;
use crate::ask::tools::approved_write::store::ActionState;
use crate::ask::tools::approved_write::{
    ActionError, ActionStep, StoredAction, approve_action_step, wrap_with_facts,
};
use crate::ask::tools::gmail_archive::{
    Archive, ArchiveApi, NAME, proposal_messages, request_line,
};
use crate::assistants::AssistantHome;
use crate::handoff::decline::DeclineVia;
use crate::handoff::tests::TestGate;

/// The plain-ask thread of the test instance `izzie`.
const THREAD: &str = "ta-ask:izzie";
/// The label tool of the automatic path.
const LABEL_TOOL: &str = "mcp__gworkspace__modify_gmail_messages";

/// A promo from `sender` with `subject`; unknown action and importance.
fn promo_from(sender: &str, subject: &str) -> ProviderMessage {
    let mut msg = promo();
    msg.headers = headers(&[
        ("From", sender),
        ("Subject", subject),
        ("List-Unsubscribe", "<mailto:unsubscribe@example.com>"),
        ("Precedence", "bulk"),
    ]);
    msg
}

/// Propose `args` through the wrapped `gmail_archive` over `facts` as A;
/// answer the result body and the inner tool's calls.
async fn propose(home: &AssistantHome, facts: SharedFacts, args: Value) -> (Value, Vec<Value>) {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(CountingWrite {
        name: NAME,
        calls: Arc::clone(&calls),
    }));
    let wrapped = wrap_with_facts(registry, home, "ta-ask:test", bound_to(ACCT_A), facts);
    let out = in_turn(engine_turn(THREAD, None), wrapped.dispatch(NAME, args)).await;
    let body = serde_json::from_str(out.content()).unwrap_or(json!(out.content()));
    let ran = calls.lock().expect("calls").clone();
    (body, ran)
}

/// A runner over `mailbox` that records each run.
fn runner(mailbox: &Arc<Mailbox>) -> MailRunner {
    MailRunner {
        mailbox: Arc::clone(mailbox),
        runs: Mutex::new(Vec::new()),
    }
}

/// #13772 HIGH-2: the pending answer, the `ta approve` review and the Touch
/// ID text name each message by the sender and subject code read from it.
/// A two-message proposal of unknown mail still never runs: the recheck
/// rebuilds the facts and applies the single-message rule.
#[tokio::test]
async fn the_proposal_and_touch_id_text_show_each_sender_and_subject() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let mailbox = Arc::new(Mailbox::default());
    mailbox.put(ACCT_A, "a1", promo_from("a@example.com", "Sale"));
    mailbox.put(ACCT_A, "b2", promo_from("b@example.net", "News"));
    // A stand-in source that calls both eligible, so two may share a proposal.
    let facts: SharedFacts = Arc::new(EligibleAsRead(Arc::clone(&mailbox)));
    let (body, ran) = propose(&home, facts, json!({"message_ids":["a1","b2"]})).await;
    assert!(ran.is_empty(), "the proposal ran");
    assert_eq!(body["status"], "pending_approval", "{body}");
    assert_eq!(
        body["messages"],
        json!([
            {"id":"a1","from":"a@example.com","subject":"Sale"},
            {"id":"b2","from":"b@example.net","subject":"News"}
        ])
    );
    let id = body["id"].as_str().expect("id").to_string();
    let run = runner(&mailbox);
    let gate = TestGate::granted();
    let review = approve_action_step(&home, &id, false, &gate.gate(), &run).await;
    let Ok(ActionStep::Review(text)) = review else {
        panic!("{review:?}");
    };
    for want in [
        "1) id a1: from \"a@example.com\" subject \"Sale\"",
        "2) id b2: from \"b@example.net\" subject \"News\"",
    ] {
        assert!(text.contains(want), "{want}: {text}");
    }
    let step = approve_action_step(&home, &id, true, &gate.gate(), &run).await;
    let asked = gate.asked();
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert!(
        asked[0].contains(
            "Archive 2 messages: 1) from \"a@example.com\" subject \"Sale\"; \
             2) from \"b@example.net\" subject \"News\""
        ),
        "{}",
        asked[0]
    );
    assert!(!asked[0].contains("NOT ALL SHOWN"), "{}", asked[0]);
    let Err(ActionError::ToolFailed { error, .. }) = step else {
        panic!("two unknown messages ran: {step:?}");
    };
    assert!(error.contains("one message at a time"), "{error}");
    assert!(run.runs.lock().expect("runs").is_empty(), "the archive ran");
}

/// #13772: a hostile subject stays inside its quotes on one line, and a
/// message with no recorded sender and subject says so.
#[test]
fn a_hostile_or_missing_subject_cannot_fake_another_entry() {
    let shown = Shown {
        sender: "a@example.com".into(),
        subject: "Hi\"; 2) from \"bank\nnext".into(),
    };
    let action = StoredAction {
        id: "pa-0000000001".into(),
        tool: NAME.into(),
        args: json!({"message_ids":["a1","b2"]}),
        args_sha256: String::new(),
        instance: "izzie".into(),
        thread_id: THREAD.into(),
        session: "ta-ask:test".into(),
        account: Some(ACCT_A.into()),
        facts_check: Some(FactsCheck {
            account: ACCT_A.into(),
            digests: Default::default(),
            shown: [("a1".to_string(), shown)].into(),
            item: None,
        }),
        state: ActionState::Pending,
    };
    let line = request_line(&action);
    assert!(!line.contains('\n'), "{line}");
    assert!(
        line.contains(r#"1) from "a@example.com" subject "Hi\"; 2) from \"bank\nnext""#),
        "{line}"
    );
    assert!(
        line.ends_with("2) b2 (sender and subject not recorded)"),
        "{line}"
    );
    assert_eq!(proposal_messages(&action)[1]["from"], Value::Null);
}

/// #13772 HIGH-1: unknown mail is refused on the automatic label path, and
/// on `gmail_archive` is admitted only as a single-message review, at screen
/// and at recheck.
#[tokio::test]
async fn unknown_mail_is_a_single_message_review_only() {
    let mailbox = Arc::new(Mailbox::default());
    mailbox.put(ACCT_A, "a1", promo_from("a@example.com", "Sale"));
    mailbox.put(ACCT_A, "b2", promo_from("b@example.net", "News"));
    let facts = source(bound_to(ACCT_A), &mailbox);
    assert_eq!(
        archive_path(&build_facts(&promo()).facts),
        ArchivePath::ManualReview
    );
    let automatic = json!({"message_ids":["a1"],"remove_label_ids":["INBOX"]});
    let out = screen_call(LABEL_TOOL, &automatic, &facts).await;
    assert!(
        out.as_ref().is_err_and(|e| e.contains("\"review\"")),
        "{out:?}"
    );
    let two = json!({"message_ids":["a1","b2"]});
    let out = screen_call(NAME, &two, &facts).await;
    assert!(
        out.as_ref()
            .is_err_and(|e| e.contains("one message at a time")),
        "{out:?}"
    );
    let one = json!({"message_ids":["a1"]});
    let check = screen_call(NAME, &one, &facts)
        .await
        .expect("one")
        .expect("check");
    assert_eq!(
        check.shown["a1"],
        shown_of(&promo_from("a@example.com", "Sale"))
    );
    let again = recheck_approved(NAME, &one, Some(&check), Ok(ACCT_A.into()), Some(&*mailbox));
    assert_eq!(again.await, Ok(()));
}

/// A check recorded for `ids` as they are held in `mailbox` now.
fn check_for(mailbox: &Mailbox, held: &[(&str, ProviderMessage)]) -> FactsCheck {
    for (id, msg) in held {
        mailbox.put(ACCT_A, id, msg.clone());
    }
    FactsCheck {
        account: ACCT_A.into(),
        digests: held
            .iter()
            .map(|(id, m)| (id.to_string(), preview_digest(m)))
            .collect(),
        shown: held
            .iter()
            .map(|(id, m)| (id.to_string(), shown_of(m)))
            .collect(),
        item: None,
    }
}

/// #13772 HIGH-1: cut-off, missing, important and action mail is refused by
/// `gmail_archive` at screen and at recheck, even with a matching digest.
#[tokio::test]
async fn cut_off_important_and_action_mail_is_refused_on_both_paths() {
    let missing = ProviderMessage {
        preview: String::new(),
        ..promo()
    };
    for (name, msg) in [
        ("cut off", incomplete()),
        ("missing", missing),
        ("important", fyi()),
        ("action", signature_due()),
    ] {
        let mailbox = Arc::new(Mailbox::default());
        let args = json!({"message_ids":["c3"]});
        let check = check_for(&mailbox, &[("c3", msg)]);
        let facts = source(bound_to(ACCT_A), &mailbox);
        let screened = screen_call(NAME, &args, &facts).await;
        assert!(
            screened
                .as_ref()
                .is_err_and(|e| e.contains("cut-off, important or action")),
            "{name}: {screened:?}"
        );
        let out = recheck_approved(
            NAME,
            &args,
            Some(&check),
            Ok(ACCT_A.into()),
            Some(&*mailbox),
        );
        let body: Value = serde_json::from_str(&out.await.expect_err(name)).expect("json");
        assert_eq!(body["status"], "not_run", "{name}: {body}");
        assert_eq!(
            body["messages"][0]["reason"], "the message is no longer available for review",
            "{name}"
        );
    }
}

/// #13772 HIGH-2: a stored line whose sender or subject is not what the
/// mailbox holds, or that records none, does not run.
#[tokio::test]
async fn a_recorded_sender_or_subject_unlike_the_mailbox_does_not_run() {
    let mailbox = Arc::new(Mailbox::default());
    let args = json!({"message_ids":["a1"]});
    let mut check = check_for(&mailbox, &[("a1", promo())]);
    let reason = |r: Result<(), String>| -> Value {
        let body: Value = serde_json::from_str(&r.expect_err("refused")).expect("json");
        body["messages"][0]["reason"].clone()
    };
    check.shown.insert(
        "a1".into(),
        Shown {
            sender: "bank@example.org".into(),
            subject: "Statement".into(),
        },
    );
    let out = recheck_approved(
        NAME,
        &args,
        Some(&check),
        Ok(ACCT_A.into()),
        Some(&*mailbox),
    );
    assert_eq!(
        reason(out.await),
        "the sender or subject is not the one shown"
    );
    check.shown.clear();
    let out = recheck_approved(
        NAME,
        &args,
        Some(&check),
        Ok(ACCT_A.into()),
        Some(&*mailbox),
    );
    assert_eq!(
        reason(out.await),
        "the sender or subject is not the one shown"
    );
}

/// A recording Gmail stand-in: a fixed modify answer and per-id reads.
#[derive(Default)]
struct StubGmail {
    modify: Option<Result<Value, String>>,
    reads: Vec<(&'static str, Result<Value, String>)>,
    calls: Mutex<Vec<Value>>,
}

#[async_trait]
impl ArchiveApi for StubGmail {
    async fn modify(&self, request: Value) -> Result<Value, String> {
        self.calls.lock().expect("calls").push(request);
        self.modify.clone().unwrap_or(Ok(json!({})))
    }
    async fn read(&self, request: Value) -> Result<Value, String> {
        self.calls.lock().expect("calls").push(request.clone());
        let id = request["message_id"].as_str().unwrap_or_default();
        let found = self.reads.iter().find(|(i, _)| *i == id);
        found.map_or(Err("no such message".into()), |(_, r)| r.clone())
    }
}

/// A Gmail read of `id` carrying `labels`.
fn read_back(id: &str, labels: &[&str]) -> Result<Value, String> {
    Ok(json!({"id": id, "labelIds": labels}))
}

/// `stub` behind an [`Archive`] bound to [`ALPHA_ACCOUNT`]; `None` when
/// `stub` is `None`, standing for an unavailable Gmail client.
fn archive_over(stub: Option<Arc<StubGmail>>) -> (tempfile::TempDir, Archive) {
    let (dir, accounts) = alpha_source(&alpha_row(""), Ok(true));
    let connect = move || stub.clone().map(|s| s as Arc<dyn ArchiveApi>);
    (dir, Archive::new(accounts, Box::new(connect)))
}

/// Run `archive` on `args` inside an approved run as `account`.
async fn approved(archive: &Archive, account: &str, args: Value) -> ToolResult {
    run_as_approved(Some(account.to_string()), archive.execute(args)).await
}

/// #13772: outside the approved run, with an invalid selection, or as
/// another account than the approved one, nothing reaches Gmail.
#[tokio::test]
async fn execute_refuses_outside_the_approved_run() {
    let stub = Arc::new(StubGmail::default());
    let (_dir, archive) = archive_over(Some(Arc::clone(&stub)));
    let args = json!({"message_ids":["a1"]});
    let out = archive.execute(args.clone()).await;
    assert!(
        out.is_error() && out.content().contains("approved message selection"),
        "{out:?}"
    );
    let bad = json!({"message_ids":["a1"],"add_label_ids":["TRASH"]});
    let out = approved(&archive, ALPHA_ACCOUNT, bad).await;
    assert!(
        out.is_error() && out.content().contains("approved message selection"),
        "{out:?}"
    );
    let out = approved(&archive, "other@example.com", args).await;
    assert!(
        out.is_error() && out.content().contains("no usable Google account"),
        "{out:?}"
    );
    assert!(
        stub.calls.lock().expect("calls").is_empty(),
        "Gmail was called"
    );
}

/// #13772: no client, a failed modify and a Gmail `{error}` body each
/// answer their own error and read nothing back.
#[tokio::test]
async fn execute_reports_each_gmail_failure() {
    let args = json!({"message_ids":["a1"]});
    let (_dir, archive) = archive_over(None);
    let out = approved(&archive, ALPHA_ACCOUNT, args.clone()).await;
    assert!(
        out.is_error() && out.content().contains("Gmail is unavailable"),
        "{out:?}"
    );
    for (modify, want) in [
        (
            Err("connection reset".to_string()),
            "Archive outcome unknown",
        ),
        (
            Ok(json!({"error":"forbidden","status":403})),
            "Gmail did not confirm",
        ),
    ] {
        let stub = Arc::new(StubGmail {
            modify: Some(modify),
            ..StubGmail::default()
        });
        let (_dir, archive) = archive_over(Some(Arc::clone(&stub)));
        let out = approved(&archive, ALPHA_ACCOUNT, args.clone()).await;
        assert!(
            out.is_error() && out.content().contains(want),
            "{want}: {out:?}"
        );
        let calls = stub.calls.lock().expect("calls").clone();
        assert_eq!(
            calls,
            [json!({"account":ALPHA_ACCOUNT,"message_ids":["a1"],"remove_label_ids":["INBOX"]})],
            "{want}"
        );
    }
}

/// #13772 item 5: when modify succeeds and a read-back fails, the answer
/// names the verified and the unverified ids; all verified is `archived`.
#[tokio::test]
async fn a_verify_failure_names_the_verified_and_unverified_ids() {
    let stub = Arc::new(StubGmail {
        reads: vec![
            ("a1", read_back("a1", &["UNREAD"])),
            ("b2", read_back("b2", &["INBOX"])),
            ("d4", Ok(json!({"error":"not found","status":404}))),
        ],
        ..StubGmail::default()
    });
    let (_dir, archive) = archive_over(Some(stub));
    let args = json!({"message_ids":["a1","b2","c3","d4"]});
    let out = approved(&archive, ALPHA_ACCOUNT, args).await;
    assert!(out.is_error(), "{out:?}");
    let body: Value = serde_json::from_str(out.content()).expect("json");
    assert_eq!(body["status"], "verify_failed", "{body}");
    assert_eq!(body["verified"], json!(["a1"]), "{body}");
    assert_eq!(body["unverified"], json!(["b2", "c3", "d4"]), "{body}");

    let stub = Arc::new(StubGmail {
        reads: vec![("a1", read_back("a1", &[]))],
        ..StubGmail::default()
    });
    let (_dir, archive) = archive_over(Some(stub));
    let out = approved(&archive, ALPHA_ACCOUNT, json!({"message_ids":["a1"]})).await;
    let body: Value = serde_json::from_str(out.content()).expect("json");
    assert_eq!(body["status"], "archived", "{body}");
}

/// #13772: an archive proposal declined at Touch ID, timed out at Touch ID,
/// declined with `ta decline`, or approved by a wrong id never runs; the
/// same proposal approved by its own id runs once.
#[tokio::test]
async fn an_archive_declined_timed_out_or_wrong_id_runs_nothing() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let mailbox = Arc::new(Mailbox::default());
    mailbox.put(ACCT_A, "a1", promo());
    mailbox.put(ACCT_A, "b2", promo_from("b@example.net", "News"));
    let facts: SharedFacts = Arc::new(source(bound_to(ACCT_A), &mailbox));
    let (body, _) = propose(&home, Arc::clone(&facts), json!({"message_ids":["a1"]})).await;
    let id = body["id"].as_str().expect("id").to_string();
    let run = runner(&mailbox);
    for outcome in [
        PresenceOutcome::Declined("cancelled".into()),
        PresenceOutcome::Declined("the prompt timed out".into()),
    ] {
        let gate = TestGate::new(outcome);
        let step = approve_action_step(&home, &id, true, &gate.gate(), &run).await;
        assert!(
            matches!(step, Err(ActionError::NotApproved { .. })),
            "{step:?}"
        );
    }
    let gate = TestGate::granted();
    for wrong in ["pa-0000000000", "a1", "pa-"] {
        let step = approve_action_step(&home, wrong, true, &gate.gate(), &run).await;
        assert!(
            matches!(step, Ok(ActionStep::NotAnAction)),
            "{wrong}: {step:?}"
        );
    }
    assert!(gate.asked().is_empty(), "a wrong id was prompted");
    assert!(run.runs.lock().expect("runs").is_empty(), "the archive ran");

    let step = approve_action_step(&home, &id, true, &gate.gate(), &run).await;
    assert!(matches!(step, Ok(ActionStep::Ran { .. })), "{step:?}");
    assert_eq!(
        *run.runs.lock().expect("runs"),
        [json!({"message_ids":["a1"]})]
    );

    let (body, _) = propose(&home, facts, json!({"message_ids":["b2"]})).await;
    let other = body["id"].as_str().expect("id").to_string();
    decline_action(&home, &other, DeclineVia::Cli)
        .await
        .expect("declined");
    let step = approve_action_step(&home, &other, true, &gate.gate(), &run).await;
    assert!(
        matches!(step, Err(ActionError::Declined { .. })),
        "{step:?}"
    );
    assert_eq!(
        run.runs.lock().expect("runs").len(),
        1,
        "the declined archive ran"
    );
}

/// #13772 (Architect ruling): a sender display name over 60 characters is
/// capped in the Touch ID line, so the dialog still shows the whole normal
/// subject and nothing is left out.
#[tokio::test]
async fn a_long_sender_is_capped_so_the_touch_id_dialog_shows_the_subject() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let mailbox = Arc::new(Mailbox::default());
    let sender = "Very Long Display Name Of The Shop Newsletter Team <shop@example.com>";
    assert!(sender.chars().count() > 60);
    mailbox.put(ACCT_A, "a1", promo_from(sender, "Spring sale this weekend"));
    let facts: SharedFacts = Arc::new(source(bound_to(ACCT_A), &mailbox));
    let (body, _) = propose(&home, facts, json!({"message_ids":["a1"]})).await;
    assert_eq!(
        body["messages"][0]["from"], sender,
        "the answer is cut: {body}"
    );
    let id = body["id"].as_str().expect("id").to_string();
    let run = runner(&mailbox);
    let gate = TestGate::granted();
    let review = approve_action_step(&home, &id, false, &gate.gate(), &run).await;
    let Ok(ActionStep::Review(text)) = review else {
        panic!("{review:?}");
    };
    assert!(text.contains(sender), "the review is cut: {text}");
    let step = approve_action_step(&home, &id, true, &gate.gate(), &run).await;
    assert!(matches!(step, Ok(ActionStep::Ran { .. })), "{step:?}");
    let asked = gate.asked();
    assert_eq!(asked.len(), 1, "{asked:?}");
    let capped: String = sender.chars().take(40).collect();
    for want in [
        format!("from \"{capped}\u{2026}\""),
        "subject \"Spring sale this weekend\"".to_string(),
    ] {
        assert!(asked[0].contains(&want), "{want}: {}", asked[0]);
    }
    assert!(!asked[0].contains("NOT ALL SHOWN"), "{}", asked[0]);
}
