//! The `owner_answer` race, and the rows parity lists
//! (#11826 Architect ruling, 2026-12-12 03:32Z).
//!
//! Why: a row leaves the match percent only when timestamps prove its race
//! (the #11826 Dfp rule and the 2026-11-28 `owner_answer` ruling). A row
//! whose race is only inferred, a row the logged times rule out as a race
//! and a row at the window's end edge stay counted, but the report must show
//! them. A live row in a failed or overrun shadow slot is listed too; the
//! join never counted it (#13397).
//! What: [`timeline`] reads each ok shadow cycle's start (the record's `ts`,
//! else its slot), end (`runs.jsonl`) and PM-intake read (#13397), the
//! failed shadow slots, and each live cycle's owner-read bounds from
//! `inbox/poll-phases.jsonl`.
//! [`owner_races`] picks the scheduler-only `owner_answer` rows whose
//! `answered_at` is later than the latest possible owner read of the last
//! live cycle that may have started by the shadow cycle start; the shadow
//! raised the row, so its read was at or after `answered_at`. [`edges`] and
//! [`uncompared`] list the window-edge and failed-slot rows; [`summary`] and
//! [`render`] print the counts and the rows.
//! Test: `race_rules_exclude_an_owner_answer_answered_after_the_live_read`,
//! `race_rules_keep_an_owner_answer_when_the_live_read_is_unbounded`,
//! `race_rules_list_edge_and_failed_run_rows_without_excluding_them`,
//! `intake_record_unreadable_keeps_the_row_listed_and_counted`,
//! `race_rules_count_and_list_an_ack_inside_the_shadow_cycle`.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::engine_run::POLL_JOB;
use super::parity::{LiveAlert, LiveWake};
use super::parity_ack::{AckRace, Evidence};
use super::parity_intake::ShadowLaps;
use super::parity_kind::{ByKind, Unmatched};
use super::shadow::ShadowRecord;
use super::slot::parse_iso;
use crate::classify::alerts::iso;

/// The kind the owner-read rule applies to.
pub const OWNER_ANSWER: &str = "owner_answer";

/// The `fleet-poll.py` `cycle()` laps that run after the owner reads
/// (`owner_answer_alerts` at :2948, lap `owner_alerts` at :2965).
pub const AFTER_OWNER_LAPS: [&str; 7] = [
    "deps",
    "fleet_alerts",
    "host",
    "canaries",
    "dedup_write",
    "triage",
    "wake",
];

/// Slack for the laps' 1 ms rounding, in ms.
const LAP_SLACK_MS: i64 = 10;

/// A listed row's class: an ack inside the shadow cycle.
pub const POSSIBLE: &str = "possible race";
/// A listed row's class: within one poll interval of the window's end.
pub const EDGE: &str = "window edge";
/// A listed row's class: a live row in a failed shadow slot.
pub const FAILED_RUN: &str = "not compared (failed shadow run)";
/// A listed row's class: the shadow's PM-intake read rules the ack race
/// out (#13397).
pub const NOT_A_RACE: &str = "not a race";

/// One ok shadow cycle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShadowCycle {
    /// The slot, Unix seconds.
    pub slot: i64,
    /// The start: the record's `ts`, else its slot.
    pub start: i64,
    /// The end from `runs.jsonl`, when logged.
    pub end: Option<i64>,
    /// The join window, seconds.
    pub interval: i64,
    /// The record's alerts as (session, kind) (#11826: dialog overrun).
    pub alerts: Vec<(String, String)>,
    /// The PM-intake read's start and end, Unix ms; `None` when the record
    /// has none or it does not parse (#13397).
    pub intake: Option<(i64, i64)>,
}

/// One live cycle's owner-read bounds, from a `poll-phases.jsonl` record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveRead {
    /// The earliest the cycle can have started, ms: `ts - total`.
    pub start_lo_ms: i64,
    /// The latest the cycle can have started, ms: `ts + 1 s - total`.
    pub start_hi_ms: i64,
    /// The record's `ts`, the cycle end truncated to the second.
    pub end: i64,
    /// The laps after the owner reads, ms.
    pub after_ms: i64,
    /// The latest the owner read can have been, ms: `ts + 1 s - after`.
    pub read_hi_ms: i64,
}

/// What the race rules read besides the joined events.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Timeline {
    /// The ok shadow cycles.
    pub cycles: Vec<ShadowCycle>,
    /// The failed shadow slots: slot, interval, why.
    pub failed: Vec<(i64, i64, String)>,
    /// The live cycles' owner-read bounds.
    pub live_reads: Vec<LiveRead>,
    /// The `poll` slots `runs.jsonl` logged as `overrun` (#11826).
    pub overruns: Vec<i64>,
    /// The live idle rows: session, time, `idle_since` (#11826; filled by
    /// the caller from [`super::parity_live::idle_epochs`]).
    pub live_idle: Vec<(String, i64, i64)>,
    /// `poll-phases.jsonl` lines that did not parse, plus unreadable files.
    pub dropped_phases: u64,
    /// Ok shadow records whose `ts` did not parse to a whole second.
    pub dropped_starts: u64,
    /// Each ok shadow cycle's read bounds from its own lap log, by slot
    /// (#11826; filled by [`super::parity_intake::fill`]).
    pub shadow_laps: BTreeMap<i64, ShadowLaps>,
    /// Shadow lap-log lines that did not parse, plus unreadable files.
    pub shadow_laps_unreadable: u64,
    /// The owner-queue `items` directory, for an item's `relayed_at`
    /// (#11826; set by the caller, empty reads nothing).
    pub items_dir: PathBuf,
}

impl Timeline {
    /// Every unreadable proof input; while above 0 no `owner_answer` or
    /// `idle` row is proven (#11826 critic round).
    pub fn dropped(&self) -> u64 {
        self.dropped_phases + self.dropped_starts
    }

    /// The listed reason while [`Timeline::dropped`] is above 0.
    pub fn dropped_why(&self) -> String {
        format!(
            "proof inputs unreadable: poll-phases.jsonl {}, shadow start times {}",
            self.dropped_phases, self.dropped_starts
        )
    }
}

/// One row the report lists; every class but [`FAILED_RUN`] is counted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    /// [`POSSIBLE`], [`NOT_A_RACE`], [`EDGE`] or [`FAILED_RUN`].
    pub class: &'static str,
    /// `alerts` or `wakes`.
    pub section: &'static str,
    /// The row.
    pub row: Unmatched,
    /// The times that place it.
    pub why: String,
}

impl Listed {
    /// `<class>: <section> <side> <id>@<at> <session>: <why>`.
    pub fn line(&self) -> String {
        let (class, section, why) = (self.class, self.section, &self.why);
        format!("{class}: {section} {}: {why}", head(&self.row))
    }
}

/// `<side> <id>@<at> <session>`, `-` for a missing id or session.
pub(crate) fn head(u: &Unmatched) -> String {
    let side = if u.poller {
        "poller-only"
    } else {
        "scheduler-only"
    };
    let id = u.fingerprint.as_deref().unwrap_or("-");
    let session = if u.session.is_empty() {
        "-"
    } else {
        &u.session
    };
    format!("{side} {id}@{} {session}", iso(u.ts as f64))
}

/// `YYYY-MM-DDTHH:MM:SS.mmmZ` for Unix milliseconds.
pub(crate) fn iso_ms(ms: i64) -> String {
    let (secs, frac) = (iso(ms.div_euclid(1000) as f64), ms.rem_euclid(1000));
    format!("{}.{frac:03}Z", secs.trim_end_matches('Z'))
}

/// Unix ms of a UTC ISO time with optional fraction (`Z` or `+00:00`);
/// digits past the millisecond are cut, which only moves the time earlier.
pub(crate) fn parse_ms(text: &str) -> Option<i64> {
    let t = text
        .strip_suffix('Z')
        .or_else(|| text.strip_suffix("+00:00"))?;
    let (whole, frac) = t.split_once('.').unwrap_or((t, ""));
    if !frac.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let ms: i64 = format!("{frac:0<3}").get(..3)?.parse().ok()?;
    Some(parse_iso(whole)? * 1000 + ms)
}

/// A record's PM-intake read as (start, end) Unix ms; `None` when absent,
/// unreadable or ending before it starts (#13397: the row then keeps
/// today's rule, listed and counted).
/// Test: `intake_record_unreadable_keeps_the_row_listed_and_counted`.
pub(crate) fn intake_ms(r: &ShadowRecord) -> Option<(i64, i64)> {
    let i = r.pm_intake.as_ref()?;
    let (start, end) = (parse_ms(&i.ts)?, parse_ms(&i.end)?);
    (start <= end).then_some((start, end))
}

/// Unix seconds of a shadow record's `ts`, `None` unless a whole UTC second.
fn start_s(ts: &str) -> Option<i64> {
    let ms = parse_ms(ts)?;
    (ms % 1000 == 0).then_some(ms / 1000)
}

/// The listed reason when no phases record bounds the live read.
const NO_LIVE_READ: &str =
    "no poll-phases.jsonl record of a live cycle that started by the shadow start";

/// The lines of `path`; none when it cannot be read. #13716: also `parity::load`'s reader.
pub(super) fn read_lines(path: &Path) -> Vec<String> {
    std::fs::read_to_string(path)
        .map(|t| t.lines().map(str::to_owned).collect())
        .unwrap_or_default()
}

/// One `poll-phases.jsonl` record's bounds; `None` when `ts` or `total` is
/// unreadable.
fn live_read(line: &str) -> Option<LiveRead> {
    let v: Value = serde_json::from_str(line).ok()?;
    // #11826 critic HIGH 2: RFC 3339 with a fraction, `Z` or `+00:00`; the
    // record's second, as the bounds below assume.
    let end = parse_ms(v["ts"].as_str()?)?.div_euclid(1000);
    let total = v["total"].as_f64()?;
    let phases = v["phases"].as_object()?;
    let after: f64 = AFTER_OWNER_LAPS
        .iter()
        .filter_map(|k| phases.get(*k)?.as_f64())
        .sum();
    let ms = |s: f64| (s * 1000.0).round() as i64;
    Some(LiveRead {
        start_lo_ms: end * 1000 - ms(total) - LAP_SLACK_MS,
        start_hi_ms: end * 1000 + 1000 - ms(total) + LAP_SLACK_MS,
        end,
        after_ms: ms(after),
        read_hi_ms: end * 1000 + 1000 - ms(after) + LAP_SLACK_MS,
    })
}

/// The [`Timeline`] of `records` (every shadow record in the report), the
/// `runs.jsonl` at `runs` and the `poll-phases.jsonl` files `phases`.
///
/// Why: the ruling proves a race only from logged times (#11826).
/// What: an ok record is a [`ShadowCycle`] with its `runs.jsonl` end (the
/// `poll` row with its slot and outcome `ok`). A failed record is a failed
/// slot; so is a `poll` run neither `ok` nor `skipped` whose slot has no
/// record, with the records' widest interval; an `overrun` run is also kept
/// in `overruns`. Missing files read as empty; `live_idle` is left empty.
/// Test: `race_rules_list_edge_and_failed_run_rows_without_excluding_them`.
pub fn timeline(records: &[ShadowRecord], runs: &Path, phases: &[PathBuf]) -> Timeline {
    let mut ends: HashMap<i64, i64> = HashMap::new();
    let mut failed_runs = Vec::new();
    for line in read_lines(runs) {
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let row = (v["slot"].as_i64(), v["end"].as_i64(), v["outcome"].as_str());
        let (Some(slot), Some(end), Some(outcome)) = row else {
            continue;
        };
        match (v["job"].as_str() == Some(POLL_JOB), outcome) {
            (false, _) | (true, "skipped") => {}
            (true, "ok") => {
                ends.insert(slot, end);
            }
            (true, o) => failed_runs.push((slot, o.to_owned())),
        }
    }
    // #11826: the dialog-overrun rule needs the skipped slots by name.
    let overruns = failed_runs
        .iter()
        .filter(|(_, o)| o == "overrun")
        .map(|(slot, _)| *slot)
        .collect();
    let widest = records.iter().map(|r| r.interval_s as i64).max();
    // #11826 critic HIGH 2: a start that does not parse to a whole second
    // is counted; the slot stands in only for the pm_message rule, where
    // an earlier start is the stricter bound.
    let dropped_starts = records
        .iter()
        .filter(|r| r.ok && start_s(&r.ts).is_none())
        .count() as u64;
    let cycles = records
        .iter()
        .filter(|r| r.ok)
        .map(|r| ShadowCycle {
            slot: r.slot,
            start: start_s(&r.ts).unwrap_or(r.slot),
            end: ends.get(&r.slot).copied(),
            interval: r.interval_s as i64,
            alerts: r
                .alerts
                .iter()
                .map(|a| (a.session.clone(), a.kind.clone()))
                .collect(),
            intake: intake_ms(r),
        })
        .collect();
    let mut failed: Vec<(i64, i64, String)> = records
        .iter()
        .filter(|r| !r.ok)
        .map(|r| {
            let why = r.error.clone().unwrap_or_else(|| "failed".to_owned());
            (r.slot, r.interval_s as i64, why)
        })
        .collect();
    for (slot, outcome) in failed_runs {
        let recorded = records.iter().any(|r| r.slot == slot);
        if let (false, Some(iv)) = (recorded, widest) {
            failed.push((slot, iv, outcome));
        }
    }
    failed.sort();
    // #11826 critic HIGH 2: count what cannot be read, never drop it.
    let (mut live_reads, mut dropped_phases) = (Vec::new(), 0);
    for path in phases {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => {
                dropped_phases += 1;
                continue;
            }
        };
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            match live_read(line) {
                Some(r) => live_reads.push(r),
                None => dropped_phases += 1,
            }
        }
    }
    Timeline {
        cycles,
        failed,
        live_reads,
        overruns,
        live_idle: Vec::new(),
        dropped_phases,
        dropped_starts,
        ..Timeline::default()
    }
}

/// The scheduler-only `owner_answer` rows of one section the live owner
/// read proves raced (#11826, 2026-11-28 `owner_answer` ruling), and the
/// rows whose proof is missing or stale, as [`POSSIBLE`] listed rows.
///
/// Why: the shadow can read an answer the live poll read just before; the
/// row leaves the comparison only when the times prove it. Missing or stale
/// proof keeps it counted (#11826 critic round).
/// What: the row's fingerprint is `<id>@<answered_at>`; its shadow cycle is
/// the ok cycle with its slot; the live cycle is the one with the latest
/// `start_lo_ms` at or before that cycle's start. The row is raced when
/// `answered_at` is later than that cycle's `read_hi_ms` and no later than
/// the shadow cycle's logged end. It is listed instead when [`Timeline`]
/// dropped any unreadable input, when there is no phases record, when the
/// picked live cycle ended more than one poll interval (the shadow cycle's)
/// before the shadow start (a gap), when `answered_at` is after the logged
/// end, or when `answered_at` or the shadow cycle is missing. An answer
/// before the read bound is neither.
/// Test: `race_rules_exclude_an_owner_answer_answered_after_the_live_read`,
/// `race_rules_keep_an_owner_answer_when_the_live_read_is_unbounded`,
/// `race_rules_keep_an_owner_answer_across_a_phases_gap`,
/// `race_rules_keep_an_owner_answer_answered_after_the_shadow_end`.
pub fn owner_races(
    section: &'static str,
    unmatched: &[Unmatched],
    t: &Timeline,
) -> (Vec<AckRace>, Vec<Listed>) {
    let (mut out, mut listed) = (Vec::new(), Vec::new());
    for u in unmatched
        .iter()
        .filter(|u| !u.poller && u.kind == OWNER_ANSWER)
    {
        match owner_proof(u, t) {
            Ok(Some(evidence)) => out.push(AckRace {
                section,
                row: u.clone(),
                evidence,
            }),
            Ok(None) => {}
            Err(why) => listed.push(Listed {
                class: POSSIBLE,
                section,
                row: u.clone(),
                why: format!("owner answer not proven: {why}"),
            }),
        }
    }
    (out, listed)
}

/// `Ok(Some)` proven, `Ok(None)` answered before the read bound, `Err` the
/// missing or stale proof; see [`owner_races`].
fn owner_proof(u: &Unmatched, t: &Timeline) -> Result<Option<Evidence>, String> {
    let at = u.fingerprint.as_deref().and_then(|f| f.split_once('@'));
    let answered_ms = at
        .and_then(|(_, a)| parse_ms(a))
        .ok_or("unreadable answered_at")?;
    let c = t
        .cycles
        .iter()
        .find(|c| c.slot == u.ts)
        .ok_or("no ok shadow cycle at the row's slot")?;
    // #11826 critic HIGH 2: a dropped line can hide the right live cycle.
    if t.dropped() > 0 {
        return Err(t.dropped_why());
    }
    // #11826: the latest live cycle that may have started by the shadow
    // start has the latest read bound, so the proof is the strictest.
    let live = t
        .live_reads
        .iter()
        .filter(|r| r.start_lo_ms <= c.start * 1000)
        .max_by_key(|r| r.start_lo_ms)
        .ok_or(NO_LIVE_READ)?;
    // #11826 critic HIGH 1: an older record across a gap is stale proof.
    if c.start - live.end > c.interval {
        let (end, start) = (iso(live.end as f64), iso(c.start as f64));
        return Err(format!(
            "the last live cycle on record ended {end}, more than one poll interval ({} s) before the shadow start {start}",
            c.interval
        ));
    }
    // #11826 critic MEDIUM 3: the shadow read no later than its logged end.
    if let Some(end) = c.end.filter(|e| answered_ms > e * 1000 + 999) {
        let (a, e) = (iso_ms(answered_ms), iso(end as f64));
        return Err(format!(
            "answered {a}, after the shadow cycle's logged end {e}"
        ));
    }
    Ok(
        (answered_ms > live.read_hi_ms).then(|| Evidence::OwnerRead {
            answered_ms,
            live: live.clone(),
            shadow_start: c.start,
        }),
    )
}

/// The counted unmatched rows within one poll interval of the window's end
/// (the last ok cycle's slot plus its interval).
/// Test: `race_rules_list_edge_and_failed_run_rows_without_excluding_them`.
pub fn edges(alerts: &ByKind, wakes: &ByKind, t: &Timeline) -> Vec<Listed> {
    let Some(last) = t.cycles.iter().max_by_key(|c| c.slot + c.interval) else {
        return Vec::new();
    };
    let end = last.slot + last.interval;
    let why = format!(
        "within one poll interval ({} s) of the window end {}",
        last.interval,
        iso(end as f64)
    );
    let mut out = Vec::new();
    for (section, b) in [("alerts", alerts), ("wakes", wakes)] {
        for u in b.unmatched.iter().filter(|u| u.ts >= end - last.interval) {
            out.push(Listed {
                class: EDGE,
                section,
                row: u.clone(),
                why: why.clone(),
            });
        }
    }
    out
}

/// The live alerts and wakes in a failed shadow slot that no ok cycle's
/// window covers: never compared and never counted (the join's `in_scope`),
/// listed so none drops silently.
/// Test: `race_rules_list_edge_and_failed_run_rows_without_excluding_them`.
pub fn uncompared(live: &[LiveAlert], wakes: &[LiveWake], t: &Timeline) -> Vec<Listed> {
    let covered = |ts: i64| {
        t.cycles
            .iter()
            .any(|c| (c.slot..c.slot + c.interval).contains(&ts))
    };
    let rows = live
        .iter()
        .map(|a| {
            let (s, k) = (a.key.session.clone(), a.key.kind.clone());
            ("alerts", a.ts, s, k, a.fingerprint.clone())
        })
        .chain(wakes.iter().map(|w| {
            let (s, k) = match (&w.key, &w.sk) {
                (Some(k), _) => (k.session.clone(), k.kind.clone()),
                (None, Some((s, k))) => (s.clone(), k.clone()),
                (None, None) => (String::new(), "?".to_owned()),
            };
            let fp = w.key.as_ref().map(|k| k.fingerprint.clone());
            ("wakes", w.ts, s, k, fp)
        }));
    let mut out = Vec::new();
    for (section, ts, session, kind, fingerprint) in rows {
        let slot = t
            .failed
            .iter()
            .find(|(s, iv, _)| (*s..*s + *iv).contains(&ts));
        if let (Some((slot, _, why)), false) = (slot, covered(ts)) {
            out.push(Listed {
                class: FAILED_RUN,
                section,
                row: Unmatched {
                    poller: true,
                    ts,
                    session,
                    kind,
                    fingerprint,
                },
                why: format!(
                    "in the failed shadow slot {} ({why}); no ok shadow cycle covers it",
                    iso(*slot as f64)
                ),
            });
        }
    }
    out
}

/// The always-printed lines: the `owner_answer` exclusions, their rule, and
/// the listed counts; [`FAILED_RUN`] rows are `not counted` (#13397).
/// Test: `race_rules_list_edge_and_failed_run_rows_without_excluding_them`.
pub fn summary(owner: &[AckRace], listed: &[Listed], unreadable: (u64, u64)) -> String {
    let n = |section: &str| owner.iter().filter(|r| r.section == section).count();
    let c = |class: &str| listed.iter().filter(|l| l.class == class).count();
    format!(
        "proof inputs unreadable (#11826): poll-phases.jsonl {}, shadow start times {}\nowner_answer raced rows excluded (#11826): alerts {}, wakes {}\nowner_answer race rule: scheduler-only, `answered_at` later than the latest owner read of the last live cycle that may have started by the shadow cycle start (`poll-phases.jsonl` end + 1 s - the laps after `owner_alerts`) and no later than the shadow cycle's logged end; that live cycle must have ended within one poll interval of the shadow start; no phases record, a gap, or any unreadable proof input lists the row and keeps it counted; poller-only (#11826), when the shadow's last owner read before `answered_at` (its lap-log bound) precedes it and the next shadow owner read follows the item's `relayed_at`, both recorded to the second; anything less is listed and counted\nlisted, still counted (#11826): {POSSIBLE} {}, {NOT_A_RACE} {}, {EDGE} {}\nlisted, not counted (#13397): {FAILED_RUN} {}\n",
        unreadable.0,
        unreadable.1,
        n("alerts"),
        n("wakes"),
        c(POSSIBLE),
        c(NOT_A_RACE),
        c(EDGE),
        c(FAILED_RUN),
    )
}

/// The `owner_answer` proof record, then every listed row: the counted
/// ones, then the [`FAILED_RUN`] ones, which are not counted (#13397).
pub fn render(owner: &[AckRace], listed: &[Listed]) -> String {
    let mut s = format!(
        "owner_answer raced proof record (#11826): {} rows excluded\n",
        owner.len()
    );
    for r in owner {
        s += &format!("  {}\n", r.line());
    }
    let (out, counted): (Vec<&Listed>, Vec<&Listed>) =
        listed.iter().partition(|l| l.class == FAILED_RUN);
    s += &format!("listed rows, still counted (#11826): {}\n", counted.len());
    for l in counted {
        s += &format!("  {}\n", l.line());
    }
    s += &format!("listed rows, not counted (#13397): {}\n", out.len());
    for l in out {
        s += &format!("  {}\n", l.line());
    }
    s
}
