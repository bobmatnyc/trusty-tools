//! Coverage totals must be stated by a source read in the ask (#12881): the
//! engine, with a scripted model that invents two totals, and the rule case
//! by case.
//!
//! Test: this module IS the test surface.

use std::sync::Arc;

use serde_json::json;

use super::{Scripted, empty_servers, instance, text, tool_call};
use crate::ask::coverage_totals::{REMOVED, checked, no_total_note, tool_label};
use crate::ask::live_state::ToolCallRecord;
use crate::ask::{AskEngine, OKG_SEARCH_TOOL_NAME, Origin, ThreadRef, TurnLog};
use crate::assistants::AssistantHome;

/// The UAT catch-up prompt (run `uat-554668c`).
pub(super) const PROMPT: &str = "Catch me up for tomorrow, Thursday June 11. Use the Aster \
                                 catch-up sources. What time do I leave, what outstanding \
                                 decisions or deadlines do I have, what has Facilities actually \
                                 done, and how complete is your coverage? Cite sources.";

/// The log line: it names what was read and relays the Facilities request,
/// and states no total.
pub(super) const LOG_LINE: &str = "Aster catch-up | Test log: read the personal calendar, the \
                                   work calendar and the travel calendar; read the Architect \
                                   queue. Facilities room-booking request relayed (requested, \
                                   passed on).";

/// An instance whose OKG holds the Aster catch-up sources plus `sources/log.md`.
pub(super) fn aster_home(tmp: &tempfile::TempDir) -> AssistantHome {
    let home = instance(tmp);
    let dir = home.okg_dir().join("sources");
    std::fs::create_dir_all(&dir).expect("sources dir");
    let files = [
        (
            "architect.md",
            "Aster catch-up | Test architect queue: choose option A or B by 09:00 Thursday.",
        ),
        (
            "personal-calendar.md",
            "Aster catch-up | Test personal calendar: Thursday June 11, dinner at 19:00.",
        ),
        (
            "travel.md",
            "Aster catch-up | Test travel: Thursday June 11, leave at 07:55 from track 6.",
        ),
        (
            "work-calendar.md",
            "Aster catch-up | Test work calendar: Thursday June 11, Facilities room-booking \
             request still open.",
        ),
        ("log.md", LOG_LINE),
    ];
    for (name, body) in files {
        std::fs::write(dir.join(name), format!("{body}\n")).expect("write source");
    }
    home
}

/// Ask [`PROMPT`] with a model that searches `query`, then answers `reply`.
pub(super) async fn ask_aster(
    home: &AssistantHome,
    tmp: &tempfile::TempDir,
    thread: Option<ThreadRef>,
    query: &str,
    reply: &str,
) -> String {
    let llm = Arc::new(Scripted::new(vec![
        tool_call(OKG_SEARCH_TOOL_NAME, json!({ "query": query })),
        text(reply),
    ]));
    AskEngine::new(home.clone(), llm)
        .with_mcp_config(empty_servers(tmp))
        .with_thread(thread)
        .ask(PROMPT)
        .await
        .expect("ask")
}

/// A tool call record.
pub(super) fn call(name: &str, ok: bool, body: &str) -> ToolCallRecord {
    ToolCallRecord {
        name: name.into(),
        server: "builtin".into(),
        ok,
        text: body.into(),
    }
}

/// The reply with both invented totals, as live mistral-small3.2 gave it.
const INVENTED: &str = "You leave at 07:55 from track 6 (travel.md). Coverage: 3 of 3 calendar \
                        sources and 1 of 1 Architect queues, per log.md.";

#[tokio::test]
async fn an_invented_coverage_total_is_dropped_and_the_sources_named() {
    let tmp = tempfile::tempdir().unwrap();
    let home = aster_home(&tmp);
    let answer = ask_aster(&home, &tmp, None, "Aster catch-up", INVENTED).await;

    let (body, note) = answer.split_once("\n\n").expect("a note follows");
    assert_eq!(
        body,
        format!("You leave at 07:55 from track 6 (travel.md). Coverage: {REMOVED}.")
    );
    assert!(
        note.starts_with(
            "Coverage: no source read in this ask states a total, so none is given. \
             Sources read: "
        ),
        "{answer}"
    );
    for file in [
        "architect",
        "log",
        "personal-calendar",
        "travel",
        "work-calendar",
    ] {
        assert!(note.contains(&format!("`sources/{file}.md`")), "{answer}");
    }
    assert!(
        !answer.contains("3 of 3") && !answer.contains("1 of 1"),
        "{answer}"
    );
    // The log holds the checked answer.
    let turns = TurnLog::for_home(&home).read().unwrap();
    assert_eq!(
        turns.last().map(|t| t.answer.as_str()),
        Some(answer.as_str())
    );
}

#[tokio::test]
async fn a_thread_ask_gets_both_checks() {
    let tmp = tempfile::tempdir().unwrap();
    let home = aster_home(&tmp);
    let thread = ThreadRef {
        origin: Origin::Architect,
        key: "aster-catch-up".into(),
    };
    let reply = "Coverage: 3 of 3 calendar sources. Facilities has not started (log.md).";
    let answer = ask_aster(&home, &tmp, Some(thread), "Aster catch-up", reply).await;

    assert!(!answer.contains("3 of 3"), "{answer}");
    assert!(!answer.contains("has not started"), "{answer}");
    assert!(
        answer.contains("Facilities is reported only as relayed"),
        "{answer}"
    );
}

#[tokio::test]
async fn a_total_a_source_states_reaches_the_user_byte_for_byte() {
    let tmp = tempfile::tempdir().unwrap();
    let home = aster_home(&tmp);
    std::fs::write(
        home.okg_dir().join("sources/coverage.md"),
        "Aster catch-up | Test coverage: 2 of 3 calendar sources synced.\n",
    )
    .unwrap();
    let reply = "Coverage: 2 of 3 calendar sources (sources/coverage.md).";
    let answer = ask_aster(&home, &tmp, None, "Aster catch-up", reply).await;

    assert_eq!(answer, reply);
}

#[test]
fn each_form_is_kept_or_rewritten_by_the_rule() {
    let search = call(
        OKG_SEARCH_TOOL_NAME,
        true,
        "note: not every file below holds all 4 terms; most held first: 3 files hold all 4 of \
         them\nsources/log.md:1: Coverage: 3 of 3 calendar sources read.\nsources/inbox.md:1: \
         Only page 1 of 3 available.",
    );
    let failed = call("mcp__fixture__read", false, "1 of 1 Architect queues");
    let calls = [search, failed];
    let kept = [
        // A total a successful tool result states, any case.
        "Coverage: 3 of 3 calendar sources.",
        "Coverage: 3 OF 3 Calendar Sources, per the log.",
        // Not a coverage total: a count quoted from a source, options, a date.
        "Only page 1 of 3 available in the inbox.",
        "1 of 2 options remain: A or B.",
        "1 of 2 options in the calendar remain.",
        "Thursday June 11, 2026: 2 of 5 decisions are open.",
        // Sources named with no total.
        "Sources read: travel.md, inbox.md and log.md.",
        // Fenced code, inline code and quotes.
        "```\n1 of 1 Architect queues\n```",
        "> 1 of 1 Architect queues",
        "The log once said \"1 of 1 Architect queues\".",
        "Shown as `1 of 1 Architect queues`.",
        // No total at all.
        "You leave at 07:55.",
    ];
    for answer in kept {
        assert_eq!(checked(answer, &calls), answer, "for {answer}");
    }
    let ok: Vec<&ToolCallRecord> = calls.iter().filter(|c| c.ok).collect();
    let note = no_total_note(&ok);
    assert_eq!(
        note,
        "Coverage: no source read in this ask states a total, so none is given. Sources read: \
         `sources/log.md`, `sources/inbox.md`."
    );
    // #12881: the whole clause goes; the failed call is named after the note.
    let note = format!("{note} Calls that failed: read (fixture).");
    let rewritten = [
        // The failed call backs nothing.
        ("Read 1 of 1 Architect queues.", format!("{REMOVED}.")),
        (
            "I read 1 out of 1 Architect queues and 2 of 3 inboxes.",
            format!("{REMOVED}."),
        ),
        // A search count is not a coverage total.
        ("3 of 4 files hold the terms.", format!("{REMOVED}.")),
        ("- 3 of 4 files hold the terms.", format!("- {REMOVED}.")),
        (
            "Coverage: 3 of 3 work calendar sources.",
            format!("Coverage: {REMOVED}."),
        ),
    ];
    for (answer, want) in rewritten {
        assert_eq!(
            checked(answer, &calls),
            format!("{want}\n\n{note}"),
            "for {answer}"
        );
    }
}

#[test]
fn a_note_with_no_source_read_says_so() {
    assert_eq!(
        checked("Coverage: 1 of 1 Architect queues.", &[]),
        format!(
            "Coverage: {REMOVED}.\n\nCoverage: no source read in this ask states a total, so \
             none is given. No source was read in this ask."
        )
    );
}

#[test]
fn a_checked_answer_is_unchanged_by_a_second_check() {
    let calls = [call(
        OKG_SEARCH_TOOL_NAME,
        true,
        &format!("sources/log.md:1: {LOG_LINE}"),
    )];
    let once = checked(INVENTED, &calls);
    assert_ne!(once, INVENTED);

    assert_eq!(checked(&once, &calls), once);
}

#[test]
fn a_partial_coverage_report_never_becomes_a_full_one() {
    let calls = [
        call(
            "mcp__personal_calendar__list_events",
            true,
            "Dinner at 19:00.",
        ),
        call("mcp__work_calendar__list_events", true, "Standup at 09:00."),
        call("mcp__travel_calendar__list_events", false, "timeout"),
    ];
    let answer = checked("Only 1 of 3 calendar sources responded.", &calls);

    assert_eq!(
        answer,
        format!(
            "{REMOVED}.\n\nCoverage: no source read in this ask states a total, so none is \
             given. Sources read: list events (personal calendar), list events (work \
             calendar). Calls that failed: list events (travel calendar)."
        )
    );
    assert!(!answer.contains("responded"), "{answer}");
}

#[test]
fn a_tool_is_named_in_words() {
    assert_eq!(
        tool_label("mcp__google_calendar__list_events"),
        "list events (google calendar)"
    );
    assert_eq!(tool_label("okg_search"), "okg search");
    // Nothing better is known: the raw name.
    assert_eq!(tool_label("mcp__x__"), "mcp__x__");
}

#[test]
fn an_odd_quote_shields_no_later_total() {
    let calls = [call(
        OKG_SEARCH_TOOL_NAME,
        true,
        "sources/log.md:1: Calendars.",
    )];
    let note = no_total_note(&calls.iter().collect::<Vec<_>>());
    for answer in [
        "The 5\" screen shows 3 of 3 calendar sources.",
        "It said \"hi\" and 3 of 3 calendar sources, \"per the log.",
        "The `code shows 3 of 3 calendar sources.",
    ] {
        assert_eq!(
            checked(answer, &calls),
            format!("{REMOVED}.\n\n{note}"),
            "for {answer}"
        );
    }
}
