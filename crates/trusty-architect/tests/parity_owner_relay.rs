//! #11826 (c): a poller-only `owner_answer` leaves the parity count only
//! when the shadow's last owner read precedes `answered_at` and its next
//! owner read follows the item's `relayed_at`, both recorded. Synthetic
//! ids and times only.
//!
//! The fixture: ok shadow cycles at 00:00, 00:01 and 00:02 (60 s), each
//! with a lap-log record that bounds its owner read to +2.490 s .. +8.010 s
//! after the cycle start. The live poller raised `owner_answer`
//! `D6j@00:01:10.500` at 00:01:05; the shadow raised nothing.

mod common;
mod sched_support;

use std::fs;
use std::path::Path;

use common::{record, write_shadow_laps};
use sched_support::{T0, layout};
use trusty_architect::sched::parity;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

const ANSWERED: &str = "2023-11-15T00:01:10.500Z";
const FP: &str = "D6j@2023-11-15T00:01:10.500Z";

/// One lap record per cycle: ended in second +8 after 8 s; 2.5 s of laps
/// before `owner_alerts` and 1 s after it.
fn laps(min: u32) -> String {
    format!(
        r#"{{"ts": "2023-11-15T00:{min:02}:08Z", "phases": {{"panes": 1.0, "events_pm_intake": 0.5, "host": 1.0, "owner_alerts": 0.5, "wake": 1.0}}, "total": 8.0}}"#
    )
}

/// The fixture in the module doc, with `item` as `D6j.json` (none when
/// `None`).
fn fixture(dir: &Path, item: Option<&str>) -> TestResult<parity::Report> {
    let l = layout(dir);
    fs::create_dir_all(dir.join("inbox"))?;
    let mut log = String::new();
    for i in 0..3 {
        let r = record(T0 + 60 * i, vec![], vec![]);
        log += &format!("{}\n", serde_json::to_string(&r)?);
    }
    fs::write(l.shadow_log(), log)?;
    let row = format!(
        "{{\"ts\": \"2023-11-15T00:01:05Z\", \"session\": \"\", \"pane\": \"\", \"kind\": \"owner_answer\", \"fingerprint\": \"{FP}\"}}\n"
    );
    fs::write(l.alerts(), row)?;
    let lines = [laps(0), laps(1), laps(2)];
    let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
    write_shadow_laps(dir, &refs)?;
    let items = dir.join("local/owner-queue/items");
    fs::create_dir_all(&items)?;
    if let Some(text) = item {
        fs::write(items.join("D6j.json"), text)?;
    }
    Ok(parity::load(&l, T0)?)
}

/// An answered item with this `relayed_at`.
fn item(relayed_at: &str) -> String {
    format!(
        r#"{{"status": "answered", "answered_at": "{ANSWERED}", "relayed_at": "{relayed_at}", "relayed": false, "answer_note": "Relayed 00:01Z"}}"#
    )
}

/// The listed line of the row, when there is one.
fn listed(rep: &parity::Report) -> Option<String> {
    let head = format!("poller-only {FP}@2023-11-15T00:01:05Z -: owner answer relay not proven: ");
    parity::render(rep)
        .lines()
        .find(|l| l.contains(&head))
        .map(str::to_owned)
}

/// The shadow read at 00:01:02.490-00:01:08.010, before the answer
/// (00:01:10.500); the item was relayed at 00:01:40; the next shadow read,
/// 00:02:02.490 or later, saw it relayed. Proven and excluded.
/// Red on 823a38d143: the row was counted (poller-only 1) with no record.
#[test]
fn owner_relay_race_proves_a_poller_only_answer_relayed_before_the_next_shadow_read() -> TestResult
{
    let dir = tempfile::tempdir()?;
    let rep = fixture(dir.path(), Some(&item("2023-11-15T00:01:40Z")))?;
    assert_eq!(rep.alerts.poller_only, 0, "{rep:?}");
    assert_eq!(rep.owner_races.len(), 1, "{:?}", rep.owner_races);
    let text = parity::render(&rep);
    let line = format!(
        "  alerts poller-only {FP}@2023-11-15T00:01:05Z -: proven: answered 2023-11-15T00:01:10.500Z, relayed 2023-11-15T00:01:40.000Z; the shadow cycle starting 2023-11-15T00:01:00Z read the owner queue no later than 2023-11-15T00:01:08.010Z, before the answer, and the next ok shadow cycle, starting 2023-11-15T00:02:00Z, no earlier than 2023-11-15T00:02:02.490Z, after the relay, so no shadow read saw it unrelayed\n"
    );
    assert!(text.contains(&line), "{text}");
    Ok(())
}

/// Only the minute-level note, or a relay after the next shadow read: the
/// row stays counted and is listed with its reason.
#[test]
fn owner_relay_race_keeps_the_row_without_relayed_at() -> TestResult {
    let cases = [
        ("", "possible race", "relayed_at not recorded (\"\")"),
        (
            "2023-11-15T00:02:30Z",
            "not a race",
            "after the answer and before relayed_at 2023-11-15T00:02:30.000Z; it saw the item unrelayed",
        ),
    ];
    for (relayed_at, class, why) in cases {
        let dir = tempfile::tempdir()?;
        let rep = fixture(dir.path(), Some(&item(relayed_at)))?;
        assert_eq!(rep.alerts.poller_only, 1, "{relayed_at:?}: {rep:?}");
        assert!(rep.owner_races.is_empty(), "{:?}", rep.owner_races);
        let line = listed(&rep).unwrap_or_default();
        assert!(
            line.starts_with(&format!("  {class}: alerts ")) && line.contains(why),
            "{relayed_at:?}: {line:?}"
        );
    }
    Ok(())
}

/// Fail-open check: a missing or unparsable item, or one answered again
/// since, proves nothing; the row stays counted and is listed.
#[test]
fn owner_relay_race_keeps_the_row_when_the_item_is_unreadable() -> TestResult {
    let again = item("2023-11-15T00:01:40Z").replace(ANSWERED, "2023-11-15T00:05:00Z");
    let cases = [
        (None, "owner item "),
        (Some("{not json"), "is not JSON"),
        (Some(again.as_str()), "no longer this answer's"),
    ];
    for (text, why) in cases {
        let dir = tempfile::tempdir()?;
        let rep = fixture(dir.path(), text)?;
        assert_eq!(rep.alerts.poller_only, 1, "{why}: {rep:?}");
        assert!(rep.owner_races.is_empty(), "{why}: {:?}", rep.owner_races);
        let line = listed(&rep).unwrap_or_default();
        assert!(line.contains(why), "{why}: {line:?}");
    }
    Ok(())
}

/// Rewrites the shadow lap log with `lines` (none: removes it) and reloads.
fn relog(dir: &Path, lines: Option<&[String]>) -> TestResult<parity::Report> {
    let l = layout(dir);
    match lines {
        Some(lines) => {
            let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
            write_shadow_laps(dir, &refs)?;
        }
        None => fs::remove_file(l.shadow_dir().join("poll-phases.jsonl"))?,
    }
    Ok(parity::load(&l, T0)?)
}

/// Asserts the row stays counted, unproven, and listed with `why`.
fn assert_kept(rep: &parity::Report, why: &str) {
    assert_eq!(rep.alerts.poller_only, 1, "{why}: {rep:?}");
    assert!(rep.owner_races.is_empty(), "{why}: {:?}", rep.owner_races);
    let line = listed(rep).unwrap_or_default();
    assert!(
        line.starts_with("  possible race: alerts ") && line.contains(why),
        "{why}: {line:?}"
    );
}

/// #11826: `relayed_at` kept to the second (00:02:02) may be as late as
/// 00:02:02.999, after the next shadow read's earliest bound (00:02:02.490),
/// so the read may have seen the item unrelayed: counted, listed.
/// Red on 4a936773ae: the row was proven against 00:02:02.000.
#[test]
fn owner_relay_race_keeps_a_same_second_relay_counted() -> TestResult {
    let dir = tempfile::tempdir()?;
    let rep = fixture(dir.path(), Some(&item("2023-11-15T00:02:02Z")))?;
    assert_kept(
        &rep,
        "the next shadow owner read 2023-11-15T00:02:02.490Z-2023-11-15T00:02:08.010Z does not lie after both",
    );
    Ok(())
}

/// #11826: with no shadow lap log no owner read is bounded: counted.
#[test]
fn owner_relay_race_keeps_the_row_without_a_lap_log() -> TestResult {
    let dir = tempfile::tempdir()?;
    fixture(dir.path(), Some(&item("2023-11-15T00:01:40Z")))?;
    let rep = relog(dir.path(), None)?;
    assert_kept(&rep, "no logged shadow owner read before the answer");
    Ok(())
}

/// #11826: the 00:01:00 cycle logged no `owner_alerts` lap, so its read may
/// have come after the answer: it is the next read, unbounded: counted.
#[test]
fn owner_relay_race_keeps_the_row_when_the_last_read_is_unbounded() -> TestResult {
    let dir = tempfile::tempdir()?;
    fixture(dir.path(), Some(&item("2023-11-15T00:01:40Z")))?;
    let no_owner = laps(1).replace("\"owner_alerts\": 0.5, ", "");
    assert!(!no_owner.contains("owner_alerts"), "{no_owner}");
    let rep = relog(dir.path(), Some(&[laps(0), no_owner, laps(2)]))?;
    assert_kept(
        &rep,
        "the shadow cycle starting 2023-11-15T00:01:00Z logged no owner read",
    );
    Ok(())
}
