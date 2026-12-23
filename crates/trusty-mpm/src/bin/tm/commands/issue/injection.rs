//! `tm issue injection-report`, and the read-site hook every `tm issue` verb
//! that reads issue text calls.
//!
//! Why: the scan lives in the library ([`trusty_mpm::core::issue_scan`]); the
//! binary owns the framework-root resolution and the stderr output.
//! What: [`guard`] scans an issue's fields, logs new findings under the
//! resolved framework root and prints the banner and any warning to stderr,
//! leaving the issue text untouched. The repo name is resolved only when
//! something matched, so a clean read costs no extra `gh` call. [`report()`]
//! prints the log for a `--since` window.
//! Test: the library tests in `core/issue_scan/tests.rs`; the read-path test
//! `a_planted_issue_read_through_next_logs_once_and_passes_text_through`.

use std::path::PathBuf;

use trusty_mpm::core::issue_scan::{self, IssueRead, report};

use crate::commands::managed_root::resolve_managed_paths;

/// The framework root the log lives under, `None` when it cannot be resolved.
pub(crate) fn scan_root() -> Option<PathBuf> {
    resolve_managed_paths(None).ok().map(|m| m.root)
}

/// The reader's session id: `CLAUDE_SESSION_ID`, else `TM_MANAGED_SESSION_ID`.
pub(crate) fn reader_id() -> String {
    ["CLAUDE_SESSION_ID", "TM_MANAGED_SESSION_ID"]
        .iter()
        .find_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty()))
        .unwrap_or_default()
}

/// Scan one issue's fields; print the banner and warnings to stderr.
///
/// Why: one line per read site, and the fail-open rule in one place.
/// What: a rule-file failure prints a warning and returns; a positive
/// resolves `repo`, logs, and prints the banner (and a warning when the log
/// write failed). The caller's text is never changed.
/// Test: `a_planted_issue_read_through_next_logs_once_and_passes_text_through`.
pub(crate) fn guard(
    source: &str,
    issue: u64,
    repo: &dyn Fn() -> String,
    fields: &[(String, &str)],
) {
    let hits = match issue_scan::scan_fields(fields) {
        Ok(hits) => hits,
        Err(e) => {
            eprintln!("warning: {e}; issue text of #{issue} was not scanned");
            return;
        }
    };
    if hits.is_empty() {
        return;
    }
    let root = scan_root();
    let repo = repo();
    let reader = reader_id();
    let read = IssueRead {
        root: root.as_deref(),
        repo: &repo,
        issue,
        source,
        reader: &reader,
    };
    for line in issue_scan::record_hits(&read, &hits).lines() {
        eprintln!("{line}");
    }
}

/// The field list for a comment array: `comment:<index>`.
pub(crate) fn comment_fields(comments: &[String]) -> Vec<(String, &str)> {
    comments
        .iter()
        .enumerate()
        .map(|(i, c)| (format!("comment:{i}"), c.as_str()))
        .collect()
}

/// `tm issue injection-report [--since <dur>]`.
///
/// What: reads the log and the day-cap drop counts under the resolved
/// framework root for the window and prints [`report::render_report`], which
/// ends with the v1 coverage gaps.
/// Test: `the_report_groups_by_issue_and_rule_and_lists_the_gaps`,
/// `the_report_shows_the_day_cap_drop_count`; this is glue.
pub(crate) fn report(since: &str) -> anyhow::Result<()> {
    let cutoff = report::since_cutoff(since, chrono::Utc::now())?;
    let root = resolve_managed_paths(None)?.root;
    let rows = report::read_rows(&root, cutoff)?;
    let drops = report::read_drops(&root, cutoff)?;
    print!("{}", report::render_report(&rows, drops, since.trim()));
    Ok(())
}
