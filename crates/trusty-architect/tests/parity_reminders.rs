//! #13716: reminder rows in the parity read.
//!
//! Why: an ack moves a repeating reminder's `at` forward and keeps the fired
//! `at` nowhere, so the shadow cannot see that it fired; a one-time reminder
//! acked while still pending was raised by the shadow and never fired live.
//! What: `parity::load` over a ledger holding each case. Repeating alert rows
//! leave both sides, counted per side, and a per-side difference fails the
//! verdict; repeating wakes stay in the wake join, counted for information.
//! An acked-unfired shadow row leaves only when the ledger ack comes after
//! the shadow raise and before the next live cycle start; else it stays
//! counted and listed. Off-grid,
//! unparsable-`every` and unreadable-ledger rows stay counted. Every
//! assertion reads only `Report` fields and `render()` text, so the file
//! compiles at the base commit and fails there on behaviour.
//! Test: this file.

mod sched_support;

use std::path::Path;

use sched_support::parity_pass::{self, START};
use sched_support::*;
use trusty_architect::classify::alerts::fingerprint;
use trusty_architect::sched::Layout;
use trusty_architect::sched::cutover::Thresholds;
use trusty_architect::sched::parity::{self, LiveAlert};
use trusty_architect::sched::shadow::{EventKey, ShadowAlert, ShadowRecord, WokenKey};
use trusty_architect::sched::slot::parse_iso;

const T0: &str = "2026-12-18T09:00:00Z";

fn record(slot: i64, keys: Vec<EventKey>) -> ShadowRecord {
    ShadowRecord {
        ts: parity_pass::iso(slot),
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

/// The ledger directory `parity` reads under `dir`.
fn ledger_dir(dir: &Path) -> std::path::PathBuf {
    dir.join("local/il/.trusty-mpm/datg")
}

/// Writes a ledger `state.json` that passes the store's shape test, with
/// one task `t` holding `reminder`, and `log` as its `log.jsonl`.
fn ledger(dir: &Path, reminder: &str, log: &str) {
    let d = ledger_dir(dir);
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(
        d.join("state.json"),
        format!(
            r#"{{"code": "ar", "v": 1, "next": {{}}, "goals": [], "items": [], "tasks": [{{"id": "t", "title": "task", "reminders": [{reminder}]}}]}}"#
        ),
    )
    .unwrap();
    std::fs::write(d.join("log.jsonl"), log).unwrap();
}

/// Writes the ledger, the shadow records and the live alert rows.
fn setup(dir: &Path, reminder: &str, records: &[ShadowRecord], live: &str) -> Layout {
    let l = layout(dir);
    std::fs::create_dir_all(dir.join("inbox")).unwrap();
    ledger(dir, reminder, "");
    let lines: String = records
        .iter()
        .map(|r| format!("{}\n", serde_json::to_string(r).unwrap()))
        .collect();
    std::fs::write(l.shadow_log(), lines).unwrap();
    std::fs::write(l.alerts(), live).unwrap();
    l
}

/// One live `poll-phases.jsonl` record: the cycle ended at `end` after
/// `total` seconds.
fn phase(end: &str, total: f64) -> String {
    format!("{{\"ts\":\"{end}\",\"total\":{total},\"phases\":{{}}}}\n")
}

/// The one-time reminder #2, due 09:00Z, acked while pending, never fired.
const ACKED_UNFIRED: &str =
    r#"{"n": 2, "at": "2026-12-18T09:00Z", "every": null, "note": "n", "state": "done"}"#;

/// The ledger event that marked #2 done, logged at minute `t`.
fn ack_event(t: &str) -> String {
    format!("{{\"t\":\"{t}\",\"id\":\"t\",\"ev\":\"update\",\"note\":\"reminder #2 done\"}}\n")
}

/// Shadow raised #2 at 09:00:00Z; the ledger acked it in minute `ack`; live
/// cycles are logged by `phases`.
fn acked_unfired(dir: &Path, ack: &str, phases: &str) -> parity::Report {
    let t0 = parse_iso(T0).unwrap();
    let key = reminder_key("t", 2, "2026-12-18T09:00Z");
    let l = setup(dir, ACKED_UNFIRED, &[record(t0, vec![key])], "");
    ledger(dir, ACKED_UNFIRED, &ack_event(ack));
    std::fs::write(dir.join("inbox/poll-phases.jsonl"), phases).unwrap();
    parity::load(&l, t0 - 60).unwrap()
}

/// AC2: a repeating reminder's rows leave both sides, counted per side.
/// The live poller fired #1 at 09:00Z and the owner acked it before the
/// shadow looked, so `at` moved on a day; the shadow raised the day before's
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
        text.contains("repeating reminders excluded: scheduler 1, poller 1"),
        "no per-side count in:\n{text}"
    );
}

/// #13716 point 1: the ledger ack (09:01Z) comes before the next live cycle
/// start after the raise (09:03:04.990Z), so the shadow-only row leaves with
/// a proof line naming all three times. A live cycle that started before
/// the raise does not count. Red at base: the row is scheduler-only.
#[test]
fn parity_drops_a_shadow_only_reminder_acked_before_the_next_live_cycle() {
    let dir = tempfile::tempdir().unwrap();
    let phases = phase("2026-12-18T08:59:30Z", 5.0) + &phase("2026-12-18T09:03:10Z", 5.0);
    let rep = acked_unfired(dir.path(), "2026-12-18T09:01Z", &phases);
    assert_eq!(rep.alerts.scheduler_only, 0);
    let text = parity::render(&rep);
    assert!(
        text.contains("reminders acked unfired excluded: 1"),
        "no count in:\n{text}"
    );
    let proof = text
        .lines()
        .find(|l| l.contains("t#2@2026-12-18T09:00Z"))
        .unwrap_or_default();
    for t in [
        "ack 2026-12-18T09:01Z",
        "shadow raise 2026-12-18T09:00:00Z",
        "next live cycle start 2026-12-18T09:03:04.990Z",
    ] {
        assert!(proof.contains(t), "no {t} in proof line {proof:?}:\n{text}");
    }
}

/// #13716 point 1, negative: a live cycle started between the raise and
/// the ack, so the live poller saw the reminder pending and due; the row is
/// not proved, stays scheduler-only and is listed. Red at base: no line.
#[test]
fn parity_keeps_an_acked_unfired_reminder_when_a_live_cycle_ran_before_the_ack() {
    let dir = tempfile::tempdir().unwrap();
    let phases = phase("2026-12-18T09:00:40Z", 5.0);
    let rep = acked_unfired(dir.path(), "2026-12-18T09:01Z", &phases);
    assert_eq!(rep.alerts.scheduler_only, 1);
    let text = parity::render(&rep);
    assert!(
        text.contains("reminders acked unfired excluded: 0"),
        "no zero count in:\n{text}"
    );
    assert!(
        text.contains(
            "acked unfired, not proved: alerts scheduler 2026-12-18T09:00:00Z t#2@2026-12-18T09:00Z"
        ),
        "row not listed in:\n{text}"
    );
}

/// #13716 ack guard: the ledger ack (08:58Z) comes before the shadow raise
/// (09:00:00Z), so it is no ack race even though it also precedes the next
/// live cycle start; the row stays scheduler-only and is listed with why.
#[test]
fn parity_keeps_an_acked_unfired_reminder_acked_before_the_shadow_raise() {
    let dir = tempfile::tempdir().unwrap();
    let phases = phase("2026-12-18T09:03:10Z", 5.0);
    let rep = acked_unfired(dir.path(), "2026-12-18T08:58Z", &phases);
    assert_eq!(rep.alerts.scheduler_only, 1);
    let text = parity::render(&rep);
    assert!(
        text.contains("reminders acked unfired excluded: 0"),
        "no zero count in:\n{text}"
    );
    let line = text
        .lines()
        .find(|l| l.contains("acked unfired, not proved: alerts scheduler 2026-12-18T09:00:00Z t#2@2026-12-18T09:00Z"))
        .unwrap_or_default();
    assert!(
        line.contains("the ack can be before the shadow raise"),
        "no reason in line {line:?}:\n{text}"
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
    let text = parity::render(&rep);
    assert!(
        text.contains("repeating reminders excluded: scheduler 0, poller 0"),
        "no per-side count in:\n{text}"
    );
    assert!(
        text.contains("reminders acked unfired excluded: 0"),
        "{text}"
    );
}

/// #13716 point 4: a repeating row whose `at` is off the `every` grid stays
/// counted. Red at base: no per-side count line.
#[test]
fn parity_keeps_a_repeating_reminder_row_off_the_every_grid() {
    let dir = tempfile::tempdir().unwrap();
    let t0 = parse_iso(T0).unwrap();
    let off = reminder_key("t", 1, "2026-12-18T09:30Z");
    let l = setup(
        dir.path(),
        r#"{"n": 1, "at": "2026-12-19T09:00Z", "every": "1d", "note": "n", "state": "pending"}"#,
        &[record(t0, vec![off])],
        "",
    );
    let rep = parity::load(&l, t0 - 60).unwrap();
    assert_eq!(rep.alerts.scheduler_only, 1);
    let text = parity::render(&rep);
    assert!(
        text.contains("repeating reminders excluded: scheduler 0, poller 0"),
        "{text}"
    );
}

/// #13716 point 4: an `every` that does not parse excludes nothing, under
/// either rule, even with the reminder done and never fired.
#[test]
fn parity_excludes_nothing_for_an_unparsable_every() {
    let dir = tempfile::tempdir().unwrap();
    let t0 = parse_iso(T0).unwrap();
    let key = reminder_key("t", 4, "2026-12-18T09:00Z");
    let l = setup(
        dir.path(),
        r#"{"n": 4, "at": "2026-12-18T09:00Z", "every": "fortnightly", "note": "n", "state": "done"}"#,
        &[record(t0, vec![key])],
        "",
    );
    let rep = parity::load(&l, t0 - 60).unwrap();
    assert_eq!(rep.alerts.scheduler_only, 1);
    let text = parity::render(&rep);
    assert!(
        text.contains("repeating reminders excluded: scheduler 0, poller 0"),
        "{text}"
    );
    assert!(
        text.contains("reminders acked unfired excluded: 0"),
        "{text}"
    );
}

/// #13716 point 4: an unreadable ledger excludes nothing and prints why.
#[test]
fn parity_excludes_nothing_when_the_ledger_is_unreadable() {
    let dir = tempfile::tempdir().unwrap();
    let t0 = parse_iso(T0).unwrap();
    let earlier = reminder_key("t", 1, "2026-12-17T09:00Z");
    let l = setup(dir.path(), "", &[record(t0, vec![earlier])], "");
    std::fs::write(ledger_dir(dir.path()).join("state.json"), "not json").unwrap();
    let rep = parity::load(&l, t0 - 60).unwrap();
    assert_eq!(rep.alerts.scheduler_only, 1);
    let text = parity::render(&rep);
    assert!(
        text.contains("reminder ledger unreadable, no reminder row excluded:"),
        "no reason in:\n{text}"
    );
    assert!(
        text.contains("repeating reminders excluded: scheduler 0, poller 0"),
        "{text}"
    );
}

/// #13716 points 4 and 5: a rule-decided woken key of a repeating reminder
/// is counted on the scheduler wake side and stays in the wake join; a
/// Haiku-decided one stays with the Haiku exclusion and is not counted.
/// Shadow: one alert and one rule wake; live: one alert and no wake, so the
/// alert counts agree (1 and 1) and the wake is scheduler-only.
#[test]
fn parity_counts_rule_woken_repeating_keys_and_skips_haiku_ones() {
    let dir = tempfile::tempdir().unwrap();
    let t0 = parse_iso(T0).unwrap();
    let fired = reminder_key("t", 1, "2026-12-18T09:00Z");
    let earlier = reminder_key("t", 1, "2026-12-17T09:00Z");
    let mut r = record(t0, vec![earlier.clone()]);
    r.woken_keys = Some(vec![
        WokenKey {
            key: earlier.clone(),
            haiku: false,
        },
        WokenKey {
            key: earlier,
            haiku: true,
        },
    ]);
    let l = setup(
        dir.path(),
        r#"{"n": 1, "at": "2026-12-19T09:00Z", "every": "1d", "note": "n", "state": "pending"}"#,
        &[r],
        &live_row("2026-12-18T09:00:30Z", &fired),
    );
    let rep = parity::load(&l, t0 - 60).unwrap();
    assert_eq!(rep.wakes.scheduler_only, 1);
    assert_eq!(rep.haiku_excluded, 1);
    let text = parity::render(&rep);
    assert!(
        text.contains("repeating reminders excluded: scheduler 1, poller 1"),
        "{text}"
    );
    assert!(
        text.contains("repeating reminder wakes kept in the wake join: scheduler 1, poller 0"),
        "{text}"
    );
}

/// The verdict thresholds for `n` passing cycles; 100% so any stray
/// unmatched row fails.
fn strict(n: u64) -> Thresholds {
    Thresholds {
        since_s: 86_400,
        min_cycles: n,
        min_match_pct: 100.0,
        force: false,
    }
}

/// Five passing cycles from [`START`], plus `shadow` repeating-reminder keys
/// in the first record and `live` repeating-reminder rows four cycles later
/// (outside the fallback window), with the reminder in the ledger. `wake`
/// adds a rule wake for the first shadow key to the first record and a live
/// rule wake ten seconds in whose triage `id` names no alert row (keyless).
fn verdict_report(dir: &Path, shadow: &[&str], live: &[&str], wake: bool) -> parity::Report {
    let l = layout(dir);
    let (mut records, mut rows) = parity_pass::cycles(5);
    if let Some(keys) = records[0].alert_keys.as_mut() {
        keys.extend(shadow.iter().map(|at| reminder_key("t", 1, at)));
    }
    if wake {
        records[0].woken_keys = Some(vec![WokenKey {
            key: reminder_key("t", 1, shadow[0]),
            haiku: false,
        }]);
        let row = format!(
            "{{\"ts\": \"{}\", \"decision\": \"wake\", \"path\": \"rule\", \"id\": \"unknown\", \"session\": \"\", \"kind\": \"reminder\"}}\n",
            parity_pass::iso(START + 10)
        );
        std::fs::create_dir_all(l.root.join("inbox")).unwrap();
        std::fs::write(l.root.join("inbox/triage.jsonl"), row).unwrap();
    }
    rows.extend(live.iter().map(|at| LiveAlert {
        ts: START + 4 * 60 + 10,
        key: ShadowAlert {
            session: String::new(),
            kind: "reminder".into(),
        },
        fingerprint: Some(reminder_key("t", 1, at).fingerprint),
    }));
    parity_pass::write(&l, &records, &rows).unwrap();
    ledger(
        dir,
        r#"{"n": 1, "at": "2026-11-22T14:00Z", "every": "1d", "note": "n", "state": "pending"}"#,
        "",
    );
    parity::load(&l, START - 60).unwrap()
}

/// #13716 point 2: equal per-side counts leave the verdict to the rest of
/// the report, which passes. Red at base: both rows stay unmatched.
#[test]
fn parity_verdict_passes_with_equal_repeating_reminder_counts() {
    let dir = tempfile::tempdir().unwrap();
    let rep = verdict_report(
        dir.path(),
        &["2026-11-20T14:00Z"],
        &["2026-11-21T14:00Z"],
        false,
    );
    assert_eq!((rep.alerts.scheduler_only, rep.alerts.poller_only), (0, 0));
    assert!(rep.passes(&strict(5)), "{}", parity::render(&rep));
    let text = parity::render_with(&rep, &strict(5));
    assert!(
        text.contains("repeating reminders excluded: scheduler 1, poller 1"),
        "{text}"
    );
}

/// #13716 alert-only verdict: the shadow woke for a repeating reminder by
/// its key, the live wake row has no key, and the alert counts agree (1 and
/// 1). The wake pairs by session and kind and the verdict passes; the wake
/// counts (1 and 0) are printed only.
#[test]
fn parity_verdict_passes_with_a_keyless_live_repeating_reminder_wake() {
    let dir = tempfile::tempdir().unwrap();
    let rep = verdict_report(
        dir.path(),
        &["2026-11-20T14:00Z"],
        &["2026-11-21T14:00Z"],
        true,
    );
    assert_eq!((rep.wakes.matched, rep.wakes.poller_only), (1, 0));
    assert!(rep.passes(&strict(5)), "{}", parity::render(&rep));
    let text = parity::render_with(&rep, &strict(5));
    assert!(
        text.contains("repeating reminders excluded: scheduler 1, poller 1"),
        "{text}"
    );
    assert!(
        text.contains("repeating reminder wakes kept in the wake join: scheduler 1, poller 0"),
        "{text}"
    );
    assert!(text.contains("verdict: PASS"), "{text}");
}

/// #13716 point 2: a one-sided repeating reminder (shadow 0, live 2) fails
/// the verdict even though every compared row matches. Red at base: the
/// live rows stay poller-only.
#[test]
fn parity_verdict_fails_on_a_one_sided_repeating_reminder() {
    let dir = tempfile::tempdir().unwrap();
    let rep = verdict_report(
        dir.path(),
        &[],
        &["2026-11-20T14:00Z", "2026-11-21T14:00Z"],
        false,
    );
    assert_eq!((rep.alerts.scheduler_only, rep.alerts.poller_only), (0, 0));
    assert!(!rep.passes(&strict(5)));
    let text = parity::render_with(&rep, &strict(5));
    assert!(
        text.contains("repeating reminders excluded: scheduler 0, poller 2"),
        "{text}"
    );
    assert!(text.contains("verdict: FAIL"), "{text}");
}

/// #13716: a live repeating wake keeps its key. The shadow woke for a
/// one-time reminder B that live never woke for; live woke, by key, for the
/// repeating reminder A, whose fire the shadow cannot see. B stays
/// scheduler-only and the wake match is not 100%, so the verdict fails.
#[test]
fn parity_verdict_fails_when_a_keyed_live_repeating_wake_has_no_shadow_match() {
    let dir = tempfile::tempdir().unwrap();
    let l = layout(dir.path());
    let (mut records, mut rows) = parity_pass::cycles(5);
    if let Some(keys) = records[0].alert_keys.as_mut() {
        keys.push(reminder_key("t", 1, "2026-11-20T14:00Z"));
    }
    records[0].woken_keys = Some(vec![WokenKey {
        key: reminder_key("u", 1, "2026-11-25T09:00Z"),
        haiku: false,
    }]);
    let alert_ts = START + 4 * 60 + 10;
    let a = reminder_key("t", 1, "2026-11-21T14:00Z");
    rows.push(LiveAlert {
        ts: alert_ts,
        key: ShadowAlert {
            session: String::new(),
            kind: "reminder".into(),
        },
        fingerprint: Some(a.fingerprint.clone()),
    });
    let id = parity::alert_id("", "reminder", &a.fingerprint, &parity_pass::iso(alert_ts));
    let wake = format!(
        "{{\"ts\": \"{}\", \"decision\": \"wake\", \"path\": \"rule\", \"id\": \"{id}\", \"session\": \"\", \"kind\": \"reminder\"}}\n",
        parity_pass::iso(START + 10)
    );
    parity_pass::write(&l, &records, &rows).unwrap();
    std::fs::write(l.root.join("inbox/triage.jsonl"), wake).unwrap();
    ledger(
        dir.path(),
        r#"{"n": 1, "at": "2026-11-22T14:00Z", "every": "1d", "note": "n", "state": "pending"}"#,
        "",
    );
    let rep = parity::load(&l, START - 60).unwrap();
    assert!(rep.wakes.scheduler_only >= 1, "{}", parity::render(&rep));
    assert!(!rep.passes(&strict(5)));
    let text = parity::render_with(&rep, &strict(5));
    assert!(
        text.contains("repeating reminder wakes kept in the wake join: scheduler 0, poller 1"),
        "{text}"
    );
    assert!(text.contains("verdict: FAIL"), "{text}");
}
