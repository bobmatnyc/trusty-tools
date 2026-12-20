//! An own index that trusty-search holds on disk only (#13766).
//!
//! Why: search parks an index nobody used for 24 h. It then lists it under
//! `parked` (#8727) and refuses its status, config and reindex; only a query
//! loads it (#13620).
//! What: [`Registration`] tells the states apart, [`load`] brings one index
//! into memory, and [`recorded`] reads its `include_paths` without that.
//! Test: `super::repair_tests`.

use super::{index_status, matches};
use crate::knowledge::ProtectedStore;
use serde_json::{Value, json};
use std::path::Path;
use std::time::Duration;
use trusty_common::search_rpc::{self, SearchRpcError};
use trusty_search::service::{persistence, rpc::error, rpc::queries};

/// How long one loading query may take. The daemon answers it after 30 s at
/// the latest, with `index_loading` while the load still runs.
const CALL: Duration = Duration::from_secs(35);

/// Loading queries a daemon start sends before it leaves the index to the
/// next start.
pub(super) const TRIES: u32 = 12;

/// How trusty-search holds the own index.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Registration {
    Absent,
    Parked,
    Loaded,
}

/// Work that may still run, and search no longer says whether it does.
#[derive(Debug, thiserror::Error)]
#[error("search did not say that its work on the index ended: {0:#}")]
pub(super) struct Unseen(pub(super) anyhow::Error);

/// Load the parked own index, whose root the caller has checked.
///
/// What: one lexical query, which needs no embedding, then a status read: the
/// index is loaded when that answers. A refusal that names no later time is
/// returned as it is; an index still not loaded after `tries` is [`Unseen`],
/// since the daemon goes on with a load its caller stopped waiting for.
/// Test: `a_start_loads_and_corrects_a_parked_legacy_index`,
/// `a_bind_loads_and_corrects_a_parked_legacy_index`,
/// `a_load_that_fails_or_is_too_slow_is_retried_at_the_next_start`.
pub(super) async fn load(
    socket: &Path,
    store: &ProtectedStore,
    tries: u32,
    every: Duration,
) -> anyhow::Result<()> {
    let body = json!({"text":"index","top_k":1,"expand_graph":false,"stage":"lexical"});
    let params = json!({"index_id":store.index_id,"body":body});
    let mut tried = 1;
    loop {
        let query = queries::METHOD_QUERY;
        let answer = search_rpc::call_at(socket, query, params.clone(), CALL).await;
        let error = match index_status(socket, store).await {
            Ok(status) => {
                anyhow::ensure!(
                    matches(&store.root, &status),
                    "Search loaded the protected index with another root; no changes were made"
                );
                return Ok(());
            }
            Err(status) => answer.err().unwrap_or(status),
        };
        if final_refusal(&error) {
            return Err(error.context("search could not load the index"));
        }
        if tried >= tries {
            return Err(Unseen(error).into());
        }
        tried += 1;
        tokio::time::sleep(every).await;
    }
}

/// Whether the daemon refused for a reason that waiting does not change.
fn final_refusal(failure: &anyhow::Error) -> bool {
    failure.downcast_ref::<SearchRpcError>().is_some_and(|e| {
        ![error::CODE_UNAVAILABLE, error::CODE_DEADLINE_EXCEEDED].contains(&e.code)
    })
}

/// The own index's `include_paths` from trusty-search's registry file, in the
/// shape of a config reply; `None` when the file does not show them.
///
/// Why: search answers no config for a parked index, and loading each one at
/// every start would keep all of them in memory.
/// What: reads the `indexes.toml` in the socket's own folder, where the
/// daemon keeps both; it never writes there. The row must have the own root.
/// Test: `a_parked_index_that_needs_nothing_is_not_loaded`.
pub(super) async fn recorded(socket: &Path, store: &ProtectedStore) -> Option<Value> {
    let file = socket.with_file_name("indexes.toml");
    let read = move || persistence::load_index_registry_at(&file).ok();
    let rows = tokio::task::spawn_blocking(read).await.ok()??;
    let row = rows.into_iter().find(|row| row.id == store.index_id)?;
    matches(&store.root, &json!({"root_path":row.root_path}))
        .then(|| json!({"include_paths":row.include_paths}))
}

/// The status of a parked own index, which a read does not load.
/// Test: `a_status_read_of_a_parked_index_does_not_load_it`.
pub(super) fn parked(store: &ProtectedStore) -> Value {
    json!({"connected":false,"index_id":store.index_id,"reason":"The protected index is registered but not in memory; the next document search loads it"})
}

/// The status of an own index that search lists nowhere.
///
/// What: an index search failed to load is missing from its lists too, and
/// only its status tells the two apart.
/// Test: `an_index_search_could_not_restore_is_not_called_unregistered`.
pub(super) async fn unlisted(socket: &Path, store: &ProtectedStore) -> Value {
    let reason = match index_status(socket, store).await {
        Err(e)
            if !e
                .downcast_ref::<SearchRpcError>()
                .is_some_and(SearchRpcError::is_not_found) =>
        {
            format!("Search cannot serve the protected index: {e:#}")
        }
        _ => "Protected OKG has not been registered with trusty-search".to_owned(),
    };
    json!({"connected":false,"index_id":store.index_id,"reason":reason})
}
