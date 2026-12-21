//! The archive-eligibility rule and its proposal screen (#13772).
//!
//! Why: the rule is pure, so its table is built from message facts alone, with
//! no mailbox, model or daemon.
//! Test: this module IS the test surface.

use serde_json::{Value, json};

use crate::ask::archive_eligibility::{
    Basis, Decision, MAIL_LABEL_TOOLS, MessageFacts, Preview, Signal, archive_eligibility,
    is_archive_or_label, screen_proposal,
};
use crate::ask::tools::approved_write::is_gated_write;

/// The facts of a frequent-sender promo: the one eligible baseline.
fn promo() -> MessageFacts {
    MessageFacts {
        action: Signal::No,
        important: Signal::No,
        preview: Preview::Complete,
        basis: vec![Basis::SenderHistory, Basis::MailHeaders],
    }
}

/// The four named cases, then the promo with each single condition failing.
#[test]
fn the_four_cases_and_each_failing_condition() {
    use Decision::{ArchiveEligible, Keep, Review};
    let rows: Vec<(&str, MessageFacts, Decision)> = vec![
        (
            "verified service interruption",
            MessageFacts {
                important: Signal::Yes,
                ..promo()
            },
            Keep("it carries information the owner needs"),
        ),
        ("frequent-sender promo", promo(), ArchiveEligible),
        (
            "signature due",
            MessageFacts {
                action: Signal::Yes,
                important: Signal::Unknown,
                ..promo()
            },
            Keep("it asks the owner to act"),
        ),
        (
            "incomplete preview",
            MessageFacts {
                preview: Preview::Truncated,
                ..promo()
            },
            Review("the preview is incomplete"),
        ),
        // Each single condition failing, from the eligible promo.
        (
            "action present",
            MessageFacts {
                action: Signal::Yes,
                ..promo()
            },
            Keep("it asks the owner to act"),
        ),
        (
            "action unknown",
            MessageFacts {
                action: Signal::Unknown,
                ..promo()
            },
            Review("whether it asks for an action is unknown"),
        ),
        (
            "importance unknown",
            MessageFacts {
                important: Signal::Unknown,
                ..promo()
            },
            Review("whether it carries important information is unknown"),
        ),
        (
            "content not read",
            MessageFacts {
                preview: Preview::Missing,
                ..promo()
            },
            Review("the message content was not read"),
        ),
        (
            "no evidence",
            MessageFacts {
                basis: vec![],
                ..promo()
            },
            Review("only a model or keyword guess supports archiving it"),
        ),
        (
            "model guess only",
            MessageFacts {
                basis: vec![Basis::ModelJudgement],
                ..promo()
            },
            Review("only a model or keyword guess supports archiving it"),
        ),
        (
            "keyword and model guesses",
            MessageFacts {
                basis: vec![Basis::KeywordMatch, Basis::ModelJudgement],
                ..promo()
            },
            Review("only a model or keyword guess supports archiving it"),
        ),
        (
            "nothing known",
            MessageFacts::default(),
            Review("the message content was not read"),
        ),
    ];
    for (name, facts, want) in rows {
        assert_eq!(archive_eligibility(&facts), want, "row `{name}`");
    }
}

/// A label tool by name, a label action, or a label key marks the call; the
/// label tools are gated writes, so the wrapper sees them.
#[test]
fn label_calls_are_detected_by_name_action_or_label_keys() {
    for tool in MAIL_LABEL_TOOLS {
        assert!(is_archive_or_label(tool, &json!({})), "{tool}");
        assert!(is_gated_write(tool), "{tool} is wrapped");
    }
    assert!(is_archive_or_label(
        "other",
        &json!({ "action": "archive" })
    ));
    assert!(is_archive_or_label(
        "other",
        &json!({ "remove_label_ids": ["INBOX"] })
    ));
    assert!(!is_archive_or_label(
        "other",
        &json!({ "action": "create" })
    ));
}

/// A label call with the promo's facts for `ids`, plus `extra` facts.
fn call(ids: &[&str], extra: Value) -> Value {
    let mut facts = serde_json::Map::new();
    for id in ids {
        facts.insert(
            (*id).to_string(),
            json!({ "action": "no", "important": "no", "preview": "complete",
                    "basis": ["sender_history"] }),
        );
    }
    if let Value::Object(more) = extra {
        facts.extend(more);
    }
    json!({ "message_ids": ids, "remove_label_ids": ["INBOX"], "message_facts": facts })
}

/// Only a call whose every message is eligible passes; anything else answers
/// each message's decision and reason.
#[test]
fn screen_passes_only_an_all_eligible_label_call() {
    let tool = MAIL_LABEL_TOOLS[0];
    assert_eq!(screen_proposal(tool, &call(&["p1", "p2"], json!({}))), None);
    assert_eq!(
        screen_proposal("own_tasks", &json!({ "action": "create" })),
        None,
        "not a label call"
    );

    let mixed = call(
        &["p1", "fyi"],
        json!({ "fyi": { "action": "no", "important": "yes", "preview": "complete",
                         "basis": ["model_judgement"] } }),
    );
    let body: Value =
        serde_json::from_str(&screen_proposal(tool, &mixed).expect("refused")).expect("json");
    assert_eq!(body["status"], "not_proposed");
    assert_eq!(body["messages"][0]["decision"], "archive_eligible");
    assert_eq!(body["messages"][1]["decision"], "keep");
    assert_eq!(
        body["messages"][1]["reason"],
        "it carries information the owner needs"
    );

    for (args, reason) in [
        (
            json!({ "message_ids": ["x"], "remove_label_ids": ["INBOX"] }),
            "no message facts were supplied",
        ),
        (
            json!({ "message_ids": ["x"], "remove_label_ids": ["INBOX"],
                    "message_facts": { "x": { "action": "maybe" } } }),
            "the message facts did not parse",
        ),
        (
            json!({ "remove_label_ids": ["INBOX"] }),
            "the call names no message",
        ),
    ] {
        let body: Value =
            serde_json::from_str(&screen_proposal(tool, &args).expect("refused")).expect("json");
        assert_eq!(body["messages"][0]["decision"], "review", "{args}");
        assert_eq!(body["messages"][0]["reason"], reason, "{args}");
    }
}
