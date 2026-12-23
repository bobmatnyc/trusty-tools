//! `tm issue injection-report` and the `tm doctor` row over the finding log.
//!
//! Why: a log nobody reads protects nothing; the owner sees positives through
//! the doctor row without asking, and the report says what the scan does not
//! cover so partial coverage is never mistaken for full coverage.
//! What: [`parse_since`] reads a `<n>d|h|m` window; [`read_rows`] loads the
//! window's rows and [`read_drops`] its day-cap drop count; [`render_report`]
//! groups the rows by issue then rule, states the drops and ends with
//! [`NOT_COVERED`]; [`doctor_row`] is WARN when the last
//! [`DOCTOR_WINDOW_DAYS`] days hold a positive or a drop, FAIL when the rule
//! file does not load, OK otherwise.
//! Test: `the_report_groups_by_issue_and_rule_and_lists_the_gaps`,
//! `the_doctor_row_warns_on_a_positive_and_is_ok_when_clean`,
//! `a_full_day_log_warns_and_is_not_counted_as_written`,
//! `since_windows_parse`.

use std::collections::BTreeMap;
use std::path::Path;

use chrono::{DateTime, Duration, Utc};

use super::ScanError;
use super::log::{LogRow, log_dir_in};
use crate::core::doctor::{CheckStatus, DoctorCheck};

/// The doctor row's name.
pub const DOCTOR_CHECK: &str = "issue_injection_scan";

/// The doctor row's window.
pub const DOCTOR_WINDOW_DAYS: i64 = 7;

/// Read paths v1 does not scan; printed at the end of every report.
pub const NOT_COVERED: &[&str] = &[
    "free-form or obfuscated `gh` calls in agent Bash (`gh ... | jq`, `sh -c`, variable-built arguments)",
    "Read/Grep of saved issue text (the issue-next cache file, saved `gh` dumps)",
    "the ta and tcode ticketing harnesses",
    "issue text pasted into a dispatch brief by the PM",
    "raw `gh issue view|list|api` output in agent Bash, until the PostToolUse hook ships (PR 2)",
];

/// Parse `7d`, `24h` or `30m`.
///
/// What: a count too large for a [`Duration`] is [`ScanError::Since`], never
/// a panic.
/// Test: `since_windows_parse`, `a_huge_since_window_is_an_error_not_a_panic`.
pub fn parse_since(text: &str) -> Result<Duration, ScanError> {
    let t = text.trim();
    let bad = || ScanError::Since(text.to_string());
    let unit = t.chars().last().ok_or_else(bad)?;
    let n: i64 = t[..t.len() - unit.len_utf8()].parse().map_err(|_| bad())?;
    if n <= 0 {
        return Err(bad());
    }
    let window = match unit {
        'd' => Duration::try_days(n),
        'h' => Duration::try_hours(n),
        'm' => Duration::try_minutes(n),
        _ => None,
    };
    window.ok_or_else(bad)
}

/// The start of the `--since` window ending at `now`.
///
/// What: [`parse_since`], then `now - window`; a start before the earliest
/// representable time is [`ScanError::Since`].
/// Test: `a_huge_since_window_is_an_error_not_a_panic`.
pub fn since_cutoff(text: &str, now: DateTime<Utc>) -> Result<DateTime<Utc>, ScanError> {
    now.checked_sub_signed(parse_since(text)?)
        .ok_or_else(|| ScanError::Since(text.to_string()))
}

/// Every row under `root` with `ts` at or after `cutoff`.
///
/// What: reads day files named on or after the cutoff's day; lines that are
/// not rows (the `day_full` sentinel) are skipped. A missing directory is an
/// empty window.
/// Test: `the_report_groups_by_issue_and_rule_and_lists_the_gaps`.
pub fn read_rows(root: &Path, cutoff: DateTime<Utc>) -> Result<Vec<LogRow>, ScanError> {
    let dir = log_dir_in(root);
    let io = |source| ScanError::Log {
        path: dir.display().to_string(),
        source,
    };
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(io(e)),
    };
    let first_day = cutoff.format("%Y-%m-%d").to_string();
    let mut rows = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(day) = name.strip_suffix(".jsonl") else {
            continue;
        };
        if day < first_day.as_str() {
            continue;
        }
        let text = std::fs::read_to_string(entry.path()).map_err(io)?;
        rows.extend(
            text.lines()
                .filter_map(|l| serde_json::from_str::<LogRow>(l).ok())
                .filter(|r| {
                    DateTime::parse_from_rfc3339(&r.ts)
                        .is_ok_and(|t| t.with_timezone(&Utc) >= cutoff)
                }),
        );
    }
    rows.sort_by(|a, b| a.ts.cmp(&b.ts));
    Ok(rows)
}

/// Findings dropped at the day cap on days on or after `cutoff`'s day.
///
/// Why: a full day file drops rows; a report that showed only the rows on
/// disk would read a full day as a quiet one.
/// What: sums the sizes of `<day>.dropped` files (one byte per drop, written
/// by the shared day-file appender). A missing directory is zero.
/// Test: `the_report_shows_the_day_cap_drop_count`.
pub fn read_drops(root: &Path, cutoff: DateTime<Utc>) -> Result<u64, ScanError> {
    let dir = log_dir_in(root);
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(source) => {
            return Err(ScanError::Log {
                path: dir.display().to_string(),
                source,
            });
        }
    };
    let first_day = cutoff.format("%Y-%m-%d").to_string();
    let mut drops = 0;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(day) = name.strip_suffix(".dropped") else {
            continue;
        };
        if day >= first_day.as_str() {
            drops += entry
                .metadata()
                .map(|m| m.len())
                .map_err(|source| ScanError::Log {
                    path: entry.path().display().to_string(),
                    source,
                })?;
        }
    }
    Ok(drops)
}

/// The report text: positives by issue then rule, any day-cap drops, then
/// [`NOT_COVERED`].
///
/// Test: `the_report_groups_by_issue_and_rule_and_lists_the_gaps`,
/// `the_report_shows_the_day_cap_drop_count`.
pub fn render_report(rows: &[LogRow], drops: u64, window: &str) -> String {
    let mut by_issue: BTreeMap<(String, u64), BTreeMap<String, Vec<&LogRow>>> = BTreeMap::new();
    for r in rows {
        by_issue
            .entry((r.repo.clone(), r.issue))
            .or_default()
            .entry(format!("{}@{}", r.rule, r.rule_version))
            .or_default()
            .push(r);
    }
    let mut s = format!("Issue injection scan: positives in the last {window}\n");
    if rows.is_empty() && drops == 0 {
        s.push_str("No positives.\n");
    }
    for ((repo, issue), rules) in &by_issue {
        s.push_str(&format!("{repo}#{issue}\n"));
        for (rule, hits) in rules {
            let severity = format!("{:?}", hits[0].severity).to_lowercase();
            s.push_str(&format!("  {rule} {severity} x{}\n", hits.len()));
            for h in hits {
                s.push_str(&format!(
                    "    {} {}@{}: {}\n",
                    h.ts, h.field, h.start, h.excerpt
                ));
            }
        }
    }
    if !rows.is_empty() {
        s.push_str(&format!(
            "{} positive(s) across {} issue(s).\n",
            rows.len(),
            by_issue.len()
        ));
    }
    if drops > 0 {
        s.push_str(&format!(
            "{drops} finding(s) dropped at the day cap and not shown above.\n"
        ));
    }
    s.push_str("Not covered in v1:\n");
    for gap in NOT_COVERED {
        s.push_str(&format!("  - {gap}\n"));
    }
    s
}

/// The `tm doctor` row for the last [`DOCTOR_WINDOW_DAYS`] days at `now`.
///
/// Test: `the_doctor_row_warns_on_a_positive_and_is_ok_when_clean`,
/// `a_full_day_log_warns_and_is_not_counted_as_written`.
pub fn doctor_row(root: &Path, now: DateTime<Utc>) -> DoctorCheck {
    let set = match super::rules::ruleset() {
        Ok(set) => set,
        Err(e) => return DoctorCheck::new(DOCTOR_CHECK, CheckStatus::Fail, e.to_string()),
    };
    let cutoff = now - Duration::days(DOCTOR_WINDOW_DAYS);
    let read = read_rows(root, cutoff).and_then(|rows| Ok((rows, read_drops(root, cutoff)?)));
    let (rows, drops) = match read {
        Ok(read) => read,
        Err(e) => return DoctorCheck::new(DOCTOR_CHECK, CheckStatus::Unknown, e.to_string()),
    };
    if rows.is_empty() && drops == 0 {
        let msg = format!(
            "no positives in the last {DOCTOR_WINDOW_DAYS}d, ruleset v{}",
            set.version
        );
        return DoctorCheck::new(DOCTOR_CHECK, CheckStatus::Ok, msg);
    }
    let mut issues: Vec<(&str, u64)> = rows.iter().map(|r| (r.repo.as_str(), r.issue)).collect();
    issues.sort_unstable();
    issues.dedup();
    let dropped = if drops > 0 {
        format!(", {drops} dropped at the day cap")
    } else {
        String::new()
    };
    let msg = format!(
        "{} positive(s) across {} issue(s){dropped} in the last {DOCTOR_WINDOW_DAYS}d, ruleset v{} — run `tm issue injection-report`",
        rows.len(),
        issues.len(),
        set.version
    );
    DoctorCheck::new(DOCTOR_CHECK, CheckStatus::Warn, msg)
}
