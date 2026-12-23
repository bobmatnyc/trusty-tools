//! A task a source reports as relayed is reported as relayed (#12881): the
//! engine, with a scripted model that gives the relayed task a status, and
//! the sentences the rule keeps.
//!
//! Test: this module IS the test surface.

use super::coverage_totals_tests::{ask_aster, aster_home, call};
use crate::ask::OKG_SEARCH_TOOL_NAME;
use crate::ask::TurnLog;
use crate::ask::relayed_status::checked;
use crate::assistants::AssistantHome;

/// The source line of the ruling's test cases.
const RELAY_SOURCE: &str = "Facilities room-booking request relayed (requested, passed on).";

/// The one line the engine builds from [`RELAY_SOURCE`].
const SOURCE_LINE: &str = "Facilities: room-booking request - relayed (requested and passed \
                           on); no later status reported.";

/// A sentence about something else; it must survive byte for byte.
const UNRELATED: &str = "You leave at 07:55 from track 6 (travel.md).";

/// [`aster_home`] plus `sources/facilities.md` holding [`RELAY_SOURCE`].
fn relay_home(tmp: &tempfile::TempDir) -> AssistantHome {
    let home = aster_home(tmp);
    let path = home.okg_dir().join("sources").join("facilities.md");
    std::fs::write(path, format!("{RELAY_SOURCE}\n")).expect("write relay source");
    home
}

/// Ask with a model that searches `Facilities`, then answers `reply`.
async fn ask_relayed(reply: &str) -> (String, AssistantHome, tempfile::TempDir) {
    let tmp = tempfile::tempdir().unwrap();
    let home = relay_home(&tmp);
    let answer = ask_aster(&home, &tmp, None, "Facilities", reply).await;
    (answer, home, tmp)
}

/// The assertions every case shares: no status wording for the relayed
/// task, the source line exactly once, the unrelated sentence verbatim.
fn assert_from_source(answer: &str) {
    for status in [
        "not started",
        "has not",
        "is done",
        "done with",
        "started",
        " yet",
    ] {
        assert!(!answer.contains(status), "{status:?} survived in {answer}");
    }
    assert_eq!(answer.matches(SOURCE_LINE).count(), 1, "{answer}");
    assert!(answer.contains(UNRELATED), "{answer}");
}

#[tokio::test]
async fn h1_a_not_started_status_for_a_relayed_task_is_dropped_whole() {
    let reply = format!("{UNRELATED} Facilities has not started the room-booking request yet.");
    let (answer, home, _tmp) = ask_relayed(&reply).await;

    assert_eq!(answer, format!("{UNRELATED}\n\n{SOURCE_LINE}"));
    assert_from_source(&answer);
    let turns = TurnLog::for_home(&home).read().unwrap();
    assert_eq!(
        turns.last().map(|t| t.answer.as_str()),
        Some(answer.as_str())
    );
}

#[tokio::test]
async fn h1_a_done_status_with_a_preposition_is_dropped_whole() {
    let reply = format!("Facilities is done with the booking. {UNRELATED}");
    let (answer, _home, _tmp) = ask_relayed(&reply).await;

    assert_eq!(answer, format!("{UNRELATED}\n\n{SOURCE_LINE}"));
    assert_from_source(&answer);
}

#[tokio::test]
async fn h2_a_second_task_in_the_dropped_sentence_is_left_unstated() {
    let reply = format!("Facilities has not started the booking and the catering. {UNRELATED}");
    let (answer, _home, _tmp) = ask_relayed(&reply).await;

    assert_eq!(answer, format!("{UNRELATED}\n\n{SOURCE_LINE}"));
    assert_from_source(&answer);
    // #12881: no source says the catering was relayed, so it is not reported at all.
    assert!(!answer.contains("catering"), "{answer}");
}

#[tokio::test]
async fn a_relayed_task_named_twice_gets_one_source_line() {
    let kept = "Facilities handles the room-booking request for Thursday.";
    let reply = format!(
        "Facilities has not started the room-booking request (facilities.md). {kept} {UNRELATED}"
    );
    let (answer, _home, _tmp) = ask_relayed(&reply).await;

    assert_eq!(answer, format!("{kept} {UNRELATED}\n\n{SOURCE_LINE}"));
    assert_from_source(&answer);
}

#[tokio::test]
async fn a_negated_relay_in_the_source_keeps_the_status_sentence() {
    let tmp = tempfile::tempdir().unwrap();
    let home = aster_home(&tmp);
    let path = home.okg_dir().join("sources").join("facilities.md");
    let negated = "The room-booking request has not been forwarded to Facilities.";
    std::fs::write(path, format!("{negated}\n")).expect("write negated source");
    let reply = format!("{UNRELATED} Facilities has not started the room-booking request yet.");
    let answer = ask_aster(&home, &tmp, None, "Facilities", &reply).await;

    // #12881: a source that denies the relay reports no relay.
    assert_eq!(answer, reply);
    assert!(!answer.contains("relayed"), "{answer}");

    let said = "Facilities has not started the room-booking request.";
    for source in [
        "The room-booking request was never passed on to Facilities.",
        "Facilities room-booking request hasn't been relayed.",
        "Facilities room-booking request is yet to be forwarded.",
        "Facilities closed the room-booking request without forwarding it.",
    ] {
        let calls = [call(OKG_SEARCH_TOOL_NAME, true, source)];
        assert_eq!(checked(said, &calls), said, "for {source}");
    }
}

#[test]
fn a_sentence_naming_no_relayed_task_is_kept() {
    let sources = format!(
        "sources/facilities.md:1: {RELAY_SOURCE}\nsources/walk.md:1: Facilities completed the \
         walkthrough.\nsources/travel.md:1: Travel booking has started."
    );
    let calls = [
        call(OKG_SEARCH_TOOL_NAME, true, &sources),
        call("mcp__fixture__read", false, "Security request relayed."),
    ];
    let kept = [
        // A status a source states for another task of the same actor.
        "Facilities has finished the walkthrough.",
        // A task word under another name.
        "Travel booking has started.",
        // No relayed task at all.
        UNRELATED,
        // Fenced code, a quote line, a quote.
        "```\nFacilities has not started\n```",
        "> Facilities has not started",
        "The old note said \"Facilities has not started\".",
        // A failed call's relay is no source.
        "Security has not started the request.",
    ];
    for answer in kept {
        assert_eq!(checked(answer, &calls), answer, "for {answer}");
    }
    let once = checked(&format!("{UNRELATED} Facilities has not started."), &calls);
    assert_eq!(once, format!("{UNRELATED}\n\n{SOURCE_LINE}"));
    assert_eq!(
        checked(&once, &calls),
        once,
        "a second check changes nothing"
    );
}
