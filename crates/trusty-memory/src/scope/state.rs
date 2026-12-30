//! The scope parts an [`AppState`] carries (#14699).
//!
//! Why: the router gate needs the engine, and a narrowed `memory_recall_all`
//! needs its palace set where the palace listing happens; both travel in the
//! state value, never in a task-local.
//! What: [`StateScope`]; [`AppState::with_scope_engine`] (tests),
//! [`AppState::with_scope_from_data_dir`] (the daemon) and
//! [`AppState::with_palace_filter`] (a narrowed recall_all).
//! Test: `recall_all_from_bound_searches_only_own_and_granted`.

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
    /// The per-session recall order (mm-T0q), shared by the gate and the
    /// recall handlers.
    pub sequence: Arc<RecallSequence>,
}

impl AppState {
    /// Mount `engine` as this daemon's scope gate.
    pub fn with_scope_engine(mut self, engine: Arc<ScopeEngine>) -> Self {
        self.scope.engine = Some(engine);
        self
    }

    /// Build the live engine from the daemon's data directory.
    ///
    /// What: `<data dir>/scope.toml` and `<data dir>/logs/scope-audit.jsonl`,
    /// the data dir being trusty-common's `resolve_data_dir("trusty-memory")`
    /// (under a sandbox `--dir`, `<dir>/data/trusty-memory`). A data dir that
    /// cannot be resolved mounts no gate and logs the error.
    pub fn with_scope_from_data_dir(self) -> Self {
        match trusty_common::resolve_data_dir("trusty-memory") {
            Ok(data_dir) => {
                let engine = ScopeEngine::live(&data_dir, self.data_root.clone());
                self.with_scope_engine(Arc::new(engine))
            }
            Err(e) => {
                tracing::error!(error = %e, "project scope: no data dir; no gate mounted");
                self
            }
        }
    }

    /// A copy whose palace listing keeps only `palaces`.
    pub fn with_palace_filter(mut self, palaces: Vec<String>) -> Self {
        self.scope.palace_filter = Some(palaces.into());
        self
    }
}
