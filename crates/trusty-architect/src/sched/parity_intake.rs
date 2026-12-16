//! The shadow's own lap log as parity proof: when each ok shadow cycle read
//! the PM queue and the owner queue (#11826).
//!
//! Why: a `pm_message` or `owner_answer` row leaves the parity count only
//! when the shadow's read instant and the other side's time are both
//! recorded (Architect scope ruling, 2026-12-16 10:25Z). Shadow records
//! written before #13397 carry no `pm_intake`, but every shadow cycle logs
//! its laps to `local/meta/shadow/poll-phases.jsonl`
//! ([`crate::poller::laps`]), and the lap order bounds each read.
//! What: [`lap_bounds`] reads one lap record into [`ShadowLaps`]: the
//! `events_pm_intake` and `owner_alerts` laps as Unix ms (lo, hi) bounds.
//! The cycle started no earlier than the record's second minus `total`; a
//! lap began no earlier than that plus the laps run before it
//! ([`BEFORE_INTAKE`], [`BEFORE_OWNER`]) and ended no later than the
//! record's second + 1 s minus the laps run after it. A lap name missing
//! from a record counts 0 s, which only widens the bounds. [`fill`] keys
//! each record to the ok shadow cycle (by slot) whose run holds the
//! record's second: from its start to its `runs.jsonl` end, else to its
//! start plus its interval, exclusive. A cycle with no record, or more than
//! one, gets none. Each cycle keeps its bounds in [`Timeline::shadow_laps`];
//! a cycle whose shadow record logged no `pm_intake` takes the intake
//! bounds as its [`ShadowCycle::intake`]. Unreadable lines are counted in
//! [`Timeline::shadow_laps_unreadable`]; a cycle they would have covered
//! keeps no bounds, so its rows stay counted.
//! Test: `shadow_laps_prove_a_pm_message_the_ack_beat_to_the_intake`,
//! `shadow_laps_missing_keep_the_pm_message_counted`,
//! `shadow_laps_unreadable_line_is_counted_and_proves_nothing`,
//! `lap_bounds_bracket_the_intake_and_owner_laps`.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde_json::Value;

use super::parity_race::{AFTER_OWNER_LAPS, ShadowCycle, Timeline, parse_ms};

/// The laps the shadow cycle runs before `events_pm_intake`
/// (`poller/cycle.rs`, in lap order).
pub const BEFORE_INTAKE: [&str; 6] = [
    "panes",
    "pane_scan",
    "usage",
    "scripts",
    "ledger_shim",
    "runtime_selftest",
];

/// The PM-intake lap: the events read, then `pm_intake_step`.
pub const INTAKE_LAP: &str = "events_pm_intake";

/// The owner lap: `self_ctx`, then the owner answer and owner kinds reads.
pub const OWNER_LAP: &str = "owner_alerts";

/// The laps between `events_pm_intake` and `owner_alerts`.
pub const BEFORE_OWNER: [&str; 1] = ["host"];

/// Slack for the laps' 1 ms rounding, in ms.
const LAP_SLACK_MS: i64 = 10;

/// One shadow cycle's read bounds, Unix ms (lo, hi).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ShadowLaps {
    /// The record's `ts` second: the cycle end, truncated.
    pub end: i64,
    /// The `events_pm_intake` lap, when the record has it.
    pub intake: Option<(i64, i64)>,
    /// The `owner_alerts` lap, when the record has it.
    pub owner: Option<(i64, i64)>,
}

/// Seconds to ms, rounded.
fn ms(s: f64) -> i64 {
    (s * 1000.0).round() as i64
}

/// One lap record's bounds; `None` when `ts`, `total` or `phases` is
/// unreadable or a lap value is negative or not finite.
pub fn lap_bounds(line: &str) -> Option<ShadowLaps> {
    let v: Value = serde_json::from_str(line).ok()?;
    let end = parse_ms(v["ts"].as_str()?)?.div_euclid(1000);
    let total = v["total"].as_f64().filter(|t| t.is_finite() && *t >= 0.0)?;
    let phases = v["phases"].as_object()?;
    let mut laps: BTreeMap<&str, i64> = BTreeMap::new();
    for (k, x) in phases {
        let s = x.as_f64().filter(|s| s.is_finite() && *s >= 0.0)?;
        laps.insert(k.as_str(), ms(s));
    }
    let sum = |names: &[&str]| -> i64 { names.iter().filter_map(|n| laps.get(n)).sum() };
    let start_lo = end * 1000 - ms(total);
    let end_hi = end * 1000 + 1000;
    let after_owner = sum(&AFTER_OWNER_LAPS[..]);
    let bounds = |lap: &str, before: i64, after: i64| {
        laps.get(lap)?;
        let (lo, hi) = (
            start_lo + before - LAP_SLACK_MS,
            end_hi - after + LAP_SLACK_MS,
        );
        (lo <= hi).then_some((lo, hi))
    };
    let before_intake = sum(&BEFORE_INTAKE[..]);
    let after_intake =
        sum(&BEFORE_OWNER[..]) + laps.get(OWNER_LAP).copied().unwrap_or(0) + after_owner;
    let intake = bounds(INTAKE_LAP, before_intake, after_intake);
    let before_owner =
        before_intake + laps.get(INTAKE_LAP).copied().unwrap_or(0) + sum(&BEFORE_OWNER[..]);
    let owner = bounds(OWNER_LAP, before_owner, after_owner);
    Some(ShadowLaps { end, intake, owner })
}

/// The last second a lap record of `c` can carry.
fn last_second(c: &ShadowCycle) -> i64 {
    c.end.unwrap_or(c.start + c.interval - 1)
}

/// Reads the shadow lap logs `paths` into `t`; see the module doc.
pub fn fill(t: &mut Timeline, paths: &[PathBuf]) {
    let mut rows = Vec::new();
    for path in paths {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => {
                t.shadow_laps_unreadable += 1;
                continue;
            }
        };
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            match lap_bounds(line) {
                Some(r) => rows.push(r),
                None => t.shadow_laps_unreadable += 1,
            }
        }
    }
    for c in &mut t.cycles {
        let (span, start_ms) = (c.start..=last_second(c), c.start * 1000);
        let mut held = rows.iter().filter(|r| span.contains(&r.end));
        let (Some(r), None) = (held.next(), held.next()) else {
            continue;
        };
        // #11826: no read began before the cycle started.
        let floor = |b: Option<(i64, i64)>| {
            b.map(|(lo, hi)| (lo.max(start_ms), hi))
                .filter(|(lo, hi)| lo <= hi)
        };
        let laps = ShadowLaps {
            end: r.end,
            intake: floor(r.intake),
            owner: floor(r.owner),
        };
        if c.intake.is_none() {
            c.intake = laps.intake;
        }
        t.shadow_laps.insert(c.slot, laps);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The intake lap ran after 2 s of laps and before 5.5 s of laps
    /// (host 2, owner 1.5, deps 1, wake 1) in a 10 s cycle that ended in
    /// second 100; the owner lap after 4.5 s and before 2 s.
    #[test]
    fn lap_bounds_bracket_the_intake_and_owner_laps() {
        let line = r#"{"ts": "1970-01-01T00:01:40Z", "phases": {"panes": 1.0, "pane_scan": 1.0, "events_pm_intake": 0.5, "host": 2.0, "owner_alerts": 1.5, "deps": 1.0, "wake": 1.0}, "total": 10.0}"#;
        let r = lap_bounds(line);
        let want = ShadowLaps {
            end: 100,
            intake: Some((90_000 + 2_000 - 10, 101_000 - 5_500 + 10)),
            owner: Some((90_000 + 4_500 - 10, 101_000 - 2_000 + 10)),
        };
        assert_eq!(r, Some(want));
        // No intake lap: no intake bounds; an unreadable value: no record.
        let none = line.replace("\"events_pm_intake\": 0.5, ", "");
        assert_eq!(lap_bounds(&none).map(|r| r.intake), Some(None));
        assert_eq!(lap_bounds(&line.replace("1.5", "\"x\"")), None);
        assert_eq!(lap_bounds(&line.replace("1.5", "-1.5")), None);
    }
}
