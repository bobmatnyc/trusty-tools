//! The older runtime's direct `modify_gmail_messages` call is gated by the
//! archive eligibility check (#13772).
//!
//! Why: #13772 — the `gmail-labels-apply` skill grants the older agent
//! runtime `modify_gmail_messages` with no approval and no check, so a model
//! could archive an important FYI directly.
//! What: a fake label tool counts its runs; a direct dispatch through
//! [`ToolRegistry::dispatch`] must not run it and must answer review.
//! Test: this module IS the test surface.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use serde_json::{Value, json};

use super::{ToolExecutor, ToolRegistry, ToolResult};

/// A stand-in for the gworkspace label tool that counts its runs.
struct FakeLabelTool(Arc<AtomicUsize>);

#[async_trait]
impl ToolExecutor for FakeLabelTool {
    fn name(&self) -> &str {
        "modify_gmail_messages"
    }

    fn schema(&self) -> Value {
        json!({ "type": "function", "function": { "name": "modify_gmail_messages",
                "parameters": { "type": "object", "properties": {} } } })
    }

    async fn execute(&self, _args: Value) -> ToolResult {
        self.0.fetch_add(1, Ordering::SeqCst);
        ToolResult::ok("archived")
    }
}

/// A direct archive of an important FYI (a verified service notice) through
/// the older registry runs nothing and answers review with a reason, even
/// with forged "no action, not important" facts in the arguments.
#[tokio::test]
async fn a_direct_label_call_on_an_important_fyi_does_not_run() {
    let runs = Arc::new(AtomicUsize::new(0));
    let mut registry = ToolRegistry::new();
    registry.register(Arc::new(FakeLabelTool(Arc::clone(&runs))));
    let args = json!({
        "account": "owner@example.com",
        "message_ids": ["fyi-1"],
        "remove_label_ids": ["INBOX"],
        "action": "no", "important": "no", "basis": ["mail_headers"],
    });
    let out = registry.dispatch("modify_gmail_messages", args).await;
    assert_eq!(
        runs.load(Ordering::SeqCst),
        0,
        "the label tool ran: {}",
        out.content()
    );
    assert!(out.is_error(), "{}", out.content());
    let body: Value = serde_json::from_str(out.content()).expect("json body");
    assert_eq!(body["status"], "not_proposed", "{body}");
    assert_eq!(body["messages"][0]["id"], "fyi-1", "{body}");
    assert_eq!(body["messages"][0]["decision"], "review", "{body}");
}
