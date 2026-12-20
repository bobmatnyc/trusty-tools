//! What a daemon start does about the document indexes (#13766).
//!
//! Why: whether a start corrects and rebuilds an index by itself is the
//! owner's choice, so the one call that does it stands in [`run`], apart from
//! the correction (`super::repair`) and from the report.
//! What: [`spawn`] is called once per process, by the ask daemon for its own
//! instance and by the Runner for all of its instances.
//! Test: `a_start_corrects_the_smallest_folder_first_one_at_a_time`.

use super::load::{self, Registration};
use super::repair::{self, Own};
use crate::assistants::AssistantHome;
use crate::knowledge::{ProtectedStore, protected_index_id};
use crate::runner::log::{self, InstanceLog};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use trusty_common::search_rpc;

/// How often a start reads the status of an index being built.
const POLL: Duration = Duration::from_secs(5);

/// Check `homes`' own indexes in a task of its own, so a search daemon that
/// is slow or absent never holds a start. Each instance's lines go to its log.
pub(crate) fn spawn(homes: Vec<(AssistantHome, Arc<InstanceLog>)>) {
    let owns = homes
        .into_iter()
        .map(|(home, log)| {
            let store = ProtectedStore {
                root: home.okg_dir(),
                index_id: protected_index_id(home.path()),
                protected: true,
            };
            Own { store, log }
        })
        .collect();
    tokio::spawn(async move {
        match search_rpc::search_socket() {
            Ok(socket) => run(&socket, owns, POLL).await,
            Err(e) => tracing::warn!("document indexes not checked: {e:#}"),
        }
    });
}

/// Report every index in memory, then correct and fill those that need it.
///
/// What: an index whose check failed is left to the next start. A parked one
/// is reported only if it is loaded for a correction.
/// Test: `a_start_corrects_the_smallest_folder_first_one_at_a_time`.
pub(super) async fn run(socket: &Path, owns: Vec<Own>, every: Duration) {
    let mut answered = Vec::new();
    for own in owns {
        let seen = log::scope(Arc::clone(&own.log), observe(socket, &own.store)).await;
        if seen {
            answered.push(own);
        }
    }
    // #13766: the only place a start corrects and rebuilds anything.
    repair::correct_all(socket, answered, every).await;
}

/// Log what is wrong with one index, changing nothing; whether search answered.
async fn observe(socket: &Path, store: &ProtectedStore) -> bool {
    let seen = match super::registered(socket, store).await {
        // #13766: `correct_all` decides whether it has to be loaded.
        Ok(Registration::Parked) => return true,
        Ok(Registration::Loaded) => super::verdict(socket, store).await,
        Ok(Registration::Absent) => Ok(load::unlisted(socket, store).await),
        Err(e) => Err(e),
    };
    report(store, &seen);
    seen.is_ok()
}

/// Log `result` unless the index is healthy.
pub(super) fn report(store: &ProtectedStore, result: &anyhow::Result<Value>) {
    if let Some(problem) = problem(result) {
        tracing::warn!(index_id = %store.index_id, "document index: {problem}");
    }
}

/// What a start has to log about `result`; `None` for a healthy index.
/// Test: `a_start_logs_every_result_but_a_healthy_one`.
pub(super) fn problem(result: &anyhow::Result<Value>) -> Option<String> {
    match result {
        Ok(status) if status["connected"] == json!(true) => None,
        Ok(status) => {
            let reason = status["reason"].as_str().unwrap_or("not connected");
            Some(reason.to_owned())
        }
        Err(e) => Some(format!("not checked, next try at the next start: {e:#}")),
    }
}
