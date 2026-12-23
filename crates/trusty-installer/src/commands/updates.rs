//! `tctl updates` — read-only listing of available updates (#1316, DOC-9 §1).
//!
//! Why: The read-only companion to `tctl upgrade`. It surfaces which stable-set
//! members have a newer published version *without performing any mutation* —
//! the safe "what would change?" view, and the data the opt-in auto-update check
//! reuses.
//!
//! What: Probes crates.io for each stable-set member via
//! `update_engine::check_candidates`, then renders the installed→latest diff —
//! either a human table (rustup-style narration) or a `--json` envelope. Never
//! mutates anything. Exit 0, or 1 when any lookup failed (#12474), or
//! `EXIT_SKIPPED_UNPUBLISHED` when a member has no crates.io release (#12846).
//!
//! Test: `tests::report_serialises` covers the JSON shape;
//! `tests::failed_lookups_render_could_not_check_and_exit_nonzero` the
//! fail-closed verdict; the network probe is side-effecting.

use serde::Serialize;

use super::runtime::block_on;
use super::stable_set::{default_scope, stable_set};
use super::update_engine::{
    check_candidates, CheckOutcome, LookupFailure, UpdateCandidate, EXIT_SKIPPED_UNPUBLISHED,
};
use crate::output::render_json;

/// The `tctl updates` report.
///
/// Why: A typed rollup keeps the machine output stable; the human path renders
/// the same data.
/// What: Holds the upgrade candidates and the total count.
/// Test: `tests::report_serialises`.
#[derive(Clone, Debug, Serialize)]
pub struct UpdatesReport {
    /// Fixed command tag for JSON consumers.
    pub command: &'static str,
    /// Members with a newer version available.
    pub candidates: Vec<UpdateCandidate>,
    /// Number of candidates (sugar for consumers).
    pub count: usize,
    /// #12474: members whose crates.io lookup failed; non-empty means exit 1.
    pub failures: Vec<LookupFailure>,
    /// #12846: members with no crates.io release — skipped, not up to date.
    pub skipped: Vec<LookupFailure>,
}

impl UpdatesReport {
    /// Build a report from a check outcome.
    ///
    /// Why: Centralises the `count` derivation.
    /// What: Sets `command = "updates"` and `count = candidates.len()`, and
    /// carries the failed lookups.
    /// Test: `tests::report_serialises`.
    fn build(outcome: CheckOutcome) -> Self {
        Self {
            command: "updates",
            count: outcome.candidates.len(),
            candidates: outcome.candidates,
            failures: outcome.failures,
            skipped: outcome.skipped,
        }
    }

    /// Process exit code: 1 when any lookup failed, else
    /// `EXIT_SKIPPED_UNPUBLISHED` when a member was skipped, else 0.
    ///
    /// Why: with crates.io unreachable the check exited 0, so automation read
    /// "up to date" from a check that never ran (#12474); a skipped member
    /// must not read as up to date either (#12846).
    /// What: available updates alone still exit 0 (read-only listing).
    /// Test: `tests::failed_lookups_render_could_not_check_and_exit_nonzero`,
    /// `tests::all_current_keeps_up_to_date_line_and_exit_zero`,
    /// `tests::available_updates_exit_zero`,
    /// `tests::check_reports_a_skip_not_up_to_date_12846`.
    fn exit_code(&self) -> i32 {
        // #12474: a failed lookup fails the check.
        if !self.failures.is_empty() {
            1
        } else if !self.skipped.is_empty() {
            // #12846: a skip is never a silent success.
            EXIT_SKIPPED_UNPUBLISHED
        } else {
            0
        }
    }
}

/// Handle `tctl updates [--latest]`.
///
/// Why: Phase-1 read-only update listing (#1316 priority 2).
///
/// What: Gathers candidates across the stable set and renders them. `latest` is
/// accepted for surface compatibility; the listing always reports the latest
/// crates.io release (there is no separate BOM pin in Phase 1, so `--latest` and
/// the default are equivalent today). Returns 0 when every lookup succeeded,
/// with or without updates available. Returns 1 when any lookup failed
/// (#12474), or when a `--json` write to stdout fails, so automation never reads
/// false success.
///
/// Test: `check_with_unreachable_crates_io_exits_nonzero_and_names_members`
/// (tests/upgrade_check_fail_closed.rs); the report shaping via `UpdatesReport`.
pub fn run(latest: bool, json: bool) -> i32 {
    // TODO(#1316): honour --latest once BOM/version pinning lands
    let _ = latest; // Phase 1: latest == default (no BOM pin yet).
    let report = block_on(gather());
    if json {
        // A failed machine-readable write must not exit 0: automation would
        // read success from the exit code while the JSON never arrived.
        if render_json(&report).is_err() {
            eprintln!("tctl updates: failed to write JSON output");
            return 1;
        }
    } else {
        print!("{}", render_human(&report));
    }
    report.exit_code()
}

/// Probe the stable set for candidates and build the report.
///
/// Why: The async core, isolated from the sync CLI shell.
/// What: Calls `check_candidates` over the bare scope, which keeps failed
/// lookups. #13770: an absent opt-in member is not looked up.
/// Test: `check_with_unreachable_crates_io_exits_nonzero_and_names_members`.
async fn gather() -> UpdatesReport {
    // #13770: `tctl updates` takes no names, so it is always the bare scope.
    UpdatesReport::build(check_candidates(&default_scope(stable_set())).await)
}

/// Render the human-readable updates listing.
///
/// Why: Operators want a quick scan of what is stale, and of what could not be
/// checked (#12474).
/// What: One line per candidate (`name installed → latest`), then a
/// "could not check" block naming each failed member and its error. The
/// "up to date" line prints only when there are no candidates AND no failures.
/// Test: `tests::failed_lookups_render_could_not_check_and_exit_nonzero`,
/// `tests::partial_failure_lists_both`,
/// `tests::all_current_keeps_up_to_date_line_and_exit_zero`.
fn render_human(report: &UpdatesReport) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    // #12474, #12846: "up to date" only when every lookup answered a version.
    if report.candidates.is_empty() && report.failures.is_empty() && report.skipped.is_empty() {
        out.push_str("All stable-set tools are up to date.\n");
        return out;
    }
    if !report.candidates.is_empty() {
        let _ = writeln!(out, "{} update(s) available:", report.count);
    }
    for c in &report.candidates {
        let installed = c.installed.as_deref().unwrap_or("(not installed)");
        // `is_install` distinguishes a fresh install (binary absent) from an
        // upgrade of an existing one, so the operator knows what `tctl upgrade`
        // will do before they confirm.
        let action = if c.is_install {
            "will install"
        } else {
            "will upgrade"
        };
        let _ = writeln!(
            out,
            "  {}  {} → {}  ({action})",
            c.crate_name, installed, c.latest
        );
    }
    if !report.candidates.is_empty() {
        out.push_str("Run `tctl upgrade` to apply (you will be asked to confirm).\n");
    }
    out.push_str(&render_failures(&report.failures));
    out.push_str(&render_skips(&report.skipped));
    out
}

/// One warning line per member skipped for having no crates.io release
/// (#12846); empty when none. Shared with `tctl upgrade`.
/// Test: `tests::check_reports_a_skip_not_up_to_date_12846`.
pub(super) fn render_skips(skipped: &[LookupFailure]) -> String {
    skipped
        .iter()
        .map(|s| format!("warning: skipped {}: {}\n", s.crate_name, s.reason))
        .collect()
}

/// The "could not check" block naming each failed member (#12474); empty when
/// there are no failures. Shared with `tctl upgrade`.
/// Test: `tests::failed_lookups_render_could_not_check_and_exit_nonzero`.
pub(super) fn render_failures(failures: &[LookupFailure]) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    if failures.is_empty() {
        return out;
    }
    let _ = writeln!(
        out,
        "could not check {} tool(s) (version lookup failed):",
        failures.len()
    );
    for f in failures {
        let _ = writeln!(out, "  {}: {}", f.crate_name, f.reason);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::update_engine::UpdateCandidate;

    fn candidate(name: &str) -> UpdateCandidate {
        UpdateCandidate {
            crate_name: name.to_owned(),
            binary: name.to_owned(),
            installed: Some("0.19.0".to_owned()),
            latest: "0.20.0".to_owned(),
            daemon: true,
            is_install: false,
        }
    }

    fn failure(name: &str) -> LookupFailure {
        LookupFailure {
            crate_name: name.to_owned(),
            reason: "connection refused".to_owned(),
        }
    }

    fn report(candidates: Vec<UpdateCandidate>, failures: Vec<LookupFailure>) -> UpdatesReport {
        UpdatesReport::build(CheckOutcome {
            candidates,
            failures,
            skipped: Vec::new(),
        })
    }

    /// Why: The JSON envelope is a public contract; pin its shape and count.
    /// What: Builds a report with one candidate and one failure; asserts the keys.
    /// Test: This is the test.
    #[test]
    fn report_serialises() {
        let report = report(
            vec![candidate("trusty-search")],
            vec![failure("trusty-memory")],
        );
        let v = serde_json::to_value(&report).expect("serialises");
        assert_eq!(v["command"], "updates");
        assert_eq!(v["count"], 1);
        assert_eq!(v["candidates"][0]["latest"], "0.20.0");
        assert_eq!(v["failures"][0]["crate_name"], "trusty-memory");
    }

    /// Why: An empty candidate list must report count 0 cleanly.
    /// What: Builds an empty report; asserts count 0.
    /// Test: This is the test.
    #[test]
    fn empty_report_count_zero() {
        assert_eq!(report(vec![], vec![]).count, 0);
    }

    /// Why (#12474): every lookup failing printed "up to date" and exited 0.
    /// What: two failures, no candidate: exit 1, "could not check", both
    /// members named, no "up to date" line.
    /// Test: This is the test.
    #[test]
    fn failed_lookups_render_could_not_check_and_exit_nonzero() {
        let r = report(
            vec![],
            vec![failure("trusty-search"), failure("trusty-memory")],
        );
        let text = render_human(&r);
        assert_eq!(r.exit_code(), 1, "{text}");
        assert!(text.contains("could not check 2 tool(s)"), "{text}");
        assert!(text.contains("trusty-search: connection refused"), "{text}");
        assert!(text.contains("trusty-memory: connection refused"), "{text}");
        assert!(!text.contains("up to date"), "{text}");
    }

    /// Why (#12474): a partial outage must still list what was checked.
    /// What: one candidate, one failure: both rendered, exit 1.
    /// Test: This is the test.
    #[test]
    fn partial_failure_lists_both() {
        let r = report(
            vec![candidate("trusty-search")],
            vec![failure("trusty-memory")],
        );
        let text = render_human(&r);
        assert_eq!(r.exit_code(), 1, "{text}");
        assert!(text.contains("trusty-search  0.19.0 → 0.20.0"), "{text}");
        assert!(text.contains("could not check 1 tool(s)"), "{text}");
        assert!(text.contains("trusty-memory: connection refused"), "{text}");
    }

    /// Why (#12474): the all-current output and exit 0 stay as they were.
    /// What: no candidate, no failure: exactly the up-to-date line, exit 0.
    /// Test: This is the test.
    #[test]
    fn all_current_keeps_up_to_date_line_and_exit_zero() {
        let r = report(vec![], vec![]);
        assert_eq!(render_human(&r), "All stable-set tools are up to date.\n");
        assert_eq!(r.exit_code(), 0);
    }

    /// Why (#12474): available updates with every lookup answered keep exit 0.
    /// What: one candidate, no failure: exit 0, no "could not check".
    /// Test: This is the test.
    #[test]
    fn available_updates_exit_zero() {
        let r = report(vec![candidate("trusty-search")], vec![]);
        let text = render_human(&r);
        assert_eq!(r.exit_code(), 0);
        assert!(text.starts_with("1 update(s) available:"), "{text}");
        assert!(!text.contains("could not check"), "{text}");
    }

    /// Why (#12846): `tctl upgrade --check` must report a member crates.io
    /// has no release of, never "up to date" and never exit 0.
    /// What: one skipped member, nothing else: one warning line naming it and
    /// the reason, no up-to-date line, exit 5, JSON `skipped` (not
    /// `candidates` or `failures`) names it.
    /// Test: This is the test.
    #[test]
    fn check_reports_a_skip_not_up_to_date_12846() {
        use crate::commands::update_engine::UNPUBLISHED_REASON;
        let r = UpdatesReport::build(CheckOutcome {
            skipped: vec![LookupFailure {
                crate_name: "trusty-summarizer".to_owned(),
                reason: UNPUBLISHED_REASON.to_owned(),
            }],
            ..CheckOutcome::default()
        });
        let text = render_human(&r);
        assert_eq!(
            text,
            format!("warning: skipped trusty-summarizer: {UNPUBLISHED_REASON}\n")
        );
        assert_eq!(r.exit_code(), EXIT_SKIPPED_UNPUBLISHED);
        assert_eq!(r.exit_code(), 5);
        let v = serde_json::to_value(&r).expect("serialises");
        assert_eq!(v["skipped"][0]["crate_name"], "trusty-summarizer");
        assert_eq!(v["count"], 0);
        assert_eq!(v["failures"].as_array().map(Vec::len), Some(0));
    }
}
