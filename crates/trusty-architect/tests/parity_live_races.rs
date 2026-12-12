//! #11826 follow-up (Architect, 2026-12-12 03:38Z): the idle-adopt and
//! dialog-overrun races leave the comparison only when logged times prove
//! them; anything less stays counted and is listed as a possible race. And
//! the shadow record carries the `load15` its band row printed. Synthetic
//! sessions, ids and times only.
//!
//! The fixture: 60 s shadow cycles at 00:00 (ok), 00:01 (ok, started
//! 00:01:10, raises stale `idle` rows for `tm-i` and `tm-j`), 00:02 (ok), a
//! 00:03 slot skipped as an overrun (`runs.jsonl`) and 00:04 (ok). Live
//! cycles (`poll-phases.jsonl`): one from about 00:00:51 to 00:01:30, one
//! from about 00:02:00 to 00:02:20. Live rows: `tm-i`'s next idle_since is
//! 00:02:00 (a later live cycle start), `tm-j`'s is 00:01:40 (none); dialog
//! `fb7f65b5dec7` on `tm-d` at 00:02:30 (between the 00:02 and 00:04 shadow
//! captures, the 00:03 slot an overrun) and dialog `d2` on `tm-n` at
//! 00:00:30 (no overrun between its captures).

mod common;
mod sched_support;

use std::fs;
use std::path::Path;

use common::{key, record};
use sched_support::{T0, layout, ok};
use trusty_architect::sched::config::PollJob;
use trusty_architect::sched::parity;
use trusty_architect::sched::shadow;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

/// `since-<T0 - 600>-<hash>`: the stale epoch the shadow adopted.
const I_STALE: &str = "since-1700005800-aaaa";
const J_STALE: &str = "since-1700005800-cccc";
/// The live next idle rows: 00:02:00 is a live cycle start, 00:01:40 is not.
const I_NEXT: &str = "since-1700006520-bbbb";
const J_NEXT: &str = "since-1700006500-dddd";
const DIALOG: &str = "fb7f65b5dec7";

/// A dry run whose cycle raised a band row, and one that raised nothing.
const BAND_OUT: &str = "\
2026-11-21T14:33:05Z panes=3 new=1 woken=0 logged=1 suppressed=0 wake=none architect=ok
  would alert: band: builder band open -> hold (load15 9.4/16 cores, 120 GiB free, mem 30% free, swap activity 0 pages)
";
const QUIET_OUT: &str = "\
2026-11-21T14:34:05Z panes=3 new=0 woken=0 logged=0 suppressed=0 wake=none architect=ok
";

fn iso(hms: &str) -> String {
    format!("2023-11-15T{hms}Z")
}

fn alert_row(hms: &str, s: &str, k: &str, f: &str) -> String {
    format!(
        "{{\"ts\": \"{}\", \"session\": \"{s}\", \"pane\": \"\", \"kind\": \"{k}\", \"fingerprint\": \"{f}\"}}\n",
        iso(hms)
    )
}

fn run_row(slot: i64, outcome: &str) -> String {
    format!(
        "{{\"ts\": \"x\", \"job\": \"poll\", \"slot\": {slot}, \"start\": {slot}, \"end\": {}, \"exit\": null, \"outcome\": \"{outcome}\"}}\n",
        slot + 20
    )
}

fn phases_row(end: &str, total: f64) -> String {
    format!(
        "{{\"ts\": \"{}\", \"phases\": {{\"owner_alerts\": 1.0, \"wake\": 1.0}}, \"total\": {total}}}\n",
        iso(end)
    )
}

/// The fixture in the module doc; `phases` false writes no
/// `poll-phases.jsonl`, so no live cycle bounds a shadow start.
fn fixture(dir: &Path, phases: bool) -> TestResult<parity::Report> {
    let l = layout(dir);
    fs::create_dir_all(dir.join("inbox"))?;
    fs::create_dir_all(dir.join("local/meta"))?;
    let stale = vec![key("tm-i", "idle", I_STALE), key("tm-j", "idle", J_STALE)];
    let mut adopt = record(T0 + 60, stale, vec![]);
    adopt.ts = iso("00:01:10");
    let records = [
        record(T0, vec![], vec![]),
        adopt,
        record(T0 + 120, vec![], vec![]),
        record(T0 + 240, vec![], vec![]),
    ];
    let mut log = String::new();
    for r in &records {
        log += &format!("{}\n", serde_json::to_string(r)?);
    }
    fs::write(l.shadow_log(), log)?;
    let runs = run_row(T0, "ok")
        + &run_row(T0 + 60, "ok")
        + &run_row(T0 + 120, "ok")
        + &run_row(T0 + 180, "overrun")
        + &run_row(T0 + 240, "ok");
    fs::write(l.runs(), runs)?;
    let rows = alert_row("00:00:30", "tm-n", "dialog", "d2")
        + &alert_row("00:02:30", "tm-d", "dialog", DIALOG)
        + &alert_row("00:12:00", "tm-i", "idle", I_NEXT)
        + &alert_row("00:12:00", "tm-j", "idle", J_NEXT);
    fs::write(l.alerts(), rows)?;
    if phases {
        let text = phases_row("00:01:30", 40.0) + &phases_row("00:02:20", 20.0);
        fs::write(dir.join("inbox/poll-phases.jsonl"), text)?;
    }
    Ok(parity::load(&l, T0)?)
}

/// B(i): a shadow cycle that started inside a live cycle, whose pane's next
/// live idle_since is a later live cycle start, adopted the stale epoch the
/// live cycle had not yet saved: its `idle` row leaves the comparison.
/// Red on 614db4d287: `tm-i`'s row was counted (scheduler-only 2).
#[test]
fn live_races_exclude_a_proven_idle_adopt() -> TestResult {
    let dir = tempfile::tempdir()?;
    let rep = fixture(dir.path(), true)?;
    assert_eq!(rep.alerts.scheduler_only, 1, "tm-j in: {rep:?}");
    let text = parity::render(&rep);
    assert!(
        text.contains("live-state raced rows excluded (#11826): alerts 2 (idle adopt 1, dialog overrun 1), wakes 0 (idle adopt 0, dialog overrun 0)\n"),
        "{text}"
    );
    let row = format!(
        "  alerts scheduler-only {I_STALE}@2023-11-15T00:01:00Z tm-i: proven: the shadow cycle started 2023-11-15T00:01:10Z, inside the live cycle that started by 2023-11-15T00:00:51.010Z and ended 2023-11-15T00:01:30Z, before that cycle saved its idle state; the next live idle_since for tm-i, 2023-11-15T00:02:00Z, is the start of the later live cycle that started 2023-11-15T00:01:59.990Z-2023-11-15T00:02:01.010Z\n"
    );
    assert!(text.contains(&row), "{text}");
    Ok(())
}

/// B(i) negative: `tm-j`'s next live idle_since (00:01:40) is no live cycle
/// start, so its row stays counted and is listed as a possible race; with
/// no `poll-phases.jsonl` `tm-i` stays counted too.
/// Red on 614db4d287: no possible-race line for `tm-j`.
#[test]
fn live_races_keep_and_list_an_unproven_idle_adopt() -> TestResult {
    let dir = tempfile::tempdir()?;
    let rep = fixture(dir.path(), true)?;
    let text = parity::render(&rep);
    let j = format!(
        "  possible race: alerts scheduler-only {J_STALE}@2023-11-15T00:01:00Z tm-j: idle adopt not proven: the next live idle_since for tm-j, 2023-11-15T00:01:40Z, is no later live cycle start\n"
    );
    assert!(text.contains(&j), "{text}");
    let dir = tempfile::tempdir()?;
    let rep = fixture(dir.path(), false)?;
    assert_eq!(rep.alerts.scheduler_only, 2, "both in: {rep:?}");
    let text = parity::render(&rep);
    let i = format!(
        "  possible race: alerts scheduler-only {I_STALE}@2023-11-15T00:01:00Z tm-i: idle adopt not proven: no live cycle in poll-phases.jsonl provably holds the shadow start 2023-11-15T00:01:10Z\n"
    );
    assert!(text.contains(&i), "{text}");
    Ok(())
}

/// Critic HIGH 2: a `poll-phases.jsonl` line whose `ts` does not parse can
/// hide the live cycle that holds the shadow start, so no idle row is
/// proven while one is dropped. Red on 102b9986a0: the line was dropped
/// silently and `tm-i` excluded (scheduler-only 1).
#[test]
fn live_races_keep_an_idle_adopt_when_a_phases_line_is_unreadable() -> TestResult {
    let dir = tempfile::tempdir()?;
    fixture(dir.path(), true)?;
    let path = dir.path().join("inbox/poll-phases.jsonl");
    let bad = r#"{"ts": "2023-11-15T00:01:45+01:00", "phases": {}, "total": 1.0}"#;
    fs::write(&path, fs::read_to_string(&path)? + bad + "\n")?;
    let rep = parity::load(&layout(dir.path()), T0)?;
    assert_eq!(rep.alerts.scheduler_only, 2, "both in: {rep:?}");
    let text = parity::render(&rep);
    let i = format!(
        "  possible race: alerts scheduler-only {I_STALE}@2023-11-15T00:01:00Z tm-i: idle adopt not proven: proof inputs unreadable: poll-phases.jsonl 1, shadow start times 0\n"
    );
    assert!(text.contains(&i), "{text}");
    Ok(())
}

/// B(ii): a poller-only dialog captured strictly between two consecutive ok
/// shadow captures, the slot between them a logged overrun, and absent from
/// both captures, leaves the comparison.
/// Red on 614db4d287: it was counted (poller-only 2).
#[test]
fn live_races_exclude_a_dialog_in_an_overrun_gap() -> TestResult {
    let dir = tempfile::tempdir()?;
    let rep = fixture(dir.path(), true)?;
    assert_eq!(rep.alerts.poller_only, 1, "tm-d out, tm-n in: {rep:?}");
    let text = parity::render(&rep);
    let row = format!(
        "  alerts poller-only {DIALOG}@2023-11-15T00:02:30Z tm-d: proven: captured between the ok shadow cycles that started 2023-11-15T00:02:00Z and 2023-11-15T00:04:00Z, whose slot 2023-11-15T00:03:00Z was skipped as an overrun; neither shadow capture holds a tm-d dialog\n"
    );
    assert!(text.contains(&row), "{text}");
    Ok(())
}

/// B(ii) negative: no overrun between the captures around `tm-n`'s dialog,
/// so it stays counted and is listed as a possible race.
/// Red on 614db4d287: no possible-race line for `tm-n`.
#[test]
fn live_races_keep_and_list_a_dialog_without_an_overrun() -> TestResult {
    let dir = tempfile::tempdir()?;
    let rep = fixture(dir.path(), true)?;
    let kinds = &rep.alerts_by_kind.kinds;
    assert_eq!(kinds.get("dialog").map(|c| c.poller_only), Some(1));
    let text = parity::render(&rep);
    let n = "  possible race: alerts poller-only d2@2023-11-15T00:00:30Z tm-n: dialog overrun not proven: no overrun slot logged between the ok shadow cycles that started 2023-11-15T00:00:00Z and 2023-11-15T00:01:10Z\n";
    assert!(text.contains(n), "{text}");
    assert!(
        text.contains("listed, still counted (#11826): possible race 2, not a race 0, window edge 0\nlisted, not counted (#13397): not compared (failed shadow run) 0\n"),
        "{text}"
    );
    Ok(())
}

/// C: the shadow record carries the `load15` its band row printed, so a
/// later window can prove a band row; a cycle with no band row carries none.
/// Red on 614db4d287: the record had no `band_load15`.
#[test]
fn shadow_record_carries_the_band_load15() -> TestResult {
    let dir = tempfile::tempdir()?;
    let l = layout(dir.path());
    let (spec, ctx) = shadow::plan(&l, &PollJob::default(), vec![], T0)?;
    fs::write(&spec.stdout, BAND_OUT)?;
    shadow::record(&l, &ctx, &ok(), T0, T0)?;
    fs::write(&spec.stdout, QUIET_OUT)?;
    shadow::record(&l, &ctx, &ok(), T0 + 60, T0 + 60)?;
    let text = fs::read_to_string(l.shadow_log())?;
    let v: Vec<serde_json::Value> = text
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?;
    assert_eq!(v[0]["band_load15"].as_str(), Some("9.4/16"), "{text}");
    assert!(v[1].get("band_load15").is_none(), "{text}");
    Ok(())
}
