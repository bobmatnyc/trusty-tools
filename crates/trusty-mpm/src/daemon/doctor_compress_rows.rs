//! `tm doctor` compress-rows-per-day probe (#11033).
//!
//! Why: a hook that stops firing, or a session on an old `tm`, shows first as
//! a drop in daily `compress` rows. Nothing flagged it, so compression could
//! go dark while the lifetime totals still looked healthy.
//! What: [`check_compress_rows`] counts `compress` rows per UTC day for the 14
//! complete days ending yesterday (today is partial and would read as a drop
//! every morning). `Warn` when yesterday is more than 80% below the window's
//! median, or when the automatic Bash rewrite was on yesterday and wrote no row
//! at all; `Ok` otherwise. #10973: when yesterday's own hook rows show that
//! rewrite off, the default, only a manual `tm compress` writes rows, so the
//! check says so and does not warn about a drop. The message and `data` carry
//! rows/day. Read-only; never `Fail`.
//! Test: the `tests` module below.

use std::path::Path;

use crate::core::doctor::{CheckStatus, DoctorCheck};
use crate::core::savings_status::compress_rows_per_day;
use crate::core::savings_status_window::{RewriteState, rewrite_state};

/// The check's name, as `tm doctor --json` reports it.
const NAME: &str = "compress_rows_per_day";
/// Days in the comparison window.
const WINDOW_DAYS: u32 = 14;

/// Probe the savings ledger under `framework_root` against today's UTC date.
///
/// Test: `a_drop_with_the_rewrite_off_is_ok_and_says_so`,
/// `old_rewrite_off_evidence_does_not_hide_a_dead_hook`,
/// `no_rows_with_the_rewrite_on_still_warns`.
pub(super) fn check_compress_rows(framework_root: &Path) -> DoctorCheck {
    let today = chrono::Utc::now().date_naive();
    let yesterday = today.pred_opt().unwrap_or(today);
    let series = compress_rows_per_day(framework_root, yesterday, WINDOW_DAYS);
    // #10973: only yesterday's own rows explain yesterday's count.
    let rewrite = rewrite_state(framework_root, yesterday, 1);
    let data = series.as_ref().ok().map(|series| {
        let rows: std::collections::BTreeMap<_, _> = series.iter().cloned().collect();
        serde_json::json!({ "rows_per_day": rows, "bash_rewrite": rewrite })
    });
    let check = build_check(series, &rewrite);
    match data {
        Some(data) => check.with_data(data),
        None => check,
    }
}

/// Median of the counts (mean of the middle two on an even length).
fn median(counts: &[u64]) -> f64 {
    let mut sorted = counts.to_vec();
    sorted.sort_unstable();
    match sorted.len() {
        0 => 0.0,
        n if n % 2 == 1 => sorted[n / 2] as f64,
        n => (sorted[n / 2 - 1] + sorted[n / 2]) as f64 / 2.0,
    }
}

/// Fold the series into a verdict (pure).
///
/// What: `Warn` on a read error; `Ok` naming the switch when the rewrite was off
/// on the last day (#10973); `Warn` when it was on then and no row arrived; `Warn`
/// when the last day is under 20% of the median and the median is above zero;
/// `Ok` otherwise. Every arm but the first lists rows/day.
/// Test: `a_steady_series_is_quiet`, `a_drop_over_80_percent_warns`,
/// `an_unreadable_ledger_warns`.
fn build_check(series: Result<Vec<(String, u64)>, String>, rewrite: &RewriteState) -> DoctorCheck {
    let series = match series {
        Ok(series) => series,
        Err(e) => {
            return DoctorCheck::new(
                NAME,
                CheckStatus::Warn,
                format!("the savings ledger could not be read: {e}"),
            );
        }
    };
    let counts: Vec<u64> = series.iter().map(|(_, n)| *n).collect();
    let med = median(&counts);
    let rows: Vec<String> = series.iter().map(|(d, n)| format!("{d}={n}")).collect();
    let rows = rows.join(" ");
    let Some((last_day, last)) = series.last() else {
        return DoctorCheck::new(NAME, CheckStatus::Ok, "no days in window");
    };
    // #10973: off is the default and leaves only manual rows, so a drop is
    // expected; evidence from an earlier day says nothing about this one.
    if let RewriteState::Off(as_of) = rewrite
        && as_of == last_day
    {
        return DoctorCheck::new(
            NAME,
            CheckStatus::Ok,
            format!(
                "the automatic Bash rewrite is off (default; `TRUSTY_MPM_BASH_REWRITE` turns \
                 it on), as of {as_of}, so few or no compress rows are expected: {last} on \
                 {last_day}; rows/day: {rows}"
            ),
        );
    }
    if *last == 0 && matches!(rewrite, RewriteState::On(day) if day == last_day) {
        return DoctorCheck::new(
            NAME,
            CheckStatus::Warn,
            format!(
                "the automatic Bash rewrite was on {last_day} and wrote no compress row — \
                 check the compress hook and the installed tm version; rows/day: {rows}"
            ),
        );
    }
    if med > 0.0 && (*last as f64) < med * 0.2 {
        return DoctorCheck::new(
            NAME,
            CheckStatus::Warn,
            format!(
                "compress rows fell on {last_day}: {last} vs a {WINDOW_DAYS}-day median of \
                 {med} (over 80% below) — check the compress hook and the installed tm \
                 version; rows/day: {rows}"
            ),
        );
    }
    DoctorCheck::new(
        NAME,
        CheckStatus::Ok,
        format!(
            "{last} compress rows on {last_day} ({WINDOW_DAYS}-day median {med}); rows/day: {rows}"
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn series(counts: &[u64]) -> Result<Vec<(String, u64)>, String> {
        Ok(counts
            .iter()
            .enumerate()
            .map(|(i, n)| (format!("2026-11-{:02}", i + 1), *n))
            .collect())
    }

    #[test]
    fn a_steady_series_is_quiet() {
        let check = build_check(
            series(&[40, 42, 38, 41, 39, 40, 44, 37, 40, 41, 43, 39, 40, 35]),
            &RewriteState::Unknown,
        );
        assert_eq!(check.status, CheckStatus::Ok, "{}", check.message);
        assert!(check.message.contains("2026-11-14=35"), "{}", check.message);
    }

    #[test]
    fn a_drop_over_80_percent_warns() {
        let check = build_check(
            series(&[40, 42, 38, 41, 39, 40, 44, 37, 40, 41, 43, 39, 40, 7]),
            &RewriteState::Unknown,
        );
        assert_eq!(check.status, CheckStatus::Warn, "{}", check.message);
        assert!(
            check.message.contains("over 80% below"),
            "{}",
            check.message
        );
        assert!(
            check.message.contains("rows/day: 2026-11-01=40"),
            "{}",
            check.message
        );
    }

    /// Seed `root` with 13 days of 40 `compress` rows, none yesterday, and one
    /// Bash opportunity row `age` days before yesterday carrying `skip_reason`.
    fn seed_a_drop(root: &Path, skip_reason: &str, age: u64) {
        let yesterday = chrono::Utc::now().date_naive() - chrono::Days::new(1);
        let seen = yesterday - chrono::Days::new(age);
        let mut ledger = String::new();
        for back in 1..WINDOW_DAYS {
            let day = yesterday - chrono::Days::new(u64::from(back));
            for _ in 0..40 {
                ledger.push_str(&format!(
                    "{{\"ts\":\"{day}T01:00:00Z\",\"technique\":\"compress\"}}\n"
                ));
            }
        }
        let opportunity = root.join("usage").join("opportunity");
        std::fs::create_dir_all(&opportunity).expect("mkdir");
        std::fs::write(root.join("usage").join("savings.jsonl"), ledger).expect("ledger");
        std::fs::write(
            opportunity.join(format!("{seen}.jsonl")),
            format!(
                r#"{{"ts":"{seen}T01:00:00Z","session_id":"s","event":"PostToolUse","tool_type":"bash","tool_name":"git diff","bytes_returned":9,"bytes_scanned":9,"would_compress_bytes":9,"skip_reason":"{skip_reason}"}}"#
            ),
        )
        .expect("opportunity");
    }

    /// #10973: the hook was off six days ago and has written nothing since, so
    /// it may be dead; old evidence does not explain yesterday's drop.
    #[test]
    fn old_rewrite_off_evidence_does_not_hide_a_dead_hook() {
        let dir = tempfile::tempdir().expect("tmp");
        seed_a_drop(dir.path(), "rewrite_off", 6);
        let check = check_compress_rows(dir.path());
        assert_eq!(check.status, CheckStatus::Warn, "{}", check.message);
        assert!(
            check.message.contains("check the compress hook"),
            "{}",
            check.message
        );
    }

    /// #10973: with the rewrite off few or no `compress` rows are expected; the
    /// check says so and does not send anyone to the hook.
    #[test]
    fn a_drop_with_the_rewrite_off_is_ok_and_says_so() {
        let dir = tempfile::tempdir().expect("tmp");
        seed_a_drop(dir.path(), "rewrite_off", 0);
        let check = check_compress_rows(dir.path());
        assert_eq!(check.status, CheckStatus::Ok, "{}", check.message);
        assert!(
            check.message.contains("Bash rewrite is off"),
            "{}",
            check.message
        );
        assert!(
            !check.message.contains("check the compress hook"),
            "{}",
            check.message
        );
    }

    /// #10973: the rewrite ran and no row arrived, which is the fault this
    /// check exists for.
    #[test]
    fn no_rows_with_the_rewrite_on_still_warns() {
        let dir = tempfile::tempdir().expect("tmp");
        seed_a_drop(dir.path(), "no_filter", 0);
        let check = check_compress_rows(dir.path());
        assert_eq!(check.status, CheckStatus::Warn, "{}", check.message);
        // No history either: the median is 0, and it must still warn.
        std::fs::remove_file(dir.path().join("usage").join("savings.jsonl")).expect("rm");
        let check = check_compress_rows(dir.path());
        assert_eq!(check.status, CheckStatus::Warn, "{}", check.message);
        assert!(
            check.message.contains("check the compress hook"),
            "{}",
            check.message
        );
    }

    #[test]
    fn an_unreadable_ledger_warns() {
        let check = build_check(Err("permission denied".to_string()), &RewriteState::Unknown);
        assert_eq!(check.status, CheckStatus::Warn);
        assert!(check.message.contains("permission denied"));
    }
}
