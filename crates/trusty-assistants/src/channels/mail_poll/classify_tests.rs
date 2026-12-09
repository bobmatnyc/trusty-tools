//! The M24 direct-message rule, one table per rule (#12453).
//!
//! Why: each rule line of the owner's ruling has a named test that fails when
//! the line is removed, and two tests (`precedence_other_than_bulk_is_direct`,
//! `auto_submitted_is_direct`) fail if the rule is widened past the ruling.
//! All addresses are synthetic, at `example.com`.
//! Test: this module IS the test.

use super::*;
use serde_json::json;

/// A message resource with these labels and headers, plus fixed From and To.
fn message(labels: &[&str], headers: &[(&str, &str)]) -> Value {
    let mut list = vec![
        json!({"name": "From", "value": "sender@example.com"}),
        json!({"name": "To", "value": "owner@example.com"}),
    ];
    for (name, value) in headers {
        list.push(json!({"name": name, "value": value}));
    }
    json!({
        "id": "18c0000000000001",
        "threadId": "18c0000000000001",
        "labelIds": labels,
        "payload": {"headers": list},
    })
}

/// Assert every case's verdict, naming the case on failure.
fn check(cases: &[(&str, Value, Verdict)]) {
    for (name, input, want) in cases {
        assert_eq!(classify(input), *want, "case `{name}`");
    }
}

const fn skipped(reason: SkipReason) -> Verdict {
    Verdict::Skipped(reason)
}

#[test]
fn a_plain_message_is_direct() {
    check(&[
        ("inbox only", message(&["INBOX"], &[]), Verdict::Direct),
        (
            "inbox unread important",
            message(&["INBOX", "UNREAD", "IMPORTANT"], &[("Subject", "Lunch")]),
            Verdict::Direct,
        ),
    ]);
}

#[test]
fn a_primary_tab_message_is_direct() {
    check(&[(
        "primary tab",
        message(&["INBOX", "CATEGORY_PERSONAL", "UNREAD"], &[]),
        Verdict::Direct,
    )]);
}

#[test]
fn list_unsubscribe_is_bulk() {
    let want = skipped(SkipReason::ListUnsubscribe);
    check(&[
        (
            "with a value",
            message(
                &["INBOX"],
                &[("List-Unsubscribe", "<mailto:u@example.com>")],
            ),
            want,
        ),
        (
            "empty value",
            message(&["INBOX"], &[("List-Unsubscribe", "")]),
            want,
        ),
        (
            "no value field",
            json!({"labelIds": ["INBOX"], "payload": {"headers": [{"name": "List-Unsubscribe"}]}}),
            want,
        ),
    ]);
}

#[test]
fn list_id_is_bulk() {
    let want = skipped(SkipReason::ListId);
    check(&[
        (
            "with a value",
            message(&["INBOX"], &[("List-Id", "<team.lists.example.com>")]),
            want,
        ),
        ("empty value", message(&["INBOX"], &[("List-Id", "")]), want),
    ]);
}

#[test]
fn precedence_bulk_is_bulk() {
    let want = skipped(SkipReason::PrecedenceBulk);
    check(&[
        (
            "lower",
            message(&["INBOX"], &[("Precedence", "bulk")]),
            want,
        ),
        (
            "upper",
            message(&["INBOX"], &[("Precedence", "BULK")]),
            want,
        ),
        (
            "mixed",
            message(&["INBOX"], &[("Precedence", "Bulk")]),
            want,
        ),
        (
            "surrounding whitespace",
            message(&["INBOX"], &[("Precedence", "  bulk\t")]),
            want,
        ),
        (
            "second precedence header",
            message(
                &["INBOX"],
                &[("Precedence", "list"), ("Precedence", "bulk")],
            ),
            want,
        ),
    ]);
}

/// Fails an implementation that treats any `Precedence` header as bulk.
#[test]
fn precedence_other_than_bulk_is_direct() {
    check(&[
        (
            "list",
            message(&["INBOX"], &[("Precedence", "list")]),
            Verdict::Direct,
        ),
        (
            "junk",
            message(&["INBOX"], &[("Precedence", "junk")]),
            Verdict::Direct,
        ),
        (
            "first-class",
            message(&["INBOX"], &[("Precedence", "first-class")]),
            Verdict::Direct,
        ),
        (
            "bulk as a prefix only",
            message(&["INBOX"], &[("Precedence", "bulky")]),
            Verdict::Direct,
        ),
        (
            "empty",
            message(&["INBOX"], &[("Precedence", "")]),
            Verdict::Direct,
        ),
    ]);
}

/// `Auto-Submitted` is not in the ruling, so it must not skip.
#[test]
fn auto_submitted_is_direct() {
    check(&[(
        "auto-replied",
        message(&["INBOX"], &[("Auto-Submitted", "auto-replied")]),
        Verdict::Direct,
    )]);
}

#[test]
fn each_of_the_four_tabs_is_bulk() {
    check(&[
        (
            "promotions",
            message(&["INBOX", "CATEGORY_PROMOTIONS"], &[]),
            skipped(SkipReason::PromotionsTab),
        ),
        (
            "updates",
            message(&["INBOX", "CATEGORY_UPDATES"], &[]),
            skipped(SkipReason::UpdatesTab),
        ),
        (
            "social",
            message(&["INBOX", "CATEGORY_SOCIAL"], &[]),
            skipped(SkipReason::SocialTab),
        ),
        (
            "forums",
            message(&["INBOX", "CATEGORY_FORUMS"], &[]),
            skipped(SkipReason::ForumsTab),
        ),
    ]);
}

/// Fails an implementation that compares header names with case.
#[test]
fn header_names_match_without_case() {
    check(&[
        (
            "list-unsubscribe lower",
            message(
                &["INBOX"],
                &[("list-unsubscribe", "<mailto:u@example.com>")],
            ),
            skipped(SkipReason::ListUnsubscribe),
        ),
        (
            "LIST-UNSUBSCRIBE upper",
            message(&["INBOX"], &[("LIST-UNSUBSCRIBE", "")]),
            skipped(SkipReason::ListUnsubscribe),
        ),
        (
            "list-id lower",
            message(&["INBOX"], &[("list-id", "<team.lists.example.com>")]),
            skipped(SkipReason::ListId),
        ),
        (
            "LIST-ID upper",
            message(&["INBOX"], &[("LIST-ID", "<team.lists.example.com>")]),
            skipped(SkipReason::ListId),
        ),
        (
            "precedence lower",
            message(&["INBOX"], &[("precedence", "bulk")]),
            skipped(SkipReason::PrecedenceBulk),
        ),
        (
            "PRECEDENCE upper",
            message(&["INBOX"], &[("PRECEDENCE", "bulk")]),
            skipped(SkipReason::PrecedenceBulk),
        ),
    ]);
}

#[test]
fn sent_and_draft_are_never_direct() {
    check(&[
        ("sent", message(&["SENT"], &[]), skipped(SkipReason::Sent)),
        (
            "sent to self, also in inbox",
            message(&["SENT", "INBOX"], &[]),
            skipped(SkipReason::Sent),
        ),
        (
            "draft",
            message(&["DRAFT"], &[]),
            skipped(SkipReason::Draft),
        ),
        (
            "draft with inbox label",
            message(&["DRAFT", "INBOX"], &[]),
            skipped(SkipReason::Draft),
        ),
    ]);
}

#[test]
fn a_message_outside_the_inbox_is_never_direct() {
    let want = skipped(SkipReason::NotInInbox);
    check(&[
        ("no labels", message(&[], &[]), want),
        ("archived", message(&["CATEGORY_PERSONAL"], &[]), want),
        ("spam", message(&["SPAM", "UNREAD"], &[]), want),
        ("trash", message(&["TRASH"], &[]), want),
    ]);
}

/// A metadata fetch may return no headers; labels still decide.
#[test]
fn missing_headers_classify_on_labels_alone() {
    check(&[
        (
            "inbox, empty payload",
            json!({"labelIds": ["INBOX"], "payload": {}}),
            Verdict::Direct,
        ),
        (
            "social, empty payload",
            json!({"labelIds": ["INBOX", "CATEGORY_SOCIAL"], "payload": {}}),
            skipped(SkipReason::SocialTab),
        ),
    ]);
}

#[test]
fn malformed_input_is_skipped_never_direct() {
    let want = skipped(SkipReason::Malformed);
    let headers = json!({"headers": []});
    check(&[
        ("not an object", json!("INBOX"), want),
        ("null", Value::Null, want),
        ("an array", json!([{"labelIds": ["INBOX"]}]), want),
        ("no labelIds", json!({"payload": headers}), want),
        (
            "labelIds a string",
            json!({"labelIds": "INBOX", "payload": headers}),
            want,
        ),
        (
            "labelIds null",
            json!({"labelIds": null, "payload": headers}),
            want,
        ),
        (
            "a non-string label",
            json!({"labelIds": ["INBOX", 7], "payload": headers}),
            want,
        ),
        ("no payload", json!({"labelIds": ["INBOX"]}), want),
        (
            "payload a string",
            json!({"labelIds": ["INBOX"], "payload": "x"}),
            want,
        ),
        (
            "headers not an array",
            json!({"labelIds": ["INBOX"], "payload": {"headers": {"name": "From"}}}),
            want,
        ),
        (
            "header without a name",
            json!({"labelIds": ["INBOX"], "payload": {"headers": [{"value": "bulk"}]}}),
            want,
        ),
        (
            "header value not a string",
            json!({"labelIds": ["INBOX"], "payload": {"headers": [{"name": "Precedence", "value": 1}]}}),
            want,
        ),
    ]);
}

/// Mailbox state beats tab, tab beats headers, and each group keeps its order.
#[test]
fn the_first_matching_rule_wins_in_documented_order() {
    let all_headers = [
        ("List-Unsubscribe", ""),
        ("List-Id", "<team.lists.example.com>"),
        ("Precedence", "bulk"),
    ];
    check(&[
        (
            "malformed beats sent",
            json!({"labelIds": ["SENT"]}),
            skipped(SkipReason::Malformed),
        ),
        (
            "sent beats draft",
            message(&["DRAFT", "SENT"], &[]),
            skipped(SkipReason::Sent),
        ),
        (
            "draft beats not in inbox",
            message(&["DRAFT"], &all_headers),
            skipped(SkipReason::Draft),
        ),
        (
            "not in inbox beats tab",
            message(&["CATEGORY_PROMOTIONS"], &all_headers),
            skipped(SkipReason::NotInInbox),
        ),
        (
            "tab beats headers",
            message(&["INBOX", "CATEGORY_UPDATES"], &all_headers),
            skipped(SkipReason::UpdatesTab),
        ),
        (
            "promotions beats forums",
            message(&["INBOX", "CATEGORY_FORUMS", "CATEGORY_PROMOTIONS"], &[]),
            skipped(SkipReason::PromotionsTab),
        ),
        (
            "list-unsubscribe beats list-id and precedence",
            message(&["INBOX"], &all_headers),
            skipped(SkipReason::ListUnsubscribe),
        ),
        (
            "list-id beats precedence",
            message(&["INBOX"], &all_headers[1..]),
            skipped(SkipReason::ListId),
        ),
    ]);
}

#[test]
fn skip_reasons_have_stable_text() {
    let table = [
        (SkipReason::Malformed, "malformed"),
        (SkipReason::Sent, "sent"),
        (SkipReason::Draft, "draft"),
        (SkipReason::NotInInbox, "not-in-inbox"),
        (SkipReason::PromotionsTab, "tab-promotions"),
        (SkipReason::UpdatesTab, "tab-updates"),
        (SkipReason::SocialTab, "tab-social"),
        (SkipReason::ForumsTab, "tab-forums"),
        (SkipReason::ListUnsubscribe, "list-unsubscribe"),
        (SkipReason::ListId, "list-id"),
        (SkipReason::PrecedenceBulk, "precedence-bulk"),
    ];
    for (reason, text) in table {
        assert_eq!(reason.as_str(), text, "{reason:?}");
    }
}
