//! `tm doctor`'s `worktrees` probe — orphan count and its remediation hint.
//!
//! Why: split out of `doctor.rs` to keep that file under the 500-SLOC
//! production cap when #5947 replaced the probe's own orphan heuristic with the
//! reconciled inventory's classification.
//! What: [`WORKTREE_REMEDIATION_COMMAND`], [`WorktreeOrphanCounts`],
//! [`gather_worktree_counts`], [`check_worktrees`], and [`worktrees_row`].
//! Test: `worktrees_no_orphans_is_ok`, `worktrees_unowned_worktree_is_not_an_orphan`,
//! `worktrees_with_orphan_is_warn`, `worktrees_without_a_reconciled_inventory_is_unknown`
//! (all in `doctor_tests.rs`), plus `doctor_worktree_remediation_command_parses`
//! in the `tm` binary's CLI suite.

use std::path::Path;

use crate::core::doctor::{CheckStatus, DoctorCheck};
use crate::session_manager::worktree_inventory_scan::{
    InventoryScan, PartialInventory, ScanProgress,
};
use crate::session_manager::worktree_reconcile::ReconcileReport;

/// The command `tm doctor` tells an operator to run when it finds orphaned
/// worktrees (#5947).
///
/// Why: the hint used to read `tm session prune --worktrees`, and that flag has
/// never existed — `tm session prune` takes `--state` only, so the suggested
/// fix did not parse. A named constant is what lets the CLI's own clap parser
/// assert the string still resolves, so a renamed or removed flag fails a test
/// instead of silently leaving the hint pointing at nothing.
/// What: the dry-run form of the real reclaim verb. It previews and removes
/// nothing; `--force` is the operator's separate decision. `--all-projects`
/// (#8782) because the count doctor reports spans every registered project,
/// while the verb alone previews only the checkout it runs in.
/// Test: `doctor_worktree_remediation_command_parses` (in the `tm` binary's
/// suite, against the real `Cli`), `worktrees_with_orphan_is_warn`.
pub const WORKTREE_REMEDIATION_COMMAND: &str = "tm session prune-worktrees --all-projects";

/// The reconciled worktree inventory, reduced to the four numbers doctor
/// reports (#5947).
///
/// Why: [`crate::daemon::doctor::run_doctor`] is public and the reconciled
/// report is crate-internal,
/// so the check takes this instead — and taking only counts also makes the
/// no-inventory case (`None`) explicit at the call site rather than something
/// the probe has to infer.
/// What: `orphaned` is the ONLY count that drives the verdict; the other three
/// are report text, so an operator can see how many worktrees were examined and
/// why the rest were spared.
/// Test: `worktrees_unowned_worktree_is_not_an_orphan`,
/// `worktrees_with_orphan_is_warn`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WorktreeOrphanCounts {
    /// Every worktree the inventory classified.
    pub total: usize,
    /// Classified LIVE — some signal vetoes reclamation.
    pub live: usize,
    /// Classified UNKNOWN — not established as reclaimable, so not an orphan.
    pub unknown: usize,
    /// Classified ORPHANED — the count doctor warns on.
    pub orphaned: usize,
}

impl WorktreeOrphanCounts {
    /// Reduce a reconciled inventory to the counts doctor reports (#5947).
    pub(crate) fn from_reconcile(report: &ReconcileReport) -> Self {
        Self {
            total: report.counts.total,
            live: report.counts.live,
            unknown: report.counts.unknown,
            orphaned: report.counts.orphaned,
        }
    }
}

/// Gather the reconciled worktree counts for [`run_doctor`] (#5947).
///
/// Why: the inventory needs the session store and live tmux panes, which only
/// the manager has — and a failure to gather it must reach doctor as `None`
/// (reported `Unknown`) rather than as a zero that would read as healthy.
/// What: runs the same report-only reconciliation `tm session
/// reconcile-worktrees` serves, reduced to counts. Reads only.
/// Test: `worktrees_unowned_worktree_is_not_an_orphan` covers the classification
/// this feeds; `doctor_endpoint_returns_report` covers the wiring.
pub(crate) async fn gather_worktree_counts(
    mgr: &crate::session_manager::SessionManager,
    repos_root: &Path,
    // #7357: resolved by `run_doctor_for_manager`, never here.
    adopted: &[std::path::PathBuf],
    // #12218: the scan's blocking thread stops itself here.
    deadline: std::time::Instant,
    // #12500: the scan's running counts, read by doctor if its bound fires first.
    progress: &std::sync::Arc<ScanProgress>,
) -> InventoryOutcome {
    let progress = std::sync::Arc::clone(progress);
    match mgr
        .reconcile_worktree_inventory_until(repos_root, adopted, Some(deadline), progress)
        .await
    {
        Ok(InventoryScan::Complete(report)) => {
            InventoryOutcome::Counts(WorktreeOrphanCounts::from_reconcile(&report))
        }
        // #12500: the stopped scan's floor reaches the row, not a bare timeout.
        Ok(InventoryScan::Stopped(partial)) => InventoryOutcome::DeadlineReached(partial),
        Err(e) => {
            tracing::error!("doctor: worktree inventory unavailable: {e}");
            InventoryOutcome::Unavailable
        }
    }
}

/// What the bounded worktree inventory produced for doctor (#12218).
///
/// Why: a scan that hit its deadline and a scan that failed are different rows —
/// the first is the partial-scan row, the second the "unavailable" row — and
/// neither may read as a complete count.
/// Test: `a_deadline_reached_inventory_yields_the_partial_row_and_the_rest_still_run`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InventoryOutcome {
    /// The scan finished; these are its counts.
    Counts(WorktreeOrphanCounts),
    /// The scan failed; no count was established.
    Unavailable,
    /// The scan stopped at its deadline; these counts are a floor (#12500).
    DeadlineReached(PartialInventory),
}

/// Probe for orphaned per-session git worktrees under the managed workspace root.
///
/// Why: `decommission` now calls `git worktree remove` (#1840), but sessions
/// that were decommissioned before this fix—or where `git worktree remove`
/// failed—may leave stale `.worktrees/<session-id>/` directories on disk. This
/// probe surfaces orphaned dirs so operators know to reclaim them.
///
/// #5947: it used to count orphans itself, as "every git-registered worktree
/// under a managed project that no live session lists as its workspace". That
/// is not what an orphan is, and it reported 198 of them on a fleet where
/// `tm session prune-worktrees` and `tm session reconcile-worktrees` both found
/// zero — because a worktree owned by a running agent, locked by the operator,
/// holding unsaved work, or carrying no ownership sentinel at all is not
/// reclaimable and never was. Doctor now reads the SAME classification those
/// two verbs share
/// ([`crate::session_manager::worktree_reconcile::reconcile_worktrees`]) and
/// reports its `ORPHANED` count, so a third independent answer to "is this
/// worktree an orphan" no longer exists.
/// What: reports `Ok` (no managed workspace root, or root absent), `Unknown`
/// (the reconciled inventory could not be gathered — a count was never
/// established, so neither `Ok` nor `Warn` would be honest), `Ok` (zero
/// orphans, with the LIVE/UNKNOWN split so the operator can see what was
/// examined), or `Warn` naming [`WORKTREE_REMEDIATION_COMMAND`].
///
/// Still REPORT-ONLY — it counts, it never removes.
/// Test: `worktrees_no_orphans_is_ok`,
/// `worktrees_unowned_worktree_is_not_an_orphan`, `worktrees_with_orphan_is_warn`,
/// `worktrees_without_a_reconciled_inventory_is_unknown`.
pub(super) async fn check_worktrees(
    repos_root: Option<&Path>,
    reconcile: Option<WorktreeOrphanCounts>,
) -> DoctorCheck {
    let Some(root) = repos_root else {
        // No managed workspace root configured — this is a normal state for
        // operators who don't use in-project worktree sessions (#1840).
        return DoctorCheck::new(
            "worktrees",
            CheckStatus::Ok,
            "no managed workspace root configured — worktree scan skipped",
        );
    };
    if !root.is_dir() {
        return DoctorCheck::new(
            "worktrees",
            CheckStatus::Ok,
            format!("{} does not exist — no worktrees to check", root.display()),
        );
    }
    // #5947: no inventory means no count — say so rather than reporting a
    // number nothing produced.
    let Some(counts) = reconcile else {
        return DoctorCheck::new(
            "worktrees",
            CheckStatus::Unknown,
            "worktree inventory unavailable — orphan count not established; run \
             `tm session reconcile-worktrees`",
        );
    };

    if counts.orphaned == 0 {
        DoctorCheck::new(
            "worktrees",
            CheckStatus::Ok,
            format!(
                "no orphaned worktrees found ({} worktree(s) examined: {} live, {} not \
                 reclaimable — `tm session reconcile-worktrees` explains each)",
                counts.total, counts.live, counts.unknown
            ),
        )
    } else {
        DoctorCheck::new(
            "worktrees",
            CheckStatus::Warn,
            format!(
                "{} orphaned worktree dir(s) found — run `{WORKTREE_REMEDIATION_COMMAND}` to \
                 preview, then `--force` to remove",
                counts.orphaned
            ),
        )
    }
}

/// How much earlier than doctor's inventory bound the scan's own deadline falls
/// (#12500).
///
/// Why: the scan only checks its deadline between `git` calls; stopping first
/// lets it usually answer on its own. When a call overruns the margin anyway,
/// [`worktrees_row`] reads the scan's [`ScanProgress`] instead.
pub(crate) const WORKTREE_SCAN_STOP_MARGIN: std::time::Duration = std::time::Duration::from_secs(1);

/// The `worktrees` row for what the bounded inventory produced (#11885, #12500).
///
/// Why: a finished scan, a failed scan, a scan stopped at its deadline, and a
/// scan that never answered within `limit` are four different rows.
/// What: counts go through [`check_worktrees`]; a stopped scan becomes
/// [`partial_worktrees_row`]; a scan that never answered becomes the same
/// partial row, built from the counts it recorded in `progress`.
/// Test: `a_deadline_reached_inventory_yields_the_partial_row_and_the_rest_still_run`,
/// `a_never_finishing_inventory_yields_the_unestablished_partial_row`,
/// `an_inventory_stuck_past_the_outer_limit_keeps_its_recorded_counts`,
/// `a_finished_inventory_puts_its_counts_in_the_worktrees_row`.
pub(super) async fn worktrees_row(
    repos_root: &Path,
    outcome: Result<InventoryOutcome, DoctorCheck>,
    progress: &ScanProgress,
) -> DoctorCheck {
    match outcome {
        Ok(InventoryOutcome::Counts(counts)) => {
            check_worktrees(Some(repos_root), Some(counts)).await
        }
        Ok(InventoryOutcome::Unavailable) => check_worktrees(Some(repos_root), None).await,
        Ok(InventoryOutcome::DeadlineReached(partial)) => partial_worktrees_row(partial),
        // #11885: past the bound the row never waits on the scan.
        // #12500: and never reads a bare "timed out" — it states the counts the
        // scan recorded before the bound fired, whatever won the race.
        Err(_) => partial_worktrees_row(progress.snapshot()),
    }
}

/// The `worktrees` row for a scan stopped at its deadline (#12500).
///
/// Why: acceptance 1 of #12500 allows a bounded partial result that states
/// what was not measured; a bare "timed out" does not meet it.
/// What: names the orphan floor and the unscanned count (or says that count
/// was never established). `Warn` when an orphan was already found, else
/// `Unknown` — never `Ok`, because the unscanned rows were not examined.
/// Test: `a_stopped_scan_row_is_warn_with_an_orphan_and_unknown_without`,
/// `a_deadline_hit_on_a_real_inventory_reports_the_partial_scan`.
pub(crate) fn partial_worktrees_row(partial: PartialInventory) -> DoctorCheck {
    let unscanned = match partial.unscanned {
        Some(n) => format!("{n} unscanned"),
        None => "unscanned count not established (the deadline passed before the git \
                 registry was listed)"
            .to_string(),
    };
    let found = format!(
        "inventory scan stopped at its deadline: at least {} orphaned, {unscanned}; {} \
         worktree row(s) classified",
        partial.orphaned, partial.classified
    );
    if partial.orphaned > 0 {
        DoctorCheck::new(
            "worktrees",
            CheckStatus::Warn,
            format!(
                "{found} — run `{WORKTREE_REMEDIATION_COMMAND}` to preview, then `--force` \
                 to remove"
            ),
        )
    } else {
        DoctorCheck::new(
            "worktrees",
            CheckStatus::Unknown,
            format!("{found} — run `tm session reconcile-worktrees` for the full inventory"),
        )
    }
}
