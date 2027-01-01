//! A tool that reads nothing backs no claim in any answer guard (#13773).
//!
//! Why: each guard took a successful call as evidence that something was
//! looked up, so a `time_overlap` call let an unsupported claim pass.
//! What: one test per guard: a turn whose only call is `time_overlap` is
//! settled as a turn with no call, and a real read beside it still counts.
//! Test: this module IS the test surface.

use std::borrow::Cow;

use serde_json::json;

use crate::ask::live_state::ToolCallRecord;
use crate::ask::source_labels::{Knowledge, check, conversation_note};
use crate::ask::source_lookup::{classify, not_found_reply, settle};
use crate::ask::time_overlap::{TIME_OVERLAP_TOOL_NAME, measure};
use crate::ask::{count_claims, coverage_totals, reply_drafts};

/// One successful call of `name` that returned `text`.
fn call(name: &str, text: &str) -> ToolCallRecord {
    ToolCallRecord {
        name: name.into(),
        server: "ta".into(),
        ok: true,
        text: text.into(),
    }
}

/// A successful `time_overlap` call, with the text the tool really returns.
fn computed() -> ToolCallRecord {
    let report = measure(&json!({"candidate":
        {"start": "2026-12-22T11:20:00Z", "end": "2026-12-22T11:35:00Z"}}))
    .expect("measures");
    call(TIME_OVERLAP_TOOL_NAME, &report.to_string())
}

/// A successful calendar read.
fn read() -> ToolCallRecord {
    call("mcp__gworkspace__manage_events", "[]")
}

#[test]
fn a_computation_backs_no_match_or_count_claim() {
    for answer in ["All the names matched your list.", "9 items remaining."] {
        let unbacked =
            |calls: &[ToolCallRecord]| count_claims::unbacked(answer, answer, "And?", "", calls);
        assert!(!unbacked(&[computed()]).is_empty(), "{answer}");
        assert!(unbacked(&[computed(), read()]).is_empty(), "{answer}");
    }
}

#[test]
fn a_computation_backs_no_source_label() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let kb = Knowledge::of_files(tmp.path(), &[]).expect("an empty index");
    let user = ["When is the review?"];
    // A live source name, and a label made of the tool's own name.
    for label in ["Google Calendar", "time overlap"] {
        let answer = format!("Source: {label}");
        assert_eq!(
            check(&answer, &kb, &user, &[computed()]),
            format!("Source: {}", conversation_note(label, None))
        );
    }
    let answer = "Source: Google Calendar";
    assert!(matches!(
        check(answer, &kb, &user, &[computed(), read()]),
        Cow::Borrowed(_)
    ));
}

#[test]
fn a_computation_is_no_source_read_for_a_coverage_total() {
    let answer = "Coverage: 1 of 1 Architect queues.";
    let none = coverage_totals::checked(answer, &[]);
    assert_eq!(coverage_totals::checked(answer, &[computed()]), none);
    assert_eq!(
        coverage_totals::checked(answer, &[computed(), read()]),
        coverage_totals::checked(answer, &[read()])
    );
    assert_ne!(coverage_totals::checked(answer, &[read()]), none);
}

#[test]
fn a_computation_is_no_work_from_a_missing_source() {
    let question = "Use the Birch notes to prepare an outline.";
    let answer = "1. Goals\n2. Dates";
    let lookup = classify(
        "Birch".into(),
        vec!["birch".into()],
        "no matches in this assistant's OKG",
        true,
    );
    assert_eq!(
        settle(answer, &lookup, question, &[computed()]),
        not_found_reply("Birch", None)
    );
    let kept = settle(answer, &lookup, question, &[computed(), read()]);
    assert!(kept.starts_with(answer), "{kept}");
}

#[test]
fn a_computation_is_no_source_for_a_reply_draft() {
    // `candidate` is a word of the computed text, not a fetched message id.
    let answer = "**For: Review** [id: candidate]\n\nDraft, not sent:\n> See you then.\n";
    let ids = |calls: &[ToolCallRecord]| {
        let drafts = reply_drafts::for_answer(answer, calls);
        assert_eq!(drafts.len(), 1, "{drafts:?}");
        drafts[0].source.message_ids.clone()
    };
    assert!(ids(&[computed()]).is_empty());
    let fetched = call("search_gmail_messages", r#"{"id":"candidate"}"#);
    assert_eq!(ids(&[computed(), fetched]), ["candidate"]);
}

/// The computed minutes are stated numbers: quoting one needs no lookup. The
/// match guard and every other number are as with no call.
#[test]
fn computed_minutes_back_the_same_number_and_nothing_else() {
    // Candidate 15 minutes; bookings of 37 and 30 minutes, overlaps 12 and 0.
    let report = measure(&json!({
        "candidate": {"start": "2026-12-22T11:20:00Z", "end": "2026-12-22T11:35:00Z"},
        "bookings": [
            {"start": "2026-12-22T11:23:00Z", "end": "2026-12-22T12:00:00Z"},
            {"start": "2026-12-22T10:00:00Z", "end": "2026-12-22T10:30:00Z"}]}))
    .expect("measures")
    .to_string();
    let done = call(TIME_OVERLAP_TOOL_NAME, &report);
    let mut failed = done.clone();
    failed.ok = false;
    for (calls, answer, replaced) in [
        (
            &done,
            "I found 12 minutes of overlap with the 3:15-4:00 booking, so it does not fit.",
            false,
        ),
        (&done, "Zero overlap found with the 2:00 booking.", false),
        (&done, "I counted 15 minutes from 11:20 to 11:35.", false),
        // Stated limit: a match claim is not about a number.
        (&done, "The times do not match any booking.", true),
        (
            &done,
            "The new time does not match up: 12 minutes collide with the 3:15 booking.",
            true,
        ),
        (&done, "9 items remaining", true),
        (&done, "3 emails matched your booking", true),
        (&done, "I found 13 minutes of overlap.", true),
        (&failed, "I found 12 minutes of overlap.", true),
    ] {
        let calls = std::slice::from_ref(calls);
        let claims = count_claims::unbacked(answer, answer, "And?", "", calls);
        assert_eq!(!claims.is_empty(), replaced, "{answer}");
    }
}
