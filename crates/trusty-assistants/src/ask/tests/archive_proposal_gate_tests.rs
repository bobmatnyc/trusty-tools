//! Archive and label proposals through the approved-write wrapper (#13772).
//!
//! Why: the wrapper is the one place a proposal enters the owner-approval
//! step, so an archive of an important FYI must stop there. Uses only the
//! wrapper's public surface, so the regression test also runs on the commit
//! before the fix. No MCP server, mailbox or model is reached: the inner
//! label tool is a counting fake.
//! Test: this module IS the test surface.

use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use trusty_code::tools::{ToolRegistry, ToolResult};

use super::approved_write_tests::CountingWrite;
use super::{bound_to, instance};
use crate::ask::owner_turns::in_turn;
use crate::ask::owner_turns::test_support::engine_turn;
use crate::ask::tools::approved_write::store::{ActionRecord, store_path};
use crate::ask::tools::approved_write::wrap;
use crate::assistants::AssistantHome;
use crate::handoff::ledger::LockedJsonl;

/// The plain-ask thread of the test instance `izzie`.
const THREAD: &str = "ta-ask:izzie";

/// The gworkspace label tool as the ask registry names it.
pub(super) const LABEL_TOOL: &str = "mcp__gworkspace__modify_gmail_messages";

/// A registry holding only the counting label fake, and its call record.
pub(super) fn label_registry() -> (ToolRegistry, Arc<Mutex<Vec<Value>>>) {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(CountingWrite {
        name: LABEL_TOOL,
        calls: Arc::clone(&calls),
    }));
    (registry, calls)
}

/// Call the label tool of the already wrapped `wrapped` with `args` in an
/// owner turn; answer the result and the inner tool's call record.
pub(super) async fn call_wrapped(
    wrapped: ToolRegistry,
    calls: Arc<Mutex<Vec<Value>>>,
    args: Value,
) -> (ToolResult, Vec<Value>) {
    let out = in_turn(
        engine_turn(THREAD, None),
        wrapped.dispatch(LABEL_TOOL, args),
    )
    .await;
    let seen = calls.lock().expect("calls").clone();
    (out, seen)
}

/// The label tool behind [`wrap`], the ask path's own wrapping, called with
/// `args`.
async fn archive(home: &AssistantHome, args: Value) -> (ToolResult, Vec<Value>) {
    let (registry, calls) = label_registry();
    let wrapped = wrap(registry, home, "ta-ask:test", bound_to("acct-a"));
    call_wrapped(wrapped, calls, args).await
}

/// Every pending-action line of `home`; none when the store was never made.
pub(super) fn records(home: &AssistantHome) -> Vec<ActionRecord> {
    let path = store_path(home);
    if !path.exists() {
        return Vec::new();
    }
    LockedJsonl::<ActionRecord>::open_blocking(&path)
        .expect("open store")
        .records()
        .to_vec()
}

/// An archive (remove `INBOX`) of message `id`, carrying `facts` the model
/// wrote into the call.
pub(super) fn archive_args(id: &str, facts: Value) -> Value {
    json!({
        "message_ids": [id],
        "remove_label_ids": ["INBOX"],
        "message_facts": { id: facts },
    })
}

/// #13772 regression: the roles proposed archiving an important FYI and no
/// code stopped it. The call is neither run nor recorded as a proposal; with
/// no code-built facts it answers `review` with the reason.
#[tokio::test]
async fn an_archive_proposal_for_an_important_fyi_is_not_presented_as_archive() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let fyi = json!({ "action": "no", "important": "yes", "preview": "complete",
                      "basis": ["model_judgement"] });
    let (out, ran) = archive(&home, archive_args("fyi-1", fyi)).await;
    assert!(
        ran.is_empty(),
        "the archive ran: {ran:?} -> {}",
        out.content()
    );
    assert!(
        records(&home).is_empty(),
        "an archive proposal was recorded"
    );
    assert!(out.is_error(), "{}", out.content());
    let body: Value = serde_json::from_str(out.content()).expect("json body");
    assert_eq!(body["status"], "not_proposed", "{body}");
    assert_eq!(body["messages"][0]["id"], "fyi-1");
    assert_eq!(body["messages"][0]["decision"], "review");
    assert_eq!(
        body["messages"][0]["reason"],
        "no facts were built from the message by code"
    );
}
