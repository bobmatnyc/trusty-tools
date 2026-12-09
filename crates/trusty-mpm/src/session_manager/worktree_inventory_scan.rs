//! What a deadline-bounded worktree inventory scan produced (#12500).
//!
//! Why: a scan stopped at its deadline used to answer `None`, so `tm doctor`
//! could only print a bare "timed out" row. Acceptance 1 of #12500 allows a
//! bounded partial result that states what was not measured; this carries one.
//! What: [`InventoryScan`] (a full report, or what the scan had at its stop)
//! and [`PartialInventory`] (the orphans found so far and how much went
//! unscanned).
//! Test: `a_scan_told_to_stop_reports_what_it_classified_and_asks_nothing_more`,
//! `an_inventory_past_its_deadline_answers_a_partial_scan`.

use super::worktree_reconcile::{ReconcileReport, ReconcileState, ReconciledWorktree};

/// The outcome of a reconcile scan that may stop at a deadline (#12500).
#[derive(Debug, Clone)]
pub(crate) enum InventoryScan {
    /// The scan classified every path; this is the whole report.
    Complete(ReconcileReport),
    /// The scan stopped first; these counts are a floor, never a total.
    Stopped(PartialInventory),
}

/// What a stopped scan established before its deadline (#12500).
///
/// Why: an orphan already classified is a fact whether or not the rest of the
/// scan ran, so it can drive a `Warn`; the rows not reached cannot drive `Ok`.
/// What: `orphaned` is a lower bound. `unscanned` is the number of worktree
/// paths the scan never classified, or `None` when it stopped before the git
/// registry was listed and that number was never known.
/// Test: `a_scan_told_to_stop_reports_what_it_classified_and_asks_nothing_more`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct PartialInventory {
    /// Rows classified ORPHANED before the stop — at least this many exist.
    pub orphaned: usize,
    /// Rows classified before the stop.
    pub classified: usize,
    /// Worktree paths left unclassified; `None` when never counted.
    pub unscanned: Option<usize>,
}

impl PartialInventory {
    /// The counts of a scan stopped mid-classification with `unscanned` paths left.
    pub(crate) fn mid_classification(entries: &[ReconciledWorktree], unscanned: usize) -> Self {
        Self {
            orphaned: entries
                .iter()
                .filter(|e| e.state == ReconcileState::Orphaned)
                .count(),
            classified: entries.len(),
            unscanned: Some(unscanned),
        }
    }
}
