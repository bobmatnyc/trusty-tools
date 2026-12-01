//! The embedder-identity surface of [`UsearchStore`] (#12271).
//!
//! Why: the retrieval layer holds a `UsearchStore`, not the `HnswStore` under
//! it; the check, the block and the whole-palace replacement reach it here.
//! What: [`UsearchStore::check_identity`] compares the stamp with the running
//! embedder and records the outcome on the store's gate;
//! [`UsearchStore::replace_all_vectors`] runs `HnswStore::replace_all` under
//! the #9487 op budget and clears the block once it commits.
//! Test: `a_same_dimension_model_change_blocks_then_rebuilds`,
//! `a_precision_only_change_warns_and_does_not_block`,
//! `an_absent_stamp_does_not_block`.

use std::collections::HashSet;

use anyhow::{Context, Result};

use super::UsearchStore;
use crate::engine::store::embedder_identity::{
    EmbedderIdentity, IdentityCheck, IdentityGate, PrecisionCensus, StampRead,
};

impl UsearchStore {
    /// Whether vector recall on this store is blocked by an identity mismatch.
    pub(crate) fn identity_blocked(&self) -> bool {
        self.inner.identity_gate().is_blocked()
    }

    /// The store's identity gate.
    pub(crate) fn identity_gate(&self) -> &IdentityGate {
        self.inner.identity_gate()
    }

    /// The palace stamp.
    pub(crate) fn read_stamp(&self) -> StampRead {
        self.inner.read_stamp()
    }

    /// The recorded precision of every live vector row.
    pub(crate) fn precision_census(&self) -> Result<PrecisionCensus> {
        Ok(self.inner.precision_census()?)
    }

    /// Compare the stamp with `active` and record the outcome on the gate.
    ///
    /// Why: owner ruling Dbj — a model or dimension mismatch blocks vector
    /// recall, a precision-only one warns, an absent or unreadable stamp never
    /// blocks.
    /// What: reads the stamp, compares, logs, and records the block and the
    /// precision later writes record. Returns the outcome.
    /// Test: `a_same_dimension_model_change_blocks_then_rebuilds`,
    /// `a_precision_only_change_warns_and_does_not_block`,
    /// `an_absent_stamp_does_not_block`.
    pub(crate) fn check_identity(
        &self,
        palace: &str,
        active: Option<EmbedderIdentity>,
    ) -> IdentityCheck {
        let check = IdentityCheck::compare(self.read_stamp(), active.clone());
        check.log_at_load(palace);
        self.identity_gate().record(check.clone(), active.as_ref());
        check
    }

    /// Replace every vector and write `stamp`, in one transaction, then clear
    /// the block (#12271).
    ///
    /// What: `HnswStore::replace_all` under the #9487 stall watchdog
    /// (`run_bounded_progress`): a tripped store spawns nothing, and a step
    /// that makes no progress for one op budget returns `BudgetExceeded`. On
    /// success the gate records the new outcome (`Match` for a stamped
    /// rebuild); on error the gate is as it was.
    /// Test: `a_same_dimension_model_change_blocks_then_rebuilds`,
    /// `a_failed_rebuild_keeps_the_block_and_the_old_vectors`,
    /// `a_rebuild_behind_a_parked_insert_gate_fails_within_the_budget`.
    pub(crate) async fn replace_all_vectors(
        &self,
        groups: Vec<(String, Vec<Vec<f32>>)>,
        live: HashSet<String>,
        stamp: Option<EmbedderIdentity>,
    ) -> Result<usize> {
        let inner = self.inner.clone();
        let written = stamp.clone();
        let rows = self
            .inner
            .run_bounded_progress("rebuild", move |progress| {
                Ok(inner.replace_all(&groups, &live, written.as_ref(), &progress)?)
            })
            .await
            .context("replace every vector")?;
        let check = IdentityCheck::compare(self.read_stamp(), stamp.clone());
        self.identity_gate().record(check, stamp.as_ref());
        Ok(rows)
    }
}
