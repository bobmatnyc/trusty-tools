//! What a daemon start does about the document indexes (#13766).
//!
//! Why: an older `ta` left `include_paths: ["notes"]` on its indexes, and an
//! index that holds none of its documents said nothing.
//! What: [`spawn`] is called once per process, by the ask daemon for its own
//! instance and by the Runner for all of its instances. Each index in turn has
//! the legacy list cleared and is logged unless healthy. A start asks for no
//! reindex; the owner rebuilds each index by command.
//! Test: `start_clears_the_legacy_include_paths_and_a_second_start_is_quiet`.

use super::load::Registration;
use super::repair;
use crate::assistants::AssistantHome;
use crate::knowledge::{ProtectedStore, protected_index_id};
use crate::runner::log::{self, InstanceLog};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use trusty_common::search_rpc;

/// How long a start waits between the queries that load a parked index, and
/// between two tries of a correction that search refuses during a walk.
const POLL: Duration = Duration::from_secs(5);

/// One instance's own index and the log its lines go to.
pub(super) struct Own {
    pub(super) store: ProtectedStore,
    pub(super) log: Arc<InstanceLog>,
}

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

/// Clear the legacy list and report each index, one at a time.
///
/// What: a parked index is loaded only when it may carry the legacy list, and
/// is otherwise left out of the report. A failed check is left to the next
/// start.
/// Test: `a_start_loads_and_corrects_a_parked_legacy_index`,
/// `a_parked_index_that_needs_nothing_is_not_loaded`.
pub(super) async fn run(socket: &Path, owns: Vec<Own>, every: Duration) {
    for own in owns {
        let store = &own.store;
        log::scope(Arc::clone(&own.log), async {
            if let Some(result) = check(socket, store, every).await {
                report(store, &result);
            }
        })
        .await;
    }
}

/// [`repair::check_at_start`], unless the index is parked with nothing to clear.
async fn check(
    socket: &Path,
    store: &ProtectedStore,
    every: Duration,
) -> Option<anyhow::Result<Value>> {
    if let Ok(Registration::Parked) = super::registered(socket, store).await
        && !repair::parked_is_stale(socket, store).await
    {
        return None;
    }
    Some(repair::check_at_start(socket, store, every).await)
}

/// Log `result` unless the index is healthy.
pub(super) fn report(store: &ProtectedStore, result: &anyhow::Result<Value>) {
    if let Some(problem) = problem(result) {
        tracing::warn!(index_id = %store.index_id, "document index: {problem}");
    }
}

/// What a start has to log about `result`; `None` for a healthy index.
/// Test: `a_start_logs_every_result_but_a_healthy_one`,
/// `a_conflict_past_the_bound_is_reported_as_refused`.
pub(super) fn problem(result: &anyhow::Result<Value>) -> Option<String> {
    match result {
        Ok(status) if status["connected"] == json!(true) => None,
        Ok(status) => {
            let reason = status["reason"].as_str().unwrap_or("not connected");
            Some(reason.to_owned())
        }
        Err(e) if e.is::<repair::Refused>() => Some(format!(
            "the correction was refused, next try at the next start: {e:#}"
        )),
        Err(e) => Some(format!("not checked, next try at the next start: {e:#}")),
    }
}
