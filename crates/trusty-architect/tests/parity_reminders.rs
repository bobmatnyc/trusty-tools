//! #13716: reminder rows in the parity read.
//!
//! Why: an ack moves a repeating reminder's `at` forward and keeps the fired
//! `at` nowhere, so the shadow cannot see that it fired; a one-time reminder
//! acked while still pending was raised by the shadow and never fired live.
//! What: `parity::load` over a ledger holding each case; the repeating rows
//! leave both sides with a printed count, the acked-unfired shadow rows leave
//! with a printed proof line, and a one-time reminder that fired stays counted.
//! Test: `parity_excludes_repeating_reminder_rows_with_a_printed_count`,
//! `parity_drops_a_shadow_only_reminder_acked_unfired_with_a_proof_line`,
//! `parity_keeps_a_shadow_only_reminder_that_fired`.

mod sched_support;

use std::path::Path;

use sched_support::*;
use trusty_architect::classify::alerts::fingerprint;
use trusty_architect::sched::Layout;
use trusty_architect::sched::parity;
use trusty_architect::sched::shadow::{EventKey, ShadowRecord};
use trusty_architect::sched::slot::parse_iso;

const T0: &str = "2026-12-18T09:00:00Z";

fn record(slot: i64, keys: Vec<EventKey>) -> ShadowRecord {
    ShadowRecord {
        ts: "x".into(),
        job: "poll".into(),
        slot,
        mode: "shadow".into(),
        interval_s: 60,
        ok: true,
        panes: Some(1),
        new: Some(keys.len() as u64),
        woken: Some(0),
        logged: Some(0),
        suppressed: Some(0),
        wake_phrase: None,
        wake_target: None,
        alerts: Vec::new(),
        digest_sha: "d".into(),
        band_load15: None,
        pm_intake: None,
        ledger: None,
        error: None,
        haiku_woken: None,
        alert_keys: Some(keys),
        woken_keys: None,
    }
}

fn reminder_key(task: &str, n: i64, at: &str) -> EventKey {
    EventKey {
        session: String::new(),
        kind: "reminder".into(),
        fingerprint: fingerprint(&format!("{task}#{n}@{at}")),
    }
}

fn live_row(ts: &str, key: &EventKey) -> String {
    format!(
        "{{\"ts\":\"{ts}\",\"session\":\"\",\"pane\":\"\",\"kind\":\"reminder\",\"fingerprint\":\"{}\",\"detail\":\"d\",\"display\":\"x\"}}\n",
        key.fingerprint
    )
}

/// Writes the ledger state with one task holding `reminder`, the shadow
/// records and the live alert rows.
fn setup(dir: &Path, reminder: &str, records: &[ShadowRecord], live: &str) -> Layout {
    let l = layout(dir);
    std::fs::create_dir_all(dir.join("inbox")).unwrap();
    let datg = dir.join("local/il/.trusty-mpm/datg");
    std::fs::create_dir_all(&datg).unwrap();
    std::fs::write(
        datg.join("state.json"),
        format!(r#"{{"tasks": [{{"id": "t", "title": "task", "reminders": [{reminder}]}}]}}"#),
    )
    .unwrap();
    let lines: String = records
        .iter()
        .map(|r| format!("{}\n", serde_json::to_string(r).unwrap()))
        .collect();
    std::fs::write(l.shadow_log(), lines).unwrap();
    std::fs::write(l.alerts(), live).unwrap();
    l
}

/// AC2: a window with a repeating reminder prints an exclusion count. The
/// live poller fired #1 at 09:00Z and the owner acked it before the shadow
/// looked, so `at` moved to the next day; the shadow raised the day before's
/// `at` while it was pending. Red at base: the rows are one-sided.
#[test]
fn parity_excludes_repeating_reminder_rows_with_a_printed_count() {
    let dir = tempfile::tempdir().unwrap();
    let t0 = parse_iso(T0).unwrap();
    let fired = reminder_key("t", 1, "2026-12-18T09:00Z");
    let earlier = reminder_key("t", 1, "2026-12-17T09:00Z");
    let l = setup(
        dir.path(),
        r#"{"n": 1, "at": "2026-12-19T09:00Z", "every": "1d", "note": "n", "state": "pending", "fired_at": "2026-12-18T09:00Z", "fires": 2, "acked_at": "2026-12-18T09:00Z"}"#,
        &[record(t0, vec![earlier]), record(t0 + 60, Vec::new())],
        &live_row("2026-12-18T09:00:30Z", &fired),
    );
    let rep = parity::load(&l, t0 - 60).unwrap();
    assert_eq!(rep.reminder_repeating_excluded, 2);
    assert_eq!(
        (
            rep.alerts.matched,
            rep.alerts.scheduler_only,
            rep.alerts.poller_only
        ),
        (0, 0, 0)
    );
    let text = parity::render(&rep);
    assert!(
        text.contains("repeating reminders excluded: 2"),
        "no exclusion count in:\n{text}"
    );
}

/// #13716 item 3: a one-time reminder the shadow raised while pending and
/// the owner acked before the live poller fired it leaves the comparison as
/// an ack race, with a proof line. Red at base: it is scheduler-only.
#[test]
fn parity_drops_a_shadow_only_reminder_acked_unfired_with_a_proof_line() {
    let dir = tempfile::tempdir().unwrap();
    let t0 = parse_iso(T0).unwrap();
    let key = reminder_key("t", 2, "2026-12-18T09:00Z");
    let l = setup(
        dir.path(),
        r#"{"n": 2, "at": "2026-12-18T09:00Z", "every": null, "note": "n", "state": "done"}"#,
        &[record(t0, vec![key])],
        "",
    );
    let rep = parity::load(&l, t0 - 60).unwrap();
    assert_eq!(rep.alerts.scheduler_only, 0);
    assert_eq!(rep.reminder_races.len(), 1, "{:?}", rep.reminder_races);
    let text = parity::render(&rep);
    assert!(
        text.contains("reminders acked unfired excluded: 1"),
        "no count in:\n{text}"
    );
    assert!(
        text.contains("t#2@2026-12-18T09:00Z"),
        "no proof line in:\n{text}"
    );
}

/// The race rule is narrow: a one-time reminder that fired (`fired_at`
/// set) stays counted when only the shadow raised it.
#[test]
fn parity_keeps_a_shadow_only_reminder_that_fired() {
    let dir = tempfile::tempdir().unwrap();
    let t0 = parse_iso(T0).unwrap();
    let key = reminder_key("t", 3, "2026-12-18T09:00Z");
    let l = setup(
        dir.path(),
        r#"{"n": 3, "at": "2026-12-18T09:00Z", "every": null, "note": "n", "state": "done", "fired_at": "2026-12-18T09:00Z", "fires": 1}"#,
        &[record(t0, vec![key])],
        "",
    );
    let rep = parity::load(&l, t0 - 60).unwrap();
    assert_eq!(rep.alerts.scheduler_only, 1);
    assert!(rep.reminder_races.is_empty());
    assert_eq!(rep.reminder_repeating_excluded, 0);
}
