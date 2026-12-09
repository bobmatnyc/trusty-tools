//! What a deadline-bounded worktree inventory scan produced (#12500).
//!
//! Why: a scan stopped at its deadline used to answer `None`, so `tm doctor`
//! could only print a bare "timed out" row. Acceptance 1 of #12500 allows a
//! bounded partial result that states what was not measured; this carries one.
//! What: [`InventoryScan`] (a full report, or what the scan had at its stop)
//! and [`PartialInventory`] (the orphans found so far and how much went
//! unscanned), plus [`ScanProgress`], the same counts while the scan runs.
//! Test: `a_scan_told_to_stop_reports_what_it_classified_and_asks_nothing_more`,
//! `an_inventory_past_its_deadline_answers_a_partial_scan`.

use std::sync::{Mutex, PoisonError};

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

/// What a running scan has established so far, readable from outside it (#12500).
///
/// Why: the scan's blocking thread checks its deadline only between `git` and
/// `tmux` calls, so doctor's outer bound can fire while one call is still
/// running. The doctor row must still report the counts the scan had, not a
/// bare "timed out" — so the scan writes its progress here as it goes and the
/// outer-timeout path reads it.
/// What: the scan records [`Self::listed`] once the universe is known and
/// [`Self::classified`] after each path; [`Self::snapshot`] reads the current
/// [`PartialInventory`]. Shared through an `Arc` owned by the doctor call that
/// starts the scan. A poisoned lock still yields its last recorded value.
/// Test: `an_inventory_stuck_past_the_outer_limit_keeps_its_recorded_counts`,
/// `a_scan_told_to_stop_reports_what_it_classified_and_asks_nothing_more`.
#[derive(Debug, Default)]
pub(crate) struct ScanProgress(Mutex<PartialInventory>);

impl ScanProgress {
    fn update(&self, f: impl FnOnce(&mut PartialInventory)) {
        f(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner));
    }

    /// The registry is listed: `paths` worktree paths are left to classify.
    pub(crate) fn listed(&self, paths: usize) {
        self.update(|p| p.unscanned = Some(paths));
    }

    /// One path was classified into `rows` (one row per claiming registry).
    pub(crate) fn classified(&self, rows: &[ReconciledWorktree]) {
        self.update(|p| {
            p.classified += rows.len();
            p.orphaned += rows
                .iter()
                .filter(|e| e.state == ReconcileState::Orphaned)
                .count();
            p.unscanned = p.unscanned.map(|n| n.saturating_sub(1));
        });
    }

    /// The counts recorded so far.
    pub(crate) fn snapshot(&self) -> PartialInventory {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The scan stops here: what it recorded, as a [`InventoryScan::Stopped`].
    pub(crate) fn stopped(&self) -> InventoryScan {
        InventoryScan::Stopped(self.snapshot())
    }
}
