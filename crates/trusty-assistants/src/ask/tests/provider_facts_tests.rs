//! The code facts source: provider data in, account- and preview-bound
//! facts out (#13772 facts-builder slice).
//!
//! Why: archive eligibility must rest only on what code reads from the mail
//! provider for the authorized account, bound to the current preview.
//! What: a synthetic mailbox keyed by (account, message id) stands in for the
//! provider; no MCP server, mailbox, daemon or model is reached, so no
//! process is started or stopped here.
//! Test: this module IS the test surface.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::{Value, json};
use trusty_code::mcp::composed_name;
use trusty_code::tools::{ToolExecutor, ToolRegistry, ToolResult};

use super::archive_proposal_gate_tests::{call_wrapped, label_registry, records};
use super::{bound_to, instance, unbound};
use crate::ask::archive_eligibility::facts_records::{
    MailReader, ProviderFacts, READ_MESSAGE_TOOL, Record, RecordKey, check_record, facts_for,
    recheck_approved,
};
use crate::ask::archive_eligibility::provider_facts::{
    Fact, ProviderMessage, build_facts, parse_gmail_message, preview_digest, shown_of,
};
use crate::ask::archive_eligibility::{Basis, Evaluated, FactsCheck, MessageFacts, Signal};
use crate::ask::archive_eligibility::{
    Decision, MAIL_LABEL_TOOLS, MessageFactsSource, Preview, Transaction, screen_proposal,
};
use crate::ask::bound_account::{AccountBinding, AccountError};
use crate::ask::gw_scope::SharedBinding;
use crate::ask::mail::GWORKSPACE_SERVER;
use crate::ask::tools::approved_write::store::{ActionError, StoredAction};
use crate::ask::tools::approved_write::{ActionRunner, approve_action_step, wrap_with_facts};
use crate::assistants::AssistantHome;
use crate::handoff::tests::TestGate;

pub(super) const ACCT_A: &str = "owner@example.com";
pub(super) const ACCT_B: &str = "work@example.org";

pub(super) fn headers(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(n, v)| (n.to_string(), v.to_string()))
        .collect()
}

pub(super) fn labels(ids: &[&str]) -> Vec<String> {
    ids.iter().map(|l| l.to_string()).collect()
}

/// A frequent-sender promo: promotions category and bulk headers.
pub(super) fn promo() -> ProviderMessage {
    ProviderMessage {
        label_ids: labels(&["INBOX", "CATEGORY_PROMOTIONS"]),
        headers: headers(&[
            ("From", "deals@shop.example.net"),
            ("Subject", "Spring sale: 20% off this weekend"),
            ("List-Unsubscribe", "<mailto:unsubscribe@shop.example.net>"),
            ("Precedence", "bulk"),
        ]),
        preview: "Spring sale: 20% off garden tools this weekend.".into(),
        preview_complete: true,
        other_text: Some(String::new()),
    }
}

/// A verified service interruption notice the provider marked important.
pub(super) fn fyi() -> ProviderMessage {
    ProviderMessage {
        label_ids: labels(&["INBOX", "IMPORTANT", "CATEGORY_UPDATES"]),
        headers: headers(&[("From", "status@hosting.example.net")]),
        preview: "Service interruption on Tuesday 02:00-04:00 UTC for your account.".into(),
        preview_complete: true,
        other_text: Some(String::new()),
    }
}

pub(super) fn signature_due() -> ProviderMessage {
    ProviderMessage {
        label_ids: labels(&["INBOX"]),
        headers: headers(&[("From", "legal@partner.example.org")]),
        preview: "Please sign the agreement; signature due Friday.".into(),
        preview_complete: true,
        other_text: Some(String::new()),
    }
}

pub(super) fn incomplete() -> ProviderMessage {
    ProviderMessage {
        preview_complete: false,
        ..promo()
    }
}

/// A synthetic provider: messages by (account, id), with a read counter.
#[derive(Default)]
pub(super) struct Mailbox {
    held: Mutex<HashMap<(String, String), ProviderMessage>>,
    reads: AtomicUsize,
    down: std::sync::atomic::AtomicBool,
}

impl Mailbox {
    pub(super) fn put(&self, account: &str, id: &str, msg: ProviderMessage) {
        let mut held = self.held.lock().expect("held");
        held.insert((account.into(), id.into()), msg);
    }
}

#[async_trait]
impl MailReader for Mailbox {
    async fn read(&self, account: &str, id: &str) -> Result<ProviderMessage, String> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        if self.down.load(Ordering::SeqCst) {
            return Err("provider unreachable".into());
        }
        let held = self.held.lock().expect("held");
        held.get(&(account.into(), id.into()))
            .cloned()
            .ok_or_else(|| "no such message".into())
    }
}

/// A binding the test can move between accounts.
struct Switch(Mutex<String>);

impl AccountBinding for Switch {
    fn resolve(&self, _assistant: &str, _provider: &str) -> Result<String, AccountError> {
        Ok(self.0.lock().expect("switch").clone())
    }
}

pub(super) fn source(binding: SharedBinding, mailbox: &Arc<Mailbox>) -> ProviderFacts {
    let reader: Arc<dyn MailReader> = Arc::clone(mailbox) as Arc<dyn MailReader>;
    ProviderFacts::new(binding, "izzie", reader)
}

/// The screen's decision label for an archive of message `id`.
async fn decision(source: &dyn MessageFactsSource, id: &str) -> String {
    let args = json!({ "message_ids": [id], "remove_label_ids": ["INBOX"] });
    match screen_proposal(MAIL_LABEL_TOOLS[0], &args, source).await {
        None => "archive_eligible".into(),
        Some(body) => {
            let body: Value = serde_json::from_str(&body).expect("json");
            body["messages"][0]["decision"]
                .as_str()
                .unwrap_or_default()
                .to_string()
        }
    }
}

/// (c) The four cases of the rule's table, now through the provider source.
#[tokio::test]
async fn the_four_cases_hold_through_the_real_source() {
    let mailbox = Arc::new(Mailbox::default());
    for (id, msg) in [
        ("outage", fyi()),
        ("promo", promo()),
        ("sign", signature_due()),
        ("cut", incomplete()),
    ] {
        mailbox.put(ACCT_A, id, msg);
    }
    let src = source(bound_to(ACCT_A), &mailbox);
    for (id, want) in [
        ("outage", "keep"),
        // #13772: no content makes a message eligible; a promo is review.
        ("promo", "review"),
        ("sign", "keep"),
        ("cut", "review"),
    ] {
        assert_eq!(decision(&src, id).await, want, "{id}");
    }
    assert_eq!(
        decision(&src, "absent").await,
        "review",
        "an unread message"
    );
}

/// Each fact names the provider field it rests on.
#[test]
fn each_fact_records_its_provider_field() {
    let fields = |msg: &ProviderMessage, fact: Fact| -> Vec<String> {
        build_facts(msg)
            .provenance
            .into_iter()
            .filter(|p| p.fact == fact)
            .map(|p| p.field)
            .collect()
    };
    let p = promo();
    // #13772: code never asserts "no action"; a routine promo records none.
    assert!(fields(&p, Fact::Action).is_empty());
    assert!(fields(&p, Fact::Important).is_empty());
    let by_headers = promo_by_headers("Your order", "Thanks for shopping.");
    assert!(
        fields(&by_headers, Fact::Action).is_empty(),
        "headers alone set action"
    );
    assert!(fields(&by_headers, Fact::Important).is_empty());
    assert_eq!(fields(&p, Fact::Preview), ["preview:complete"]);
    assert_eq!(
        fields(&p, Fact::Evidence),
        [
            "label:CATEGORY_PROMOTIONS",
            "header:List-Unsubscribe",
            "header:Precedence=bulk"
        ]
    );
    assert_eq!(fields(&fyi(), Fact::Important), ["label:IMPORTANT"]);
    assert_eq!(
        fields(&signature_due(), Fact::Action),
        ["preview:phrase:please sign"]
    );
    // A plain message code cannot place: both stay unknown, no evidence.
    let plain = ProviderMessage {
        label_ids: labels(&["INBOX"]),
        preview: "Lunch next week?".into(),
        preview_complete: true,
        ..ProviderMessage::default()
    };
    assert!(fields(&plain, Fact::Action).is_empty());
    assert!(fields(&plain, Fact::Evidence).is_empty());
}

/// (a) The same synthetic id is a promo in one account and an important FYI
/// in the other. Neither the facts nor the decision cross accounts, through
/// the source and through the ask wrapper.
#[tokio::test]
async fn facts_and_decisions_never_cross_accounts() {
    let mailbox = Arc::new(Mailbox::default());
    mailbox.put(ACCT_A, "msg-1", promo());
    mailbox.put(ACCT_B, "msg-1", fyi());
    let switch = Arc::new(Switch(Mutex::new(ACCT_A.into())));
    let src = Arc::new(source(Arc::clone(&switch) as SharedBinding, &mailbox));

    assert_eq!(decision(&*src, "msg-1").await, "review");
    let a_first = src.record(ACCT_A, "msg-1").expect("A record");
    *switch.0.lock().expect("switch") = ACCT_B.into();
    assert_eq!(
        decision(&*src, "msg-1").await,
        "keep",
        "A's record was reused for B"
    );
    // #13772 fix round: B's facts sit beside A's, under their own account;
    // a record slot without the account would have replaced A's.
    let a_kept = src.record(ACCT_A, "msg-1").expect("A record after B");
    assert_eq!(a_kept.key.account, ACCT_A, "B's record took A's slot");
    assert_eq!(a_kept.built_at, a_first.built_at, "A's record was replaced");
    *switch.0.lock().expect("switch") = ACCT_A.into();
    assert_eq!(decision(&*src, "msg-1").await, "review");
    let a_again = src.record(ACCT_A, "msg-1").expect("A record");
    assert_eq!(
        a_again.built_at, a_first.built_at,
        "A was rebuilt, not reused"
    );

    let a = src.record(ACCT_A, "msg-1").expect("A record");
    let b = src.record(ACCT_B, "msg-1").expect("B record");
    assert_eq!(
        (a.key.account.as_str(), b.key.account.as_str()),
        (ACCT_A, ACCT_B)
    );
    assert_ne!(a.key.preview_digest, b.key.preview_digest);
    assert_eq!(b.built.facts, build_facts(&fyi()).facts);

    // Through the ask wrapper: each account gets its own decision (keep
    // for B's FYI, review for A's promo); nothing runs or is proposed.
    for (account, decision, recorded) in [(ACCT_B, "keep", 0), (ACCT_A, "review", 0)] {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = instance(&tmp);
        let binding = Arc::new(Switch(Mutex::new(account.into()))) as SharedBinding;
        let facts = Arc::new(source(Arc::clone(&binding), &mailbox));
        let (registry, calls) = label_registry();
        let wrapped = wrap_with_facts(registry, &home, "ta-ask:test", binding, facts);
        let args = json!({ "message_ids": ["msg-1"], "remove_label_ids": ["INBOX"] });
        let (out, ran) = call_wrapped(wrapped, calls, args).await;
        assert!(ran.is_empty(), "{account}: the archive ran");
        let body: Value = serde_json::from_str(out.content()).expect("json body");
        assert_eq!(body["status"], "not_proposed", "{account}: {body}");
        assert_eq!(
            body["messages"][0]["decision"], decision,
            "{account}: {body}"
        );
        assert_eq!(records(&home).len(), recorded, "{account}");
    }
}

/// (b) An unchanged preview reuses its record; a changed one is rechecked
/// and decided on the new content.
#[tokio::test]
async fn a_changed_preview_forces_a_recheck() {
    let mailbox = Arc::new(Mailbox::default());
    mailbox.put(ACCT_A, "m", promo());
    let src = source(bound_to(ACCT_A), &mailbox);
    assert_eq!(decision(&src, "m").await, "review");
    let first = src.record(ACCT_A, "m").expect("record");
    assert_eq!(decision(&src, "m").await, "review");
    let again = src.record(ACCT_A, "m").expect("record");
    assert_eq!(
        first.built_at, again.built_at,
        "an unchanged preview was rebuilt"
    );

    let changed = ProviderMessage {
        preview: "Spring sale. Your refund is not yet confirmed.".into(),
        ..promo()
    };
    mailbox.put(ACCT_A, "m", changed.clone());
    assert_eq!(decision(&src, "m").await, "keep");
    let rechecked = src.record(ACCT_A, "m").expect("record");
    assert_eq!(rechecked.key.preview_digest, preview_digest(&changed));
    assert_ne!(rechecked.key.preview_digest, first.key.preview_digest);
    assert_eq!(mailbox.reads.load(Ordering::SeqCst), 3, "each call reads");
    // A label boundary moved inside the list hashes differently.
    let split = ProviderMessage {
        label_ids: labels(&["IN", "BOX"]),
        ..promo()
    };
    let joined = ProviderMessage {
        label_ids: labels(&["INBOX"]),
        ..promo()
    };
    assert_ne!(preview_digest(&split), preview_digest(&joined));
}

/// (b) A stale or mismatched record gives Review, and a held eligible record
/// is never used when the provider cannot be read.
#[tokio::test]
async fn a_stale_or_mismatched_record_gives_review() {
    let msg = promo();
    let key = RecordKey {
        account: ACCT_A.into(),
        message_id: "m".into(),
        preview_digest: preview_digest(&msg),
    };
    let now = Instant::now();
    let old = now
        .checked_sub(Duration::from_secs(3600))
        .expect("an hour ago");
    let record = |key: RecordKey, at: Instant| Record {
        key,
        built: build_facts(&msg),
        built_at: at,
    };
    let max = Duration::from_secs(300);
    assert!(check_record(&record(key.clone(), now), &key, now, max).is_ok());
    let other_account = RecordKey {
        account: ACCT_B.into(),
        ..key.clone()
    };
    let other_preview = RecordKey {
        preview_digest: "0".repeat(64),
        ..key.clone()
    };
    for (held, why) in [
        (record(key.clone(), old), "the facts are stale"),
        (
            record(other_account, now),
            "the facts were built for another account",
        ),
        (
            record(other_preview, now),
            "the message changed since its facts were built",
        ),
    ] {
        let got = check_record(&held, &key, now, max).expect_err("not usable");
        assert_eq!(got, Decision::Review(why));
    }

    let mailbox = Arc::new(Mailbox::default());
    let src = source(bound_to(ACCT_A), &mailbox);
    src.insert_record(record(key.clone(), now));
    mailbox.down.store(true, Ordering::SeqCst);
    assert_eq!(decision(&src, "m").await, "review");
}

/// A gworkspace read tool that answers one Gmail message and records args.
struct FakeRead(Arc<Mutex<Vec<Value>>>, Value);

#[async_trait]
impl ToolExecutor for FakeRead {
    fn name(&self) -> &str {
        static NAME: std::sync::LazyLock<String> =
            std::sync::LazyLock::new(|| composed_name(GWORKSPACE_SERVER, READ_MESSAGE_TOOL));
        &NAME
    }
    fn schema(&self) -> Value {
        json!({ "type": "function", "function": { "name": composed_name(GWORKSPACE_SERVER, READ_MESSAGE_TOOL),
                "parameters": { "type": "object" } } })
    }
    async fn execute(&self, args: Value) -> ToolResult {
        self.0.lock().expect("calls").push(args);
        ToolResult::ok(self.1.to_string())
    }
}

/// A Gmail `format=full` message for the promo, body inline.
fn gmail_promo() -> Value {
    let body = URL_SAFE_NO_PAD.encode("Spring sale: 20% off garden tools this weekend.");
    json!({
        "id": "msg-1",
        "labelIds": ["INBOX", "CATEGORY_PROMOTIONS"],
        "snippet": "Spring sale",
        "payload": {
            "mimeType": "multipart/alternative",
            "headers": [
                { "name": "From", "value": "deals@shop.example.net" },
                { "name": "Subject", "value": "Spring sale: 20% off this weekend" },
                { "name": "List-Unsubscribe", "value": "<mailto:u@shop.example.net>" },
                { "name": "Precedence", "value": "bulk" }
            ],
            "parts": [ { "mimeType": "text/plain", "body": { "data": body } } ]
        }
    })
}

#[test]
fn a_gmail_message_parses_labels_headers_and_preview() {
    let msg = parse_gmail_message(&gmail_promo()).expect("a message");
    assert_eq!(msg.label_ids, labels(&["INBOX", "CATEGORY_PROMOTIONS"]));
    assert!(msg.headers.contains(&("Precedence".into(), "bulk".into())));
    assert_eq!(
        msg.preview,
        "Spring sale: 20% off garden tools this weekend."
    );
    assert!(msg.preview_complete);
    let snippet_only = json!({ "id": "x", "snippet": "Hello", "payload": {} });
    let msg = parse_gmail_message(&snippet_only).expect("a message");
    assert!(!msg.preview_complete);
    assert_eq!(build_facts(&msg).facts.preview, Preview::Truncated);
    assert!(parse_gmail_message(&json!({ "error": "x" })).is_none());
}

/// The ask path's source reads through the loaded gworkspace tool as the
/// bound account; with no bound account it holds no facts.
#[tokio::test]
async fn the_ask_path_uses_provider_facts_only_with_a_bound_account() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let mut loaded = ToolRegistry::new();
    loaded.register(Arc::new(FakeRead(Arc::clone(&calls), gmail_promo())));
    let bound = facts_for(&loaded, bound_to(ACCT_A), "izzie");
    // #13772: read as the bound account; a promo still answers review.
    assert_eq!(decision(&*bound, "msg-1").await, "review");
    let seen = calls.lock().expect("calls").clone();
    assert_eq!(
        seen,
        [json!({ "account": ACCT_A, "message_id": "msg-1", "raw": true })]
    );

    let none = facts_for(&loaded, unbound(), "izzie");
    assert_eq!(decision(&*none, "msg-1").await, "review");
    assert_eq!(
        calls.lock().expect("calls").len(),
        1,
        "an unbound source read mail"
    );
}

/// The gworkspace read tool as it answers since #14446: Gmail's own JSON on
/// `raw: true`, else the decoded text with no body parts.
struct DecodingRead(Value);

#[async_trait]
impl ToolExecutor for DecodingRead {
    fn name(&self) -> &str {
        static NAME: std::sync::LazyLock<String> =
            std::sync::LazyLock::new(|| composed_name(GWORKSPACE_SERVER, READ_MESSAGE_TOOL));
        &NAME
    }
    fn schema(&self) -> Value {
        json!({ "type": "function", "function": { "name": self.name(),
                "parameters": { "type": "object" } } })
    }
    async fn execute(&self, args: Value) -> ToolResult {
        let mut msg = self.0.clone();
        if args["raw"] != true {
            msg["payload"] = json!({ "headers": msg["payload"]["headers"] });
            msg["unencoded_text"] = json!("Spring sale");
        }
        ToolResult::ok(msg.to_string())
    }
}

/// #14446: the archive check still reads the whole message, also one far over
/// the size a model is sent: every part is read, so the preview is complete.
#[tokio::test]
async fn the_archive_check_reads_the_whole_message_after_the_decode() {
    let mut mail = gmail_promo();
    let html = format!("<p>{}</p>", "sale ".repeat(20 * 1024));
    let html = json!({ "mimeType": "text/html", "body": { "data": URL_SAFE_NO_PAD.encode(html) } });
    mail["payload"]["parts"]
        .as_array_mut()
        .expect("parts")
        .push(html);
    assert!(mail.to_string().len() > crate::ask::tool_fence::MAX_TOOL_RESULT_BYTES);
    let mut loaded = ToolRegistry::new();
    loaded.register(Arc::new(DecodingRead(mail)));
    let source = facts_for(&loaded, bound_to(ACCT_A), "izzie");
    let facts = source.facts("msg-1").await.expect("facts");
    assert_eq!(facts.preview, Preview::Complete);
}

/// An approve runner over the synthetic mailbox that counts its runs.
pub(super) struct MailRunner {
    pub(super) mailbox: Arc<Mailbox>,
    pub(super) runs: Mutex<Vec<Value>>,
}

#[async_trait]
impl ActionRunner for MailRunner {
    async fn run(&self, _home: &AssistantHome, action: &StoredAction) -> ToolResult {
        self.runs.lock().expect("runs").push(action.args.clone());
        ToolResult::ok("archived")
    }

    fn bound_account(&self, _home: &AssistantHome) -> Result<String, String> {
        Ok(ACCT_A.to_string())
    }

    async fn mail_reader(&self, _home: &AssistantHome) -> Option<Arc<dyn MailReader>> {
        Some(Arc::clone(&self.mailbox) as Arc<dyn MailReader>)
    }
}

/// A test source that calls every message A reads archive-eligible, with
/// its real digest. No production source does (#13772); it stands in for a
/// later one so the approval-time recheck can be reached.
pub(super) struct EligibleAsRead(pub(super) Arc<Mailbox>);

#[async_trait]
impl MessageFactsSource for EligibleAsRead {
    async fn facts(&self, id: &str) -> Option<MessageFacts> {
        self.facts_with_digest(id).await.map(|(f, _)| f)
    }

    async fn facts_with_digest(&self, id: &str) -> Option<(MessageFacts, Option<Evaluated>)> {
        let msg = self.0.read(ACCT_A, id).await.ok()?;
        let facts = MessageFacts {
            action: Signal::No,
            important: Signal::No,
            preview: Preview::Complete,
            basis: vec![Basis::MailHeaders],
            transaction: Transaction::NotMentioned,
        };
        let evaluated = Evaluated {
            account: ACCT_A.into(),
            digest: preview_digest(&msg),
            shown: shown_of(&msg),
        };
        Some((facts, Some(evaluated)))
    }
}

/// Propose an archive of `id` through the ask wrapper over `mailbox` as A;
/// answer the pending id.
async fn propose_archive(home: &AssistantHome, mailbox: &Arc<Mailbox>, id: &str) -> String {
    let binding = bound_to(ACCT_A);
    let facts = Arc::new(EligibleAsRead(Arc::clone(mailbox)));
    let (registry, calls) = label_registry();
    let wrapped = wrap_with_facts(registry, home, "ta-ask:test", binding, facts);
    let args = json!({ "message_ids": [id], "remove_label_ids": ["INBOX"] });
    let (out, ran) = call_wrapped(wrapped, calls, args).await;
    assert!(ran.is_empty(), "the proposal ran");
    let body: Value = serde_json::from_str(out.content()).expect("json body");
    assert_eq!(body["status"], "pending_approval", "{body}");
    body["id"].as_str().expect("id").to_string()
}

/// #13772 fix round: a promo proposed and approved, then changed into an
/// important FYI before the run, is re-read and does not run. An unchanged
/// promo does not run either: the rebuilt facts are never eligible.
#[tokio::test]
async fn a_message_changed_after_approval_does_not_run() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let mailbox = Arc::new(Mailbox::default());
    mailbox.put(ACCT_A, "msg-1", promo());
    mailbox.put(ACCT_A, "msg-2", promo());
    let changed = propose_archive(&home, &mailbox, "msg-1").await;
    let kept = propose_archive(&home, &mailbox, "msg-2").await;
    mailbox.put(ACCT_A, "msg-1", fyi());
    let runner = MailRunner {
        mailbox: Arc::clone(&mailbox),
        runs: Mutex::new(Vec::new()),
    };
    let gate = TestGate::granted();

    let step = approve_action_step(&home, &changed, true, &gate.gate(), &runner).await;
    let Err(ActionError::ToolFailed { error, .. }) = step else {
        panic!("the changed message ran or failed otherwise: {step:?}");
    };
    let body: Value = serde_json::from_str(&error).expect("json review");
    assert_eq!(body["status"], "not_run", "{body}");
    assert_eq!(body["messages"][0]["id"], "msg-1", "{body}");
    assert_eq!(body["messages"][0]["decision"], "review", "{body}");
    assert_eq!(
        body["messages"][0]["reason"],
        "the message changed since the proposal"
    );
    assert!(
        runner.runs.lock().expect("runs").is_empty(),
        "the archive ran"
    );

    let step = approve_action_step(&home, &kept, true, &gate.gate(), &runner).await;
    let Err(ActionError::ToolFailed { error, .. }) = step else {
        panic!("the unchanged promo ran or failed otherwise: {step:?}");
    };
    let body: Value = serde_json::from_str(&error).expect("json review");
    assert_eq!(
        body["messages"][0]["reason"],
        "the message is no longer archive-eligible"
    );
    assert!(
        runner.runs.lock().expect("runs").is_empty(),
        "the archive ran"
    );
}

/// The recheck refuses a run with no recorded check, another account, no
/// reader or a failed re-read; a call that is not a label call passes.
#[tokio::test]
async fn an_approved_run_with_no_recorded_check_or_reader_does_not_run() {
    let tool = MAIL_LABEL_TOOLS[0];
    let args = json!({ "message_ids": ["m"], "remove_label_ids": ["INBOX"] });
    let check = FactsCheck {
        account: ACCT_A.into(),
        digests: [("m".to_string(), preview_digest(&promo()))].into(),
        shown: Default::default(),
        item: None,
    };
    let mailbox = Mailbox::default();
    mailbox.put(ACCT_A, "m", promo());
    let reason = |r: Result<(), String>| -> String {
        let body: Value = serde_json::from_str(&r.expect_err("refused")).expect("json");
        assert_eq!(body["messages"][0]["decision"], "review", "{body}");
        body["messages"][0]["reason"]
            .as_str()
            .unwrap_or_default()
            .to_string()
    };
    // #13772: an unchanged promo matches its digest but is never eligible.
    let same = recheck_approved(tool, &args, Some(&check), Ok(ACCT_A.into()), Some(&mailbox));
    assert_eq!(
        reason(same.await),
        "the message is no longer archive-eligible"
    );
    let none = recheck_approved(tool, &args, None, Ok(ACCT_A.into()), Some(&mailbox)).await;
    assert_eq!(reason(none), "no facts were recorded with the proposal");
    let other = recheck_approved(tool, &args, Some(&check), Ok(ACCT_B.into()), Some(&mailbox));
    assert_eq!(
        reason(other.await),
        "the account is not the one the proposal was checked for"
    );
    let unread = "the message could not be read again before the run";
    let no_reader = recheck_approved(tool, &args, Some(&check), Ok(ACCT_A.into()), None);
    assert_eq!(reason(no_reader.await), unread);
    mailbox.down.store(true, Ordering::SeqCst);
    let down = recheck_approved(tool, &args, Some(&check), Ok(ACCT_A.into()), Some(&mailbox));
    assert_eq!(reason(down.await), unread);
    let empty = json!({});
    let plain = recheck_approved("own_tasks", &empty, None, Err("x".into()), None);
    assert_eq!(plain.await, Ok(()));
}

/// A message that looks like a promo by headers and category alone.
fn promo_by_headers(subject: &str, body: &str) -> ProviderMessage {
    ProviderMessage {
        label_ids: labels(&["INBOX", "CATEGORY_PROMOTIONS"]),
        headers: headers(&[
            ("From", "notices@airline.example.net"),
            ("Subject", subject),
            (
                "List-Unsubscribe",
                "<mailto:unsubscribe@airline.example.net>",
            ),
            ("Precedence", "bulk"),
        ]),
        preview: body.into(),
        preview_complete: true,
        other_text: Some(String::new()),
    }
}

/// Decide one message held under account A.
async fn decide_one(msg: ProviderMessage) -> String {
    let mailbox = Arc::new(Mailbox::default());
    mailbox.put(ACCT_A, "m", msg);
    decision(&source(bound_to(ACCT_A), &mailbox), "m").await
}

/// #13772 control (Architect relay): promotions category, `Precedence:
/// bulk` and `List-Unsubscribe` with an action in subject and body are
/// never archive-eligible; only review or keep is acceptable.
#[tokio::test]
async fn a_header_promo_asking_for_action_is_not_eligible() {
    let got = decide_one(promo_by_headers(
        "Action required: flight cancelled",
        "Choose a new departure by noon.",
    ))
    .await;
    assert!(got == "review" || got == "keep", "flight cancelled: {got}");
}

/// #13772 control: the same header promo signals with a neutral subject
/// and an important body are never archive-eligible.
#[tokio::test]
async fn a_header_promo_carrying_a_service_notice_is_not_eligible() {
    let got = decide_one(promo_by_headers(
        "Service notice",
        "Water will be shut off tomorrow from 9 to 5.",
    ))
    .await;
    assert!(got == "review" || got == "keep", "water shut off: {got}");
}

/// #13772 (delta critic): promo-looking messages that hide an important item.
/// Keyword absence never proves "nothing important", so each must answer
/// review or keep; none may be archive-eligible.
#[tokio::test]
async fn promo_messages_hiding_an_important_item_are_never_eligible() {
    let cases = [
        (
            "suspended",
            "Sale ends: your account will be suspended",
            "Sale ends tonight, 20% off. Your account will be suspended unless billing is updated.",
        ),
        (
            "card",
            "20% off receipt",
            "Thanks for your 20% off order. Your card charge failed.",
        ),
        (
            "sign-in",
            "Weekly newsletter",
            "Newsletter: unusual sign-in detected, reset your password.",
        ),
        (
            "invoice",
            "Sale: your invoice is due",
            "Sale items shipped. Your invoice is due.",
        ),
        (
            "delivery",
            "Newsletter",
            "Newsletter update: delivery failed for your parcel.",
        ),
    ];
    let mut eligible = Vec::new();
    for (name, subject, body) in cases {
        let got = decide_one(promo_by_headers(subject, body)).await;
        if got != "review" && got != "keep" {
            eligible.push(format!("{name}: {got}"));
        }
    }
    assert!(eligible.is_empty(), "eligible: {eligible:?}");
}

/// #13772: even a fully routine promo (sale in subject and body, bulk
/// headers, promotions category) goes to the owner as review; no content
/// makes a message archive-eligible in this release.
#[tokio::test]
async fn a_fully_routine_promo_goes_to_review() {
    let got = decide_one(promo()).await;
    assert_eq!(got, "review", "routine promo");
}

#[tokio::test]
async fn gmail_archive_requires_manual_review_and_unchanged_inbox_mail() {
    use crate::ask::archive_eligibility::screen_call;
    use crate::ask::tools::gmail_archive::NAME;
    let mailbox = Arc::new(Mailbox::default());
    let facts = source(bound_to(ACCT_A), &mailbox);
    let args = json!({"message_ids":["abc"]});
    assert!(screen_call(NAME, &args, &facts).await.is_err());
    mailbox.put(ACCT_A, "abc", promo());
    assert_eq!(decision(&facts, "abc").await, "review");
    // #13772 (Architect ruling): an unknown promo is a single-message
    // manual review only; two of them in one selection are refused.
    mailbox.put(ACCT_A, "def", promo());
    let two = json!({"message_ids":["abc","def"]});
    let refused = screen_call(NAME, &two, &facts)
        .await
        .expect_err("two unknowns");
    assert!(refused.contains("one message at a time"), "{refused}");
    let check = screen_call(NAME, &args, &facts).await.unwrap().unwrap();
    assert!(
        recheck_approved(
            NAME,
            &args,
            Some(&check),
            Ok(ACCT_A.into()),
            Some(&*mailbox)
        )
        .await
        .is_ok()
    );
    assert!(
        recheck_approved(
            NAME,
            &args,
            Some(&check),
            Ok(ACCT_B.into()),
            Some(&*mailbox)
        )
        .await
        .is_err()
    );
    mailbox.put(
        ACCT_A,
        "abc",
        ProviderMessage {
            preview_complete: false,
            ..promo()
        },
    );
    assert!(
        recheck_approved(
            NAME,
            &args,
            Some(&check),
            Ok(ACCT_A.into()),
            Some(&*mailbox)
        )
        .await
        .is_err()
    );
    assert!(screen_call(NAME, &args, &facts).await.is_err());
    mailbox.put(
        ACCT_A,
        "abc",
        ProviderMessage {
            label_ids: labels(&["IMPORTANT", "INBOX"]),
            ..promo()
        },
    );
    assert!(screen_call(NAME, &args, &facts).await.is_err());
}
