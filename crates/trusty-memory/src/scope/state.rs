//! The scope parts an [`AppState`] carries (#14699).
//!
//! Why: the router gate needs the engine, and a narrowed `memory_recall_all`
//! needs its palace set where the palace listing happens; both travel in the
//! state value, never in a task-local.
//! What: [`StateScope`]; [`AppState::with_scope_engine`] (tests),
//! [`AppState::with_scope_from_data_dir`] (the daemon) and
//! [`AppState::with_palace_filter`] (a narrowed recall_all).
//! Test: `recall_all_from_bound_searches_only_own_and_granted`,
//! `rpc_scope_gate_mounts_from_the_given_data_dir`.

use std::path::Path;
use std::sync::Arc;

use crate::AppState;

use super::{RecallSequence, ScopeEngine};

/// The engine, when the daemon built one, and a recall's palace set.
#[derive(Clone, Default)]
pub struct StateScope {
    /// The engine the router gate runs; `None` mounts no gate.
    pub engine: Option<Arc<ScopeEngine>>,
    /// When set, the palace listing keeps only these ids.
    pub palace_filter: Option<Arc<[String]>>,
    /// The per-session recall order (#14699), shared by the gate and the
    /// recall handlers.
    pub sequence: Arc<RecallSequence>,
}

impl AppState {
    /// Mount `engine` as this daemon's scope gate.
    pub fn with_scope_engine(mut self, engine: Arc<ScopeEngine>) -> Self {
        self.scope.engine = Some(engine);
        self
    }

    /// Mount the live engine built from the daemon's data directory.
    ///
    /// Why: the gate must never go missing. A second data-dir resolve here
    /// could fail and mount no gate, which served every palace unscoped.
    /// What: `<data_dir>/scope.toml` and `<data_dir>/logs/scope-audit.jsonl`,
    /// `data_dir` being the one the daemon already resolved at startup (under
    /// a sandbox `--dir`, `<dir>/data/trusty-memory`). Always mounts a gate.
    /// Test: `rpc_scope_gate_mounts_from_the_given_data_dir`.
    pub fn with_scope_from_data_dir(self, data_dir: &Path) -> Self {
        // See #14699: no fallible resolve here, so no arm that mounts nothing.
        let engine = ScopeEngine::live(data_dir, self.data_root.clone());
        self.with_scope_engine(Arc::new(engine))
    }

    /// A copy whose palace listing keeps only `palaces`.
    pub fn with_palace_filter(mut self, palaces: Vec<String>) -> Self {
        self.scope.palace_filter = Some(palaces.into());
        self
    }
}
