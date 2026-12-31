//! `tm doctor` savings per tool and per subagent (#10973).
//!
//! Why: the issue asks for the figures `tm savings status` prints in the
//! doctor report and in `tm doctor --json` too.
//! What: [`check_savings_by`] folds the last [`WINDOW_DAYS`] days, today
//! included, into one row: the message names the largest groups and the row's
//! `data` carries every group and every day. A window the day cap cut says
//! `PARTIAL` with the dropped share. `Ok`, or `Warn` when a ledger cannot be
//! read; the cap is by design, so a cut day is stated, not warned about. Tokens
//! only, never a price. By subagent, savings no ledger row assigns print as
//! `saved unknown`, never 0; `unknown` carries them.
//! Test: the `tests` module below;
//! `tm_doctor_shows_savings_per_tool_and_per_subagent_in_both_forms`.

use std::path::Path;

use chrono::NaiveDate;

use crate::core::doctor::{CheckStatus, DoctorCheck};
use crate::core::savings_status::{GroupBy, GroupStats, StatusReport, UNKNOWN_AGENT, fold_status};
use crate::core::savings_status_window::{WindowTotals, window_totals};

/// The per-tool row's name.
pub(super) const BY_TOOL: &str = "savings_by_tool";
/// The per-subagent row's name.
pub(super) const BY_SUBAGENT: &str = "savings_by_subagent";
/// Days in the window, the default of `tm savings status`.
const WINDOW_DAYS: u32 = 7;
/// Groups the message names; `data` carries all of them.
const NAMED_GROUPS: usize = 5;

/// The savings row grouped `by`, over the window ending today (UTC).
///
/// Test: `tm_doctor_shows_savings_per_tool_and_per_subagent_in_both_forms`.
pub(super) fn check_savings_by(framework_root: &Path, by: GroupBy) -> DoctorCheck {
    check_at(framework_root, by, chrono::Utc::now().date_naive())
}

/// [`check_savings_by`] with the last day supplied.
fn check_at(framework_root: &Path, by: GroupBy, today: NaiveDate) -> DoctorCheck {
    let name = match by {
        GroupBy::Tool => BY_TOOL,
        GroupBy::Subagent => BY_SUBAGENT,
    };
    let report = fold_status(framework_root, by, WINDOW_DAYS, today);
    let totals = window_totals(&report);
    let status = match report.read_errors.is_empty() {
        true => CheckStatus::Ok,
        false => CheckStatus::Warn,
    };
    DoctorCheck::new(name, status, message(&report, &totals))
        .with_data(serde_json::json!({ "totals": totals, "report": report }))
}

/// The one-line message.
///
/// Test: `a_cut_window_is_partial_with_its_share_per_day`,
/// `the_largest_groups_are_named_and_the_rest_counted`,
/// `unassignable_savings_read_as_unknown_in_the_message_and_data`,
/// `an_unreadable_day_warns_and_an_empty_window_does_not`.
fn message(report: &StatusReport, totals: &WindowTotals) -> String {
    let mut parts = Vec::new();
    if !report.read_errors.is_empty() {
        parts.push(format!(
            "INCOMPLETE, a ledger could not be read: {}",
            report.read_errors.join(", ")
        ));
    }
    let cut: Vec<String> = report
        .days
        .iter()
        .filter_map(|d| Some(format!("{} {}", d.day, d.partial_label()?)))
        .collect();
    if let Some(share) = totals.dropped_share_pct {
        let least = if totals.dropped_rows_is_minimum {
            "at least "
        } else {
            ""
        };
        parts.push(format!(
            "PARTIAL: {least}{share:.1}% of opportunity rows dropped at the day cap ({}); \
             rows, seen and could-save count stored rows only",
            cut.join(", ")
        ));
    }
    if totals.groups.is_empty() {
        parts.push("no opportunity or compress rows".to_string());
    }
    // #10973: `unknown` holds the savings no subagent can be given, so by
    // subagent it is always printed, last.
    let (unassigned, mut groups): (Vec<_>, Vec<_>) = totals
        .groups
        .iter()
        .partition(|(name, _)| report.by == GroupBy::Subagent && *name == UNKNOWN_AGENT);
    groups.sort_by_key(|(_, g)| {
        std::cmp::Reverse(g.tokens_seen.max(g.tokens_compressed.unwrap_or(0)))
    });
    let least = if cut.is_empty() { "" } else { ">=" };
    let line = |name: &str, g: &GroupStats, note: &str| {
        let saved = match (g.tokens_compressed, g.tokens_saved) {
            (Some(before), Some(saved)) => format!(
                "{before} compressed to {}, {saved} saved{note}",
                before.saturating_sub(saved)
            ),
            _ => "saved unknown".to_string(),
        };
        format!(
            "{name}: {least}{} rows, {least}{} seen, {saved}, {least}{} could save",
            g.opportunity_rows, g.tokens_seen, g.would_save_tokens_upper_bound,
        )
    };
    parts.extend(
        groups
            .iter()
            .take(NAMED_GROUPS)
            .map(|(name, g)| line(name, g, "")),
    );
    parts.extend(
        unassigned
            .iter()
            .map(|(name, g)| line(name, g, " (cannot be assigned to a subagent)")),
    );
    if groups.len() > NAMED_GROUPS {
        parts.push(format!(
            "{} smaller group(s) in `tm doctor --json`",
            groups.len() - NAMED_GROUPS
        ));
    }
    format!(
        "last {WINDOW_DAYS} days, tokens (bytes/4), could-save is a dry run: {}",
        parts.join("; ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::savings_opportunity::opportunity_dir_in;

    const DAY: &str = "2026-11-19";

    /// Write one row per `(agent, bytes)`; an empty agent writes an old row.
    fn seed(root: &Path, rows: &[(&str, u64)]) {
        let dir = opportunity_dir_in(root);
        std::fs::create_dir_all(&dir).expect("mkdir");
        let lines: Vec<String> = rows
            .iter()
            .map(|(agent, bytes)| {
                let agent = match agent.is_empty() {
                    true => String::new(),
                    false => format!(r#","agent":"{agent}""#),
                };
                format!(
                    r#"{{"ts":"{DAY}T01:00:00Z","session_id":"s","event":"PostToolUse","tool_type":"mcp","tool_name":"mcp__a__b","bytes_returned":{bytes},"bytes_scanned":{bytes},"would_compress_bytes":0{agent}}}"#
                )
            })
            .collect();
        std::fs::write(dir.join(format!("{DAY}.jsonl")), lines.join("\n")).expect("write");
    }

    fn check(root: &Path, by: GroupBy) -> DoctorCheck {
        check_at(
            root,
            by,
            NaiveDate::parse_from_str(DAY, "%Y-%m-%d").expect("date"),
        )
    }

    #[test]
    fn a_cut_window_is_partial_with_its_share_per_day() {
        let dir = tempfile::tempdir().expect("tmp");
        seed(dir.path(), &[("qa", 4_000), ("", 400)]);
        let whole = check(dir.path(), GroupBy::Subagent);
        assert!(!whole.message.contains("PARTIAL"), "{}", whole.message);
        assert!(
            whole.message.contains("qa: 1 rows, 1000 seen"),
            "{}",
            whole.message
        );
        assert!(
            whole.message.contains("unknown: 1 rows, 100 seen"),
            "{}",
            whole.message
        );
        std::fs::write(
            opportunity_dir_in(dir.path()).join(format!("{DAY}.dropped")),
            "..",
        )
        .expect("write");
        let cut = check(dir.path(), GroupBy::Subagent);
        assert_eq!(cut.status, CheckStatus::Ok);
        assert!(
            cut.message.contains(
                "PARTIAL: 50.0% of opportunity rows dropped at the day cap (2026-11-19 50.0%)"
            ),
            "{}",
            cut.message
        );
        assert!(
            cut.message.contains("qa: >=1 rows, >=1000 seen"),
            "{}",
            cut.message
        );
    }

    #[test]
    fn the_largest_groups_are_named_and_the_rest_counted() {
        let dir = tempfile::tempdir().expect("tmp");
        let agents = ["a", "b", "c", "d", "e", "f", "g"];
        let rows: Vec<(&str, u64)> = agents.iter().copied().zip((1..).map(|n| n * 400)).collect();
        seed(dir.path(), &rows);
        let check = check(dir.path(), GroupBy::Subagent);
        assert!(check.message.contains("g: 1 rows"), "{}", check.message);
        assert!(!check.message.contains("a: 1 rows"), "{}", check.message);
        assert!(
            check.message.contains("2 smaller group(s)"),
            "{}",
            check.message
        );
        let data = check.data.expect("data");
        assert_eq!(data["totals"]["groups"]["a"]["opportunity_rows"], 1);
    }

    /// #10973: the one `compress` row here has no name. Named groups say so, and
    /// `unknown` is printed even when it is not among the largest groups.
    #[test]
    fn unassignable_savings_read_as_unknown_in_the_message_and_data() {
        let dir = tempfile::tempdir().expect("tmp");
        let mut rows: Vec<(&str, u64)> = vec![("main", 40_000)];
        rows.extend(["b", "c", "d", "e", "f"].map(|a| (a, 8_000)));
        seed(dir.path(), &rows);
        std::fs::write(
            dir.path().join("usage").join("savings.jsonl"),
            format!(
                r#"{{"ts":"{DAY}T01:00:00Z","session_id":"s","technique":"compress","tokens_saved":750,"tokens_before":1000,"tool_type":"bash"}}"#
            ),
        )
        .expect("ledger");
        let check = check(dir.path(), GroupBy::Subagent);
        let message = &check.message;
        assert!(
            message.contains("main: 1 rows, 10000 seen, saved unknown,"),
            "{message}"
        );
        assert!(
            message.contains("750 saved (cannot be assigned to a subagent)"),
            "{message}"
        );
        assert!(!message.contains(" 0 saved"), "{message}");
        let groups = &check.data.as_ref().expect("data")["totals"]["groups"];
        assert!(groups["main"]["tokens_saved"].is_null(), "{groups}");
        assert_eq!(groups["unknown"]["tokens_saved"], 750, "{groups}");
        assert!(groups["unknown"]["share_compressed_pct"].is_null());
    }

    #[test]
    fn an_unreadable_day_warns_and_an_empty_window_does_not() {
        let dir = tempfile::tempdir().expect("tmp");
        let empty = check(dir.path(), GroupBy::Tool);
        assert_eq!(empty.status, CheckStatus::Ok, "{}", empty.message);
        // A directory in the day file's place: it exists and cannot be read.
        std::fs::create_dir_all(opportunity_dir_in(dir.path()).join(format!("{DAY}.jsonl")))
            .expect("mkdir");
        let check = check(dir.path(), GroupBy::Tool);
        assert_eq!(check.status, CheckStatus::Warn, "{}", check.message);
        assert!(check.message.contains("INCOMPLETE"), "{}", check.message);
    }
}
