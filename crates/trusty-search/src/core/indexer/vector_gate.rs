//! Per-index vector-lane block for an embedder mismatch (#10664, ruling D3b).
//!
//! Why: an index whose vectors came from another model or dimension ranks
//! noise on the vector lane. Owner ruling D3b: stop vector search for it and
//! rebuild it automatically.
//! What: [`VectorGate`] lives on the `CodeIndexer`, whose `Arc` survives every
//! handle rebuild and the staged swap. A load sets the block; queries read
//! [`VectorGate::is_blocked`] and skip the vector lane; only the automatic
//! rebuild's verified success clears it ([`VectorGate::unblock`]). A poisoned
//! lock reads as blocked, so no error path re-enables the lane.
//! Test: `core::indexer::tests::auto_rebuild_10664`.

use std::sync::Mutex;

use crate::core::embedder_identity::EmbedderIdentity;

/// Where a blocked index's automatic rebuild stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RebuildState {
    /// In the daemon-wide queue.
    Queued,
    /// Queued, waiting for another reindex or lease of this index to end.
    WaitingForIndex,
    /// Queued, waiting for the evicted index to be woken by a query.
    WaitingForWake,
    /// The rebuild's forced reindex is running; `attempt` counts from 1.
    Running { attempt: u32 },
    /// An attempt failed; the next one starts after a backoff.
    Backoff { attempt: u32 },
    /// Every attempt failed; the index stays text-only, nothing retries.
    Failed { attempts: u32 },
}

impl RebuildState {
    /// The status label, e.g. `queued` or `rebuild_failed`.
    pub fn label(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::WaitingForIndex => "waiting_for_index",
            Self::WaitingForWake => "waiting_for_wake",
            Self::Running { .. } => "running",
            Self::Backoff { .. } => "backoff",
            Self::Failed { .. } => "rebuild_failed",
        }
    }

    fn attempts(self) -> u32 {
        match self {
            Self::Running { attempt } | Self::Backoff { attempt } => attempt,
            Self::Failed { attempts } => attempts,
            _ => 0,
        }
    }
}

/// The identities behind a block and its rebuild's progress.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VectorBlock {
    pub stored: EmbedderIdentity,
    pub active: EmbedderIdentity,
    pub state: RebuildState,
}

/// The vector-lane block of one index; empty means the lane is enabled.
#[derive(Debug, Default)]
pub struct VectorGate {
    block: Mutex<Option<VectorBlock>>,
}

impl VectorGate {
    /// `true` while queries must skip the vector lane; a poisoned lock is `true`.
    pub fn is_blocked(&self) -> bool {
        self.block.lock().map(|b| b.is_some()).unwrap_or(true)
    }

    /// The current block, `None` when the lane is enabled (or the lock is poisoned).
    pub fn snapshot(&self) -> Option<VectorBlock> {
        self.block.lock().ok().and_then(|b| b.clone())
    }

    /// Block the lane for a mismatch; the rebuild starts `Queued`.
    pub fn block(&self, stored: EmbedderIdentity, active: EmbedderIdentity) {
        let mut slot = self.block.lock().unwrap_or_else(|p| p.into_inner());
        *slot = Some(VectorBlock {
            stored,
            active,
            state: RebuildState::Queued,
        });
    }

    /// Record the rebuild's progress; a no-op when the lane is not blocked.
    pub fn set_state(&self, state: RebuildState) {
        let mut slot = self.block.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(block) = slot.as_mut() {
            block.state = state;
        }
    }

    /// Re-enable the lane. Called only after a verified matching rebuild.
    pub fn unblock(&self) {
        if let Ok(mut slot) = self.block.lock() {
            *slot = None;
        }
    }

    /// The status `vector_lane` value and its `vector_lane_block` object.
    ///
    /// What: `("enabled", null)`, or `("disabled", {reason:
    /// "embedder_mismatch", stored, active, rebuild, attempts})`.
    /// Test: `a_model_mismatch_answers_text_only_and_skips_the_vector_lane`.
    pub fn status_json(&self) -> (&'static str, serde_json::Value) {
        if !self.is_blocked() {
            return ("enabled", serde_json::Value::Null);
        }
        let body = match self.snapshot() {
            Some(b) => serde_json::json!({
                "reason": "embedder_mismatch",
                "stored": b.stored,
                "active": b.active,
                "rebuild": b.state.label(),
                "attempts": b.state.attempts(),
            }),
            None => serde_json::json!({ "reason": "vector_gate_unreadable" }),
        };
        ("disabled", body)
    }
}
