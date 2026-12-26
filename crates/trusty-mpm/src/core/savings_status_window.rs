//! Window totals and the Bash-rewrite state behind the doctor savings rows (#10973).
//!
//! Why: `tm savings status` reports per day; a doctor row needs one figure per
//! tool and per subagent over the window, and it must not send anyone to the
//! compress hook when the rewrite is simply off.
//! What: [`window_totals`] sums a [`StatusReport`]'s days; [`rewrite_state`]
//! reads what the hook itself decided from the opportunity rows. No figure is a
//! price: these are tokens and rows only.
//! Test: the `tests` module below.

use std::collections::BTreeMap;
use std::path::Path;

use chrono::NaiveDate;
use serde::{Deserialize, Serialize};

use crate::core::folded_file::LineFold;
use crate::core::savings_opportunity::{
    OpportunityRow, SkipReason, TOOL_TYPE_BASH, opportunity_dir_in,
};
use crate::core::savings_status::{GroupStats, StatusReport, dropped_share_pct};

/// A [`StatusReport`]'s days summed per group.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct WindowTotals {
    /// Opportunity rows on disk.
    pub stored_rows: u64,
    /// Opportunity rows the day cap dropped.
    pub dropped_rows: u64,
    /// A day's drop counter was full, so `dropped_rows` is a minimum.
    pub dropped_rows_is_minimum: bool,
    /// `dropped_rows` as a percent of all rows; `None` when no day was cut.
    pub dropped_share_pct: Option<f64>,
    /// Days the cap cut, newest first.
    pub partial_days: Vec<String>,
    /// Figures per group label.
    pub groups: BTreeMap<String, GroupStats>,
}

/// Sum `report`'s days.
///
/// Test: `totals_add_days_and_count_a_session_once`.
pub fn window_totals(report: &StatusReport) -> WindowTotals {
    let mut totals = WindowTotals::default();
    for day in &report.days {
        totals.stored_rows += day.stored_rows;
        totals.dropped_rows += day.dropped_rows;
        totals.dropped_rows_is_minimum |= day.dropped_rows_is_minimum;
        if day.undercounted {
            totals.partial_days.push(day.day.clone());
        }
        for (name, group) in &day.groups {
            totals.groups.entry(name.clone()).or_default().absorb(group);
        }
    }
    totals.dropped_share_pct = dropped_share_pct(totals.stored_rows, totals.dropped_rows);
    for group in totals.groups.values_mut() {
        group.settle(report.by);
    }
    totals
}

/// Whether the hook's automatic Bash rewrite was on, and the day that shows it.
///
/// Why: the switch is an environment variable of the hook process, which the
/// doctor's own environment does not show; the hook's rows do.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", content = "as_of", rename_all = "snake_case")]
pub enum RewriteState {
    /// The hook considered Bash calls for the rewrite on this day.
    On(String),
    /// The hook left Bash calls alone because the rewrite is off.
    Off(String),
    /// No row in the window says.
    Unknown,
}

/// What one day's Bash rows say about the rewrite (#11038).
///
/// Why: `tm doctor` reads a day file whole and the savings trend reads only
/// its new rows; both must judge a row the same way.
/// What: a Bash row marked `rewrite_off` counts as off; `heavy_build` and
/// `unknown` occur either way and count for neither; any other reason is a
/// decision only an enabled rewrite makes.
/// Test: `the_newest_day_with_evidence_decides_the_rewrite_state`,
/// `the_rewrite_state_and_the_partial_day_come_from_the_hook_rows`.
#[derive(Debug, Default, Clone)]
pub(crate) struct RewriteEvidence {
    on: u64,
    off: u64,
}

impl LineFold for RewriteEvidence {
    fn line(&mut self, line: &str) {
        let Ok(row) = serde_json::from_str::<OpportunityRow>(line) else {
            return;
        };
        if row.tool_type != TOOL_TYPE_BASH {
            return;
        }
        match row.skip_reason {
            SkipReason::RewriteOff => self.off += 1,
            SkipReason::HeavyBuild | SkipReason::Unknown => {}
            _ => self.on += 1,
        }
    }
}

impl RewriteEvidence {
    /// The state `day` shows, `None` without evidence. The larger count wins
    /// and a tie is on, so doubt keeps the doctor's warning.
    pub(crate) fn state(&self, day: &str) -> Option<RewriteState> {
        match (self.on, self.off) {
            (0, 0) => None,
            (on, off) if off > on => Some(RewriteState::Off(day.to_string())),
            _ => Some(RewriteState::On(day.to_string())),
        }
    }
}

/// The rewrite state on the newest day, up to `end`, whose rows show it.
///
/// What: reads day files backwards for at most `days` days and judges each by
/// its `RewriteEvidence`. A day with no such row, or no readable file, is
/// passed over. Keep `days` to the days the caller judges: older evidence would
/// hide a hook that has stopped firing.
/// Test: `the_newest_day_with_evidence_decides_the_rewrite_state`.
pub fn rewrite_state(root: &Path, end: NaiveDate, days: u32) -> RewriteState {
    let dir = opportunity_dir_in(root);
    for back in 0..u64::from(days) {
        let Some(day) = end.checked_sub_days(chrono::Days::new(back)) else {
            break;
        };
        let day = day.format("%Y-%m-%d").to_string();
        let Ok(bytes) = std::fs::read(dir.join(format!("{day}.jsonl"))) else {
            continue;
        };
        let mut evidence = RewriteEvidence::default();
        for line in String::from_utf8_lossy(&bytes).lines() {
            evidence.line(line);
        }
        if let Some(state) = evidence.state(&day) {
            return state;
        }
    }
    RewriteState::Unknown
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::savings_status::{GroupBy, fold_status};

    /// Write `reasons` as Bash rows of 400 bytes, 100 after a dry run.
    fn day_rows(root: &Path, day: &str, reasons: &[&str]) {
        let dir = opportunity_dir_in(root);
        std::fs::create_dir_all(&dir).expect("mkdir");
        let rows: Vec<String> = reasons
            .iter()
            .map(|reason| {
                format!(
                    r#"{{"ts":"{day}T01:00:00Z","session_id":"s1","event":"PostToolUse","tool_type":"bash","tool_name":"ls","bytes_returned":400,"bytes_scanned":400,"would_compress_bytes":100,"skip_reason":"{reason}"}}"#
                )
            })
            .collect();
        std::fs::write(dir.join(format!("{day}.jsonl")), rows.join("\n")).expect("write");
    }

    fn date(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").expect("date")
    }

    #[test]
    fn totals_add_days_and_count_a_session_once() {
        let dir = tempfile::tempdir().expect("tmp");
        day_rows(dir.path(), "2026-11-18", &["no_filter"]);
        day_rows(dir.path(), "2026-11-19", &["no_filter", "chained"]);
        std::fs::write(
            opportunity_dir_in(dir.path()).join("2026-11-19.dropped"),
            ".",
        )
        .expect("write");
        let report = fold_status(dir.path(), GroupBy::Tool, 7, date("2026-11-19"));
        let totals = window_totals(&report);
        let bash = &totals.groups["bash"];
        assert_eq!((bash.opportunity_rows, bash.tokens_seen), (3, 300));
        assert_eq!(bash.would_save_tokens_upper_bound, 225);
        assert_eq!(bash.sessions, 1, "one session over two days");
        assert_eq!(bash.skip_reasons["no_filter"], 2);
        assert_eq!(totals.partial_days, ["2026-11-19"]);
        assert_eq!(totals.dropped_share_pct, Some(25.0));
    }

    #[test]
    fn the_newest_day_with_evidence_decides_the_rewrite_state() {
        let dir = tempfile::tempdir().expect("tmp");
        let state = |end: &str| rewrite_state(dir.path(), date(end), 14);
        assert_eq!(state("2026-11-19"), RewriteState::Unknown);
        day_rows(dir.path(), "2026-11-17", &["no_filter"]);
        day_rows(
            dir.path(),
            "2026-11-18",
            &["rewrite_off", "compressed", "rewrite_off"],
        );
        day_rows(dir.path(), "2026-11-19", &["heavy_build", "unknown"]);
        assert_eq!(
            state("2026-11-19"),
            RewriteState::Off("2026-11-18".into()),
            "a day of heavy builds decides nothing"
        );
        assert_eq!(state("2026-11-17"), RewriteState::On("2026-11-17".into()));
    }
}
