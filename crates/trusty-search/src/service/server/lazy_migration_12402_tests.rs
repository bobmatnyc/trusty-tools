//! #12402 — a cold-parked index that a request loads runs its schema chain.
//!
//! Why: the boot-time chain (`spawn_index_migrations`) walks only the indexes
//! resident when it runs. An index the warm-boot age gate or the residency cap
//! parked cold was loaded later by a request and served at its stored schema,
//! with `migration_error` and `migration_waiting` both `null`; M006 never ran.
//! What: parks a colocated index at an unstamped (version 0) corpus, loads it
//! through the real request resolver, and asserts that the chain either
//! brings the stored version to `CURRENT_SCHEMA_VERSION` or is reported in the
//! status body as a fault or a wait.
//! Test: `a_lazily_loaded_cold_index_runs_its_schema_chain`.

use std::sync::Arc;
use std::time::Duration;

use super::index_resolve::resolve_or_load_index;
use super::state::SearchAppState;
use crate::core::migration::CURRENT_SCHEMA_VERSION;
use crate::core::registry::{IndexId, IndexRegistry};
use crate::core::Embedder;
use crate::service::persistence::PersistedIndex;

/// A daemon state with a mock embedder installed, as a lazy load needs one.
async fn mock_state() -> Arc<SearchAppState> {
    let state = SearchAppState::new(IndexRegistry::new());
    let embedder: Arc<dyn Embedder> = Arc::new(crate::core::embed::MockEmbedder::new(8));
    state.install_embedder(embedder).await;
    Arc::new(state)
}

/// A request that lazy-loads a cold index starts its schema chain.
///
/// Why (#12402): before the fix the chain ran only at boot, so the loaded
/// index stays at schema 0 with no fault and no wait, and the poll below
/// reaches its deadline.
/// What: registers a cold entry, resolves it the way a search does, then polls
/// the stored schema version and the status body until the chain has
/// finished, failed or queued.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::parallel]
async fn a_lazily_loaded_cold_index_runs_its_schema_chain() {
    let state = mock_state().await;
    let (_dir, root) = super::test_support::allowlisted_index_root("ts-12402-lazy-");
    let name = "lazy-migrate-12402";
    let id = IndexId::new(name.to_string());
    let mut entry = PersistedIndex::new(name.to_string(), root);
    entry.colocated = true;
    state.cold_store.register_cold_entries(vec![entry]);
    assert!(
        state.registry.get(&id).is_none(),
        "the fixture index must start cold"
    );

    let handle = resolve_or_load_index(&state, &id)
        .await
        .unwrap_or_else(|(status, body)| panic!("the lazy load must resolve: {status} {}", body.0));

    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        let version = handle
            .read_schema_version()
            .await
            .expect("the schema version must be readable");
        let body = super::index_status_report(&state, name)
            .await
            .unwrap_or_else(|(status, body)| panic!("status must answer: {status} {body}"));
        let chain_finished = version >= CURRENT_SCHEMA_VERSION;
        let chain_reported =
            !body["migration_error"].is_null() || !body["migration_waiting"].is_null();
        if chain_finished || chain_reported {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "#12402: a lazily loaded index sits at schema {} (current {}) with \
             no migration_error and no migration_waiting — its schema chain \
             never started: {}",
            version,
            CURRENT_SCHEMA_VERSION,
            body
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}
