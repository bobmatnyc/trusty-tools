//! The live-state races: a shadow `idle` row that adopted a stale
//! `idle_since`, and a live `dialog` the shadow missed across an overrun
//! (#11826 Architect ruling, 2026-12-12 03:38Z).
//!
//! Why: the shadow adopts the live `idle_since` from the live
//! `poll-state.json`, which `fleet-poll.py` writes only at cycle end
//! (:3043-3070). A shadow cycle that starts inside a live cycle, after that
//! cycle saw the pane busy but before it saved the reset, keeps the stale
//! epoch and fires. A dialog shown only while the shadow skipped a slot as
//! an overrun is never captured. Each leaves the comparison only when
//! logged times prove it; anything less is listed, still counted.
//! What: [`live_races`] checks each scheduler-only `idle` row and each
//! poller-only `dialog` row of one section against the [`Timeline`];
//! [`idle_epochs`] reads the live idle rows' `idle_since`; [`summary`] and
//! [`render`] print the count and the proof record.
//! Test: `live_races_exclude_a_proven_idle_adopt`,
//! `live_races_keep_and_list_an_unproven_idle_adopt`,
//! `live_races_exclude_a_dialog_in_an_overrun_gap`,
//! `live_races_keep_and_list_a_dialog_without_an_overrun`.

use super::parity::LiveAlert;
use super::parity_ack::{AckRace, Evidence};
use super::parity_kind::Unmatched;
use super::parity_race::{Listed, POSSIBLE, ShadowCycle, Timeline};
use crate::classify::alerts::iso;

/// The kind the idle-adopt rule applies to (scheduler-only rows).
pub const IDLE: &str = "idle";
/// The kind the dialog-overrun rule applies to (poller-only rows).
pub const DIALOG: &str = "dialog";

/// `(session, row time, idle_since)` of each live `idle` row whose
/// fingerprint is `since-<epoch>-<screen hash>` (`classify/alerts.rs`).
pub fn idle_epochs(live: &[LiveAlert]) -> Vec<(String, i64, i64)> {
    live.iter()
        .filter(|a| a.key.kind == IDLE)
        .filter_map(|a| {
            let epoch = since_epoch(a.fingerprint.as_deref()?)?;
            Some((a.key.session.clone(), a.ts, epoch))
        })
        .collect()
}

/// The `<epoch>` of an idle fingerprint `since-<epoch>-<screen hash>`.
fn since_epoch(fp: &str) -> Option<i64> {
    fp.strip_prefix("since-")?.split('-').next()?.parse().ok()
}

/// Proven: the shadow cycle start lies inside a live cycle (after its
/// latest possible start, at or before its logged end), and the pane's next
/// live `idle_since` is the start, to the second, of a later live cycle.
/// Any unreadable proof input ([`Timeline::dropped`]) leaves it unproven.
fn idle(u: &Unmatched, t: &Timeline) -> Result<Evidence, String> {
    let c = t
        .cycles
        .iter()
        .find(|c| c.slot == u.ts)
        .ok_or("no ok shadow cycle at the row's slot")?;
    // #11826 critic HIGH 2: a dropped line can hide the holding cycle.
    if t.dropped() > 0 {
        return Err(t.dropped_why());
    }
    let s = c.start * 1000;
    let holder = t
        .live_reads
        .iter()
        .find(|r| r.start_hi_ms <= s && s <= r.end * 1000)
        .ok_or_else(|| {
            let at = iso(c.start as f64);
            format!("no live cycle in poll-phases.jsonl provably holds the shadow start {at}")
        })?;
    let next = t
        .live_idle
        .iter()
        .filter(|(session, ts, _)| *session == u.session && *ts >= c.start)
        .min_by_key(|(_, ts, _)| *ts)
        .ok_or_else(|| format!("no later live idle row for {}", u.session))?;
    let e = next.2 * 1000;
    let later = t
        .live_reads
        .iter()
        .filter(|r| r.start_lo_ms > holder.start_hi_ms)
        .find(|r| e <= r.start_hi_ms && e + 1000 > r.start_lo_ms)
        .ok_or_else(|| {
            let at = iso(next.2 as f64);
            format!(
                "the next live idle_since for {}, {at}, is no later live cycle start",
                u.session
            )
        })?;
    Ok(Evidence::IdleAdopt {
        shadow_start: c.start,
        live: holder.clone(),
        since: next.2,
        next: later.clone(),
    })
}

/// Proven: the live capture lies strictly between two consecutive ok shadow
/// captures, a slot between them was logged as an overrun, and neither
/// capture holds a dialog for the session. #11826 critic round: the bounds
/// are the two shadow cycle starts, not their capture times, which are not
/// logged.
fn dialog(u: &Unmatched, t: &Timeline) -> Result<Evidence, String> {
    let before = t
        .cycles
        .iter()
        .filter(|c| c.start < u.ts)
        .max_by_key(|c| c.start);
    let after = t
        .cycles
        .iter()
        .filter(|c| c.start > u.ts)
        .min_by_key(|c| c.start);
    let (Some(a), Some(b)) = (before, after) else {
        let at = iso(u.ts as f64);
        return Err(format!("no ok shadow capture on both sides of {at}"));
    };
    let (sa, sb) = (iso(a.start as f64), iso(b.start as f64));
    let between = format!("the ok shadow cycles that started {sa} and {sb}");
    let overrun = t
        .overruns
        .iter()
        .find(|o| a.slot < **o && **o < b.slot)
        .ok_or_else(|| format!("no overrun slot logged between {between}"))?;
    let held = |c: &ShadowCycle| c.alerts.contains(&(u.session.clone(), DIALOG.to_owned()));
    if held(a) || held(b) {
        return Err(format!("{between} hold a {} dialog", u.session));
    }
    Ok(Evidence::DialogOverrun {
        before: a.start,
        overrun: *overrun,
        after: b.start,
    })
}

/// The proven races of one section, and its unproven idle and dialog rows as
/// [`POSSIBLE`] listed rows.
/// Test: `live_races_exclude_a_proven_idle_adopt`,
/// `live_races_keep_and_list_a_dialog_without_an_overrun`.
pub fn live_races(
    section: &'static str,
    unmatched: &[Unmatched],
    t: &Timeline,
) -> (Vec<AckRace>, Vec<Listed>) {
    let (mut out, mut listed) = (Vec::new(), Vec::new());
    for u in unmatched {
        let (rule, verdict) = match (u.poller, u.kind.as_str()) {
            (false, IDLE) => ("idle adopt", idle(u, t)),
            (true, DIALOG) => ("dialog overrun", dialog(u, t)),
            _ => continue,
        };
        let row = u.clone();
        match verdict {
            Ok(evidence) => out.push(AckRace {
                section,
                row,
                evidence,
            }),
            Err(why) => listed.push(Listed {
                class: POSSIBLE,
                section,
                row,
                why: format!("{rule} not proven: {why}"),
            }),
        }
    }
    (out, listed)
}

/// The always-printed count line, then the rule line.
pub fn summary(races: &[AckRace]) -> String {
    let n = |section: &str, idle: bool| {
        let adopt = |r: &&AckRace| matches!(r.evidence, Evidence::IdleAdopt { .. }) == idle;
        races
            .iter()
            .filter(|r| r.section == section)
            .filter(adopt)
            .count()
    };
    let (ai, ad) = (n("alerts", true), n("alerts", false));
    let (wi, wd) = (n("wakes", true), n("wakes", false));
    format!(
        "live-state raced rows excluded (#11826): alerts {} (idle adopt {ai}, dialog overrun {ad}), wakes {} (idle adopt {wi}, dialog overrun {wd})\nlive-state race rules: idle adopt, scheduler-only, when the shadow cycle started inside a live cycle (poll-phases.jsonl) and the pane's next live idle_since is a later live cycle start; dialog overrun, poller-only, when captured between two consecutive ok shadow captures (bounded by their cycle starts, not their capture times) with an overrun slot logged between them and no dialog for the session in either; anything less is a possible race, listed and counted\n",
        ai + ad,
        wi + wd,
    )
}

/// The proof record: a header with the count, then one line per row.
pub fn render(races: &[AckRace]) -> String {
    let mut s = format!(
        "live-state raced proof record (#11826): {} rows excluded\n",
        races.len()
    );
    for r in races {
        s += &format!("  {}\n", r.line());
    }
    s
}
