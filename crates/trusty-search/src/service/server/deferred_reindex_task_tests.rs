//! #14185 — the promise a refused change carries, and the task that keeps it.
//!
//! Why: `deferred_reindex_tests` proves the behaviour end to end; the refusal
//! arms, the bounds and the ends of the task need tests of their own.
//! Test: this file.

use std::sync::Arc;
use std::time::Duration;

use super::deferred_reindex::{attempt, can_retry, run, Backoff, Ended, Step};
use super::deferred_reindex_tests::{cold_index, warm_booting, Fixture};
use super::state::SearchAppState;
use crate::core::registry::{IndexId, IndexRegistry};
use crate::service::colocated_storage::COLOCATED_DIR_NAME;
use crate::service::persistence::PersistedIndex;
use crate::service::rpc::writes;

/// The promise a refused `method` carries.
async fn promise(fx: &Fixture, method: &str, body: serde_json::Value) -> serde_json::Value {
    fx.loading_refusal(method, body).await["reindex_deferred"].clone()
}

/// Whether no task owes `id` a reindex.
fn nothing_owed(state: &Arc<SearchAppState>, id: &IndexId) -> bool {
    state.cold_store.begin_deferred_reindex(id).is_some()
}

/// Why: only a load that ends can apply the change; every other refusal keeps
/// its own body and starts no task.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn only_index_loading_owes_a_reindex_14185() {
    let fx = cold_index("other-refusal-14185").await;
    let id = IndexId::new("other-refusal-14185");
    fx.state.cold_store.purge(&id);
    let body = serde_json::json!({ "path": "src/keep.rs" });
    let answer = fx.call(writes::METHOD_INDEX_FILE_REMOVE, body).await;
    let data = answer.error.expect("no such index is live").data;
    assert!(
        data.is_none_or(|d| d.get("reindex_deferred").is_none()),
        "only `index_loading` carries a promise"
    );
    assert!(nothing_owed(&fx.state, &id));
}

/// Why: a burst of refused writes must not pile up tasks.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_second_refusal_starts_no_second_task_14185() {
    let (fx, _load) = warm_booting("burst-14185").await;
    for _ in 0..2 {
        let body = serde_json::json!({ "path": "src/gone.rs" });
        let promised = promise(&fx, writes::METHOD_INDEX_FILE_REMOVE, body).await;
        assert_eq!(promised, true);
        assert!(!nothing_owed(&fx.state, &IndexId::new("burst-14185")));
    }
}

/// Why: a serve-only index refuses every reindex, so promising one would be a
/// failure reported as a success.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_serve_only_index_is_promised_no_reindex_14185() {
    let (fx, _load) = warm_booting("serve-only-14185").await;
    let row = PersistedIndex {
        serve_only: true,
        ..fx.entry.clone()
    };
    let registry = fx.data.path().join("indexes.toml");
    crate::service::persistence::save_index_registry_at(&registry, &[row]).expect("registry");
    let body = serde_json::json!({ "path": "src/gone.rs" });
    let data = fx
        .loading_refusal(writes::METHOD_INDEX_FILE_REMOVE, body)
        .await;
    assert_eq!(data["reindex_deferred"], false, "{data}");
    assert_eq!(data["reason"], "serve_only", "{data}");
    assert!(nothing_owed(&fx.state, &IndexId::new("serve-only-14185")));
}

/// Why: a dry run changes nothing, so its refusal owes nothing.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_refused_batch_removal_owes_a_reindex_and_its_dry_run_does_not_14185() {
    let (fx, _load) = warm_booting("batch-remove-14185").await;
    let id = IndexId::new("batch-remove-14185");
    for (dry_run, want) in [(true, serde_json::Value::Null), (false, true.into())] {
        let req = serde_json::from_value(serde_json::json!({
            "path_prefix": "gone", "dry_run": dry_run,
        }))
        .expect("RemoveFilesRequest");
        let (_, body) = super::remove_files::remove_files_report(&fx.state, &id.0, req)
            .await
            .expect_err("the index is loading");
        assert_eq!(body["error"], "index_loading", "{body}");
        assert_eq!(body["reindex_deferred"], want, "dry_run={dry_run}: {body}");
    }
}

/// Why: a loaded index refuses such a path, so no reindex brings the change in.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_path_outside_the_index_is_not_promised_14185() {
    let (fx, _load) = warm_booting("outside-14185").await;
    for (method, body) in [
        (
            writes::METHOD_INDEX_FILE_REMOVE,
            serde_json::json!({ "path": "../x.rs" }),
        ),
        (
            writes::METHOD_INDEX_FILES_REMOVE,
            serde_json::json!({ "paths": ["src/gone.rs", "../x.rs"] }),
        ),
        (
            writes::METHOD_INDEX_FILES_REMOVE,
            serde_json::json!({ "path_prefix": "@root1" }),
        ),
        (
            writes::METHOD_INDEX_FILE_PUT,
            serde_json::json!({ "path": "../x.rs", "content": "" }),
        ),
    ] {
        assert_eq!(promise(&fx, method, body).await, false, "{method}");
    }
}

/// Why: with the root away (an unmounted volume) every file looks deleted, and
/// it is back when the index loads.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_removal_is_not_promised_while_the_root_is_away_14185() {
    let (fx, _load) = warm_booting("root-away-14185").await;
    let row = PersistedIndex {
        root_path: fx.root.join("unmounted"),
        ..fx.entry.clone()
    };
    let registry = fx.data.path().join("indexes.toml");
    crate::service::persistence::save_index_registry_at(&registry, &[row]).expect("registry");
    let body = serde_json::json!({ "path": "src/gone.rs" });
    let promised = promise(&fx, writes::METHOD_INDEX_FILE_REMOVE, body).await;
    assert_eq!(promised, false);
}

/// Why: an empty root may be an unmounted volume, so the reindex after the load
/// keeps its files (#14432); a promised removal would leave them searchable.
/// What: an additional root, then the primary one, holds nothing but the
/// entries the deletion proof does not count. No removal under it is promised,
/// by key, by absolute path or by prefix, and the caller is told to repeat it.
/// The same removal is promised while its root holds a file.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_removal_is_not_promised_while_its_root_is_empty_14185() {
    let (fx, _load) = warm_booting("root-empty-14185").await;
    let extra = fx.data.path().join("extra");
    std::fs::create_dir(&extra).expect("extra root");
    let row = PersistedIndex {
        additional_roots: vec![extra.clone()],
        ..fx.entry.clone()
    };
    let registry = fx.data.path().join("indexes.toml");
    crate::service::persistence::save_index_registry_at(&registry, &[row]).expect("registry");
    let file = writes::METHOD_INDEX_FILE_REMOVE;
    let files = writes::METHOD_INDEX_FILES_REMOVE;
    let refused = async |method: &str, body: serde_json::Value| {
        let data = fx.loading_refusal(method, body.clone()).await;
        assert_eq!(data["reindex_deferred"], false, "{body}: {data}");
        let message = data["message"].as_str().unwrap_or_default();
        assert!(message.contains("must be repeated"), "{body}: {data}");
    };

    let in_extra = serde_json::json!({ "path": "@root1/gone.rs" });
    refused(file, in_extra.clone()).await;
    refused(file, serde_json::json!({ "path": extra.join("gone.rs") })).await;
    let both = serde_json::json!({ "paths": ["src/gone.rs", "@root1/gone.rs"] });
    refused(files, both).await;
    std::fs::write(extra.join("other.rs"), "fn other() {}\n").expect("other.rs");
    assert_eq!(promise(&fx, file, in_extra).await, true);

    let in_primary = serde_json::json!({ "path": "src/gone.rs" });
    assert_eq!(promise(&fx, file, in_primary.clone()).await, true);
    std::fs::remove_dir_all(fx.root.join("src")).expect("empty the root");
    std::fs::write(fx.root.join(".DS_Store"), "").expect(".DS_Store");
    std::fs::create_dir_all(fx.root.join(COLOCATED_DIR_NAME)).expect("index folder");
    refused(file, in_primary).await;
    refused(files, serde_json::json!({ "path_prefix": "src" })).await;
}

/// Why: a loaded index takes writes at once, whatever else is still owed.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::parallel]
async fn a_write_on_a_loaded_index_is_taken_while_a_reindex_is_owed_14185() {
    let fx = cold_index("owed-write-14185").await;
    let id = IndexId::new("owed-write-14185");
    let _owed = fx
        .state
        .cold_store
        .begin_deferred_reindex(&id)
        .expect("free");
    let put = serde_json::json!({ "path": "src/new.rs", "content": "fn new() {}\n" });
    let remove = serde_json::json!({ "path": "src/new.rs" });
    for (method, body) in [
        (writes::METHOD_INDEX_FILE_PUT, put),
        (writes::METHOD_INDEX_FILE_REMOVE, remove),
    ] {
        let answer = fx.call(method, body).await;
        assert!(answer.error.is_none(), "{method}: {:?}", answer.error);
    }
}

/// Why: a reindex owed to an index that no longer exists is refused, not done.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn an_unknown_index_refuses_the_owed_reindex_14185() {
    let state = Arc::new(SearchAppState::new(IndexRegistry::new()));
    let id = IndexId::new("nowhere-14185");
    let owed = state.cold_store.begin_deferred_reindex(&id).expect("free");
    let ended = run(Arc::downgrade(&state), id.clone(), owed, NO_WAIT).await;
    assert_eq!(ended, Ended::Refused);
    assert!(nothing_owed(&state, &id));
}

/// Why: a load in flight is waited for; an id that exists nowhere is not.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn an_owed_reindex_waits_for_the_load_and_stops_on_an_unknown_index_14185() {
    let fx = cold_index("steps-14185").await;
    let id = IndexId::new("steps-loading-14185");
    let load = fx.state.cold_store.begin_restore(&id).expect("free");
    let mut owed = fx.state.cold_store.begin_deferred_reindex(&id);
    let step = attempt(&fx.state, &id, &mut owed).await;
    assert!(matches!(step, Step::Retry(_)), "{step:?}");
    assert!(owed.is_some(), "still owed while loading");

    drop(load);
    let step = attempt(&fx.state, &id, &mut owed).await;
    assert!(matches!(step, Step::Stop(_)), "{step:?}");
}

/// Why: a running reindex may have passed the changed file already, so its
/// refusal must not end the task.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::parallel]
async fn an_owed_reindex_waits_for_a_running_one_14185() {
    let fx = cold_index("running-14185").await;
    let id = IndexId::new("running-14185");
    let running =
        crate::service::reindex::try_claim_reindex(&id, "test", false).expect("free claim");
    let mut owed = fx.state.cold_store.begin_deferred_reindex(&id);
    let step = attempt(&fx.state, &id, &mut owed).await;
    assert!(matches!(step, Step::Retry(_)), "{step:?}");
    assert!(owed.is_some(), "taken back for the retry");

    drop(running);
    let step = attempt(&fx.state, &id, &mut owed).await;
    assert!(matches!(step, Step::Done), "{step:?}");
    assert!(owed.is_none(), "released");
}

/// Why: a task that can never finish must end. No embedder is installed, so
/// every attempt is refused as retryable.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn an_owed_reindex_gives_up_at_its_bound_14185() {
    let state = Arc::new(SearchAppState::new(IndexRegistry::new()));
    let id = IndexId::new("bound-14185");
    let entry = PersistedIndex::new("bound-14185", "/srv/bound-14185");
    state.cold_store.register_cold_entries(vec![entry]);
    let owed = state.cold_store.begin_deferred_reindex(&id).expect("free");
    let ended = run(Arc::downgrade(&state), id.clone(), owed, NO_WAIT).await;
    assert_eq!(ended, Ended::GaveUp);
    assert!(nothing_owed(&state, &id), "the claim ends with the task");
}

/// Why: the task must not keep the daemon's state alive.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn an_owed_reindex_ends_with_the_daemon_14185() {
    let state = Arc::new(SearchAppState::new(IndexRegistry::new()));
    let id = IndexId::new("gone-14185");
    let owed = state.cold_store.begin_deferred_reindex(&id).expect("free");
    let weak = Arc::downgrade(&state);
    drop(state);
    assert_eq!(run(weak, id, owed, NO_WAIT).await, Ended::DaemonGone);
}

const NO_WAIT: Backoff = Backoff {
    first: Duration::ZERO,
    max: Duration::ZERO,
    give_up_after: Duration::ZERO,
};

/// Why: an absent `retryable` is not a promise that waiting helps; the reindex
/// cooldown is the one refusal that omits it.
/// Test: this test.
#[test]
#[serial_test::parallel]
fn only_a_retryable_refusal_is_retried_14185() {
    use axum::http::StatusCode;
    let yes = serde_json::json!({ "retryable": true });
    let no = serde_json::json!({ "retryable": false });
    let absent = serde_json::json!({ "error": "x" });
    assert!(can_retry(StatusCode::CONFLICT, &yes));
    assert!(can_retry(StatusCode::TOO_MANY_REQUESTS, &absent));
    assert!(!can_retry(StatusCode::FORBIDDEN, &no));
    assert!(!can_retry(StatusCode::NOT_FOUND, &absent));
}
