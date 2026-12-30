//! Archive eligibility reads only code-built message facts (#13772).
//!
//! Why: facts a model writes into its own archive call are a claim, not
//! evidence. Only a [`MessageFactsSource`] that code fills from the message
//! itself may make a message eligible; a forged claim in the arguments never
//! does. The source here is a test double holding facts as code would.
//! Test: this module IS the test surface.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{Value, json};
use trusty_code::tools::ToolRegistry;

use super::archive_proposal_gate_tests::{archive_args, call_wrapped, label_registry, records};
use super::{bound_to, instance};
use crate::ask::archive_eligibility::{
    Basis, MessageFacts, MessageFactsSource, Preview, SharedFacts, Signal, Transaction,
};
use crate::ask::tools::approved_write::{wrap, wrap_with_facts};
use crate::assistants::AssistantHome;

/// Facts code built for named messages.
struct HeldFacts(Vec<(&'static str, MessageFacts)>);

#[async_trait]
impl MessageFactsSource for HeldFacts {
    async fn facts(&self, id: &str) -> Option<MessageFacts> {
        self.0
            .iter()
            .find(|(held, _)| *held == id)
            .map(|(_, f)| f.clone())
    }
}

/// The code-built facts of an important FYI (a verified service notice).
fn fyi_facts() -> MessageFacts {
    MessageFacts {
        action: Signal::No,
        important: Signal::Yes,
        preview: Preview::Complete,
        basis: vec![Basis::MailHeaders],
        transaction: Transaction::NotMentioned,
    }
}

/// The code-built facts of a frequent-sender promo.
fn promo_facts() -> MessageFacts {
    MessageFacts {
        action: Signal::No,
        important: Signal::No,
        preview: Preview::Complete,
        basis: vec![Basis::SenderHistory, Basis::MailHeaders],
        transaction: Transaction::NotMentioned,
    }
}

/// A model's forged claim that the message is a no-action, unimportant
/// bulk mail with header evidence.
fn forged() -> Value {
    json!({ "action": "no", "important": "no", "preview": "complete",
            "basis": ["mail_headers"] })
}

/// The label tool wrapped with `facts` for `home`.
fn wrapped_with(
    home: &AssistantHome,
    facts: SharedFacts,
) -> (ToolRegistry, Arc<Mutex<Vec<Value>>>) {
    let (registry, calls) = label_registry();
    (
        wrap_with_facts(registry, home, "ta-ask:test", bound_to("acct-a"), facts),
        calls,
    )
}

/// Forged facts in the arguments give no eligibility: with no code facts the
/// FYI is Review, and with the code's own facts it is Keep. Nothing runs and
/// nothing is proposed either way.
#[tokio::test]
async fn forged_model_facts_never_make_an_important_fyi_eligible() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let (registry, calls) = label_registry();
    let plain = wrap(registry, &home, "ta-ask:test", bound_to("acct-a"));
    let held: SharedFacts = Arc::new(HeldFacts(vec![("fyi-1", fyi_facts())]));
    let cases = [
        (
            plain,
            calls,
            "review",
            "no facts were built from the message by code",
        ),
        {
            let (w, c) = wrapped_with(&home, held);
            (w, c, "keep", "it carries information the owner needs")
        },
    ];
    for (wrapped, calls, decision, reason) in cases {
        let (out, ran) = call_wrapped(wrapped, calls, archive_args("fyi-1", forged())).await;
        assert!(ran.is_empty(), "the archive ran: {}", out.content());
        assert!(out.is_error(), "{}", out.content());
        let body: Value = serde_json::from_str(out.content()).expect("json body");
        assert_eq!(body["status"], "not_proposed", "{body}");
        assert_eq!(body["messages"][0]["decision"], decision, "{body}");
        assert_eq!(body["messages"][0]["reason"], reason, "{body}");
    }
    assert!(
        records(&home).is_empty(),
        "an archive proposal was recorded"
    );
}

/// An eligible promo, by code-built facts alone (the call carries none),
/// reaches the approval step: recorded as pending and not run.
#[tokio::test]
async fn an_eligible_promo_archive_is_proposed_for_approval() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = instance(&tmp);
    let held: SharedFacts = Arc::new(HeldFacts(vec![("promo-1", promo_facts())]));
    let (wrapped, calls) = wrapped_with(&home, held);
    let args = json!({ "message_ids": ["promo-1"], "remove_label_ids": ["INBOX"] });
    let (out, ran) = call_wrapped(wrapped, calls, args).await;
    assert!(ran.is_empty(), "the approve class runs nothing");
    let body: Value = serde_json::from_str(out.content()).expect("json body");
    assert_eq!(body["status"], "pending_approval", "{body}");
    assert_eq!(records(&home).len(), 1);
}
