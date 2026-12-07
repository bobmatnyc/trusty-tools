//! A task a source reports as relayed is reported as relayed (#12881): the
//! engine, with a scripted model that says Facilities "has not started", and
//! the rule case by case.
//!
//! Test: this module IS the test surface.

use super::coverage_totals_tests::{ask_aster, aster_home, call};
use crate::ask::OKG_SEARCH_TOOL_NAME;
use crate::ask::TurnLog;
use crate::ask::relayed_status::{
    RELAYED, RELAYED_BARE, RELAYED_PLURAL, checked, relayed_subjects,
};

/// Two relay lines: one names its subject first, one after `relayed to`.
const RELAYS: &str = "sources/log.md:1: Aster catch-up | Test log: Facilities room-booking \
                      request relayed (requested, passed on).\nsources/inbox.md:1: The badge \
                      request was relayed to Security.\nsources/travel.md:1: Travel booking \
                      has started.";

#[tokio::test]
async fn a_relayed_task_reported_as_not_started_is_reported_as_relayed() {
    let tmp = tempfile::tempdir().unwrap();
    let home = aster_home(&tmp);
    let reply = "You leave at 07:55 (travel.md). Facilities has not started (log.md).";
    let answer = ask_aster(&home, &tmp, None, "Facilities", reply).await;

    assert_eq!(
        answer,
        format!("You leave at 07:55 (travel.md). Facilities {RELAYED} (log.md).")
    );
    let turns = TurnLog::for_home(&home).read().unwrap();
    assert_eq!(
        turns.last().map(|t| t.answer.as_str()),
        Some(answer.as_str())
    );
}

#[tokio::test]
async fn a_relayed_task_reported_as_relayed_reaches_the_user_byte_for_byte() {
    let tmp = tempfile::tempdir().unwrap();
    let home = aster_home(&tmp);
    let reply = "Facilities: the room-booking request was relayed (requested, passed on) \
                 (log.md).";
    let answer = ask_aster(&home, &tmp, None, "Facilities", reply).await;

    assert_eq!(answer, reply);
}

#[tokio::test]
async fn a_relayed_task_reported_as_not_started_with_an_object_is_reported_as_relayed() {
    let tmp = tempfile::tempdir().unwrap();
    let home = aster_home(&tmp);
    let reply = "Facilities has not started the room-booking request (log.md).";
    let answer = ask_aster(&home, &tmp, None, "Facilities", reply).await;

    assert_eq!(
        answer,
        "Facilities: a source read for this ask reports the room-booking request only as \
         relayed (requested and passed on) (log.md)."
    );
}

#[test]
fn each_form_is_kept_or_rewritten_by_the_rule() {
    let calls = [
        call(OKG_SEARCH_TOOL_NAME, true, RELAYS),
        call("mcp__fixture__read", false, "Facilities has not started."),
    ];
    assert_eq!(relayed_subjects(&[RELAYS]), ["facilities", "security"]);
    let kept = [
        // Reported as relayed.
        "Facilities: relayed, no reply yet.",
        "The Facilities request was passed on.",
        // A status of another task, alone or beside the relayed one.
        "Travel has started.",
        "Travel has started, and Facilities was relayed.",
        // The subject and the status are not tied.
        "Facilities asked whether travel is done.",
        "What has Facilities done? It was relayed.",
        // Fenced code, a quote line, a quote.
        "```\nFacilities has not started\n```",
        "> Facilities has not started",
        "The old note said \"Facilities has not started\".",
        // No status at all.
        "You leave at 07:55.",
    ];
    for answer in kept {
        assert_eq!(checked(answer, &calls), answer, "for {answer}");
    }
    let rewritten = [
        (
            "Facilities has not started.",
            format!("Facilities {RELAYED}."),
        ),
        ("Facilities is done.", format!("Facilities {RELAYED}.")),
        (
            "The facilities team has not yet started.",
            format!("The facilities team {RELAYED}."),
        ),
        (
            "Facilities' booking is in progress.",
            format!("Facilities' booking {RELAYED}."),
        ),
        ("Security is done.", format!("Security {RELAYED}.")),
        // Several tasks and statuses in one sentence.
        (
            "Travel has started, Facilities has not started and Security is done.",
            format!("Travel has started, Facilities {RELAYED} and Security {RELAYED}."),
        ),
    ];
    for (answer, want) in rewritten {
        assert_eq!(checked(answer, &calls), want, "for {answer}");
    }
}

#[test]
fn a_status_a_source_states_is_kept() {
    let started = format!("{RELAYS}\nsources/notes.md:1: Facilities has started the walkthrough.");
    let not_started = format!("{RELAYS}\nsources/notes.md:1: Facilities has not started yet.");
    let calls = [call(OKG_SEARCH_TOOL_NAME, true, &started)];
    assert_eq!(
        checked("Facilities has started.", &calls),
        "Facilities has started."
    );
    assert_eq!(
        checked("Facilities is done.", &calls),
        format!("Facilities {RELAYED}.")
    );
    let calls = [call(OKG_SEARCH_TOOL_NAME, true, &not_started)];
    assert_eq!(
        checked("Facilities has not started.", &calls),
        "Facilities has not started."
    );
}

#[test]
fn no_relay_line_leaves_every_status_alone() {
    let calls = [call(
        OKG_SEARCH_TOOL_NAME,
        true,
        "sources/a.md:1: Facilities room booking.",
    )];
    assert_eq!(
        checked("Facilities has not started.", &calls),
        "Facilities has not started."
    );
}

#[test]
fn a_checked_answer_is_unchanged_by_a_second_check() {
    let calls = [call(OKG_SEARCH_TOOL_NAME, true, RELAYS)];
    let once = checked("Facilities has not started, and Security is done.", &calls);
    assert!(once.contains(RELAYED), "{once}");

    assert_eq!(checked(&once, &calls), once);
}

#[test]
fn each_status_form_reads_as_a_sentence() {
    let calls = [call(OKG_SEARCH_TOOL_NAME, true, RELAYS)];
    let object = "a source read for this ask reports";
    let rewritten = [
        // Perfect and passive forms: the whole auxiliary chain goes.
        (
            "Facilities has not been started.",
            format!("Facilities {RELAYED}."),
        ),
        (
            "Facilities has been completed.",
            format!("Facilities {RELAYED}."),
        ),
        (
            "Facilities was not started.",
            format!("Facilities {RELAYED}."),
        ),
        (
            "Facilities have not started.",
            format!("Facilities {RELAYED_PLURAL}."),
        ),
        (
            "Facilities: not yet started.",
            format!("Facilities: {RELAYED_BARE}."),
        ),
        // A status at clause end, a filler and a citation after it.
        (
            "Facilities has not started yet (log.md).",
            format!("Facilities {RELAYED} (log.md)."),
        ),
        // A status followed by an object the relay line names.
        (
            "Facilities has not started the room-booking request.",
            format!(
                "Facilities: {object} the room-booking request only as relayed (requested and \
                 passed on)."
            ),
        ),
        (
            "Facilities hasn't completed the booking (log.md).",
            format!(
                "Facilities: {object} the booking only as relayed (requested and passed on) \
                 (log.md)."
            ),
        ),
    ];
    for (answer, want) in rewritten {
        let got = checked(answer, &calls);
        assert_eq!(got, want, "for {answer}");
        for broken in ["has is", "has not is", "been is", "no later status"] {
            assert!(!got.contains(broken), "{got}");
        }
        assert_eq!(checked(&got, &calls), got, "second pass for {answer}");
    }
    let kept = [
        // A status after a break word: the sentence is someone's report.
        "You said that Facilities has not started.",
        // More than a citation after the object.
        "Facilities has not started per log.md.",
        // Two statuses in one clause.
        "Facilities has not started what is done.",
    ];
    for answer in kept {
        assert_eq!(checked(answer, &calls), answer, "for {answer}");
    }
}

#[test]
fn a_status_about_something_else_is_kept() {
    let source = "sources/memo.md:1: Budget memo forwarded to Dana.\nsources/cal.md:1: On \
                  Monday the request was forwarded.";
    assert_eq!(relayed_subjects(&[source]), ["budget", "dana", "monday"]);
    let calls = [call(OKG_SEARCH_TOOL_NAME, true, source)];
    for answer in [
        "The Q3 budget review is done.",
        "The meeting on Monday is done.",
    ] {
        assert_eq!(checked(answer, &calls), answer, "for {answer}");
    }
    // The relayed item itself is still caught.
    assert_eq!(
        checked("The budget memo is done.", &calls),
        format!("The budget memo {RELAYED}.")
    );
    // A different request of the same team is not tied to the relayed one.
    let calls = [call(OKG_SEARCH_TOOL_NAME, true, RELAYS)];
    let other = "Facilities has not started the second request.";
    assert_eq!(checked(other, &calls), other);
}
