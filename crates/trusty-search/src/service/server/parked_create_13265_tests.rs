//! #13265: `POST /indexes` on an id that is registered but not resident.
//!
//! Why: the create checked only the live registry. For a cold-parked id, or
//! one whose restore was in flight, it built a second indexer that raced the
//! lazy load for the single redb open, and the refusal it then gave blamed an
//! embed pass or a delete.
//! What: every test drives the real create core against committed temp git
//! repos, with the fixtures of `tests_8499` and `registration_8499_tests`.
//! Test: this module. Run with `cargo test -p trusty-search parked_create_13265`.

use super::registration_8499_tests::post_create;
use super::tests_8499::{clean_repo, create_req, mock_state, unregister};
use super::tests_components::IsolatedDataDir;
use crate::core::corpus::CorpusStore;
use crate::core::registry::IndexId;
use crate::service::persistence::PersistedIndex;
use axum::http::StatusCode;

/// #13265 AC2: a create on a cold-parked id at the same root answers
/// `created: false` and opens no second indexer.
///
/// Why: pre-fix the create built a second indexer whose corpus open lost to
/// the holder of the file, and answered `503 index_corpus_unavailable`.
/// What: creates, parks the index as the residency sweep does, then holds its
/// corpus as an in-flight lazy load would. The second create answers `200`
/// with `created: false` and `parked: true`, registers nothing, and leaves the
/// cold entry in place.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn create_on_a_parked_id_answers_created_false_and_opens_no_second_indexer() {
    let _data = IsolatedDataDir::new();
    let state = mock_state().await;
    let (_dir, root) = clean_repo("parked-13265-", None);
    const ID: &str = "parked-13265";
    let id = IndexId::new(ID);

    let (status, body) = post_create(&state, ID, &root, true).await;
    assert_eq!(status, StatusCode::OK, "create: {body}");
    let redb_path = state
        .registry
        .get(&id)
        .expect("registered")
        .indexer
        .read()
        .await
        .corpus_store()
        .expect("a durable corpus")
        .path()
        .to_path_buf();
    let entry = crate::service::persistence::find_index_registry_entry(ID)
        .expect("read indexes.toml")
        .expect("persisted");
    let parked = crate::service::lazy_loader::cold_park_index(
        &id,
        &state.registry,
        &state.cold_store,
        entry,
        || false,
    )
    .await;
    assert!(parked, "parked");
    state.watcher_manager.stop_for_index(&id).await;
    // The lazy load's open, standing in for a restore in flight.
    let held = CorpusStore::open(&redb_path).expect("the park leaves the corpus closed");

    let (status, body) = post_create(&state, ID, &root, true).await;
    assert_eq!(status, StatusCode::OK, "#13265: {body}");
    assert_eq!(body["created"], false, "{body}");
    assert_eq!(body["reason"], "already exists", "{body}");
    assert_eq!(body["parked"], true, "{body}");
    assert!(state.registry.get(&id).is_none(), "no second indexer");
    assert!(
        state.cold_store.contains(&id),
        "the cold entry stays for the lazy load"
    );
    drop(held);
}

/// #13265: a restore in flight with no cold entry, as during warm boot, has
/// no root to compare and may still fail, so the create answers the retryable
/// `503 index_loading` and opens nothing.
///
/// Why: pre-fix the create registered a second handle beside the restore;
/// `05e15b7f77` answered `created: false` for an id that might never exist.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn create_while_a_restore_is_in_flight_answers_retryable_loading() {
    let _data = IsolatedDataDir::new();
    let state = mock_state().await;
    let (_dir, root) = clean_repo("inflight-13265-", None);
    const ID: &str = "inflight-13265";
    let id = IndexId::new(ID);
    let guard = state.cold_store.begin_restore(&id).expect("claim");

    let (status, body) = post_create(&state, ID, &root, true).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "#13265: {body}");
    assert_eq!(body["error"], "index_loading", "{body}");
    assert_eq!(body["retryable"], true, "{body}");
    // #14256: no cold entry, so no park reason applies.
    let message = body["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("cannot answer yet: a load of it is already running. Retry after"),
        "{message}"
    );
    assert!(state.registry.get(&id).is_none(), "nothing registered");
    drop(guard);
}

/// #13265: a create at a root other than the one a warm-boot restore is
/// loading never answers `created: false`.
///
/// Why: with no cold entry the roots cannot be compared; `05e15b7f77`
/// answered `created: false` echoing the request's root.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn create_at_another_root_while_a_restore_is_in_flight_never_answers_created_false() {
    let _data = IsolatedDataDir::new();
    let state = mock_state().await;
    let (_dir, other_root) = clean_repo("inflight-other-13265-", None);
    const ID: &str = "inflight-other-13265";
    let id = IndexId::new(ID);
    // The warm-boot restore of `ID` at some other tree holds the mark.
    let guard = state.cold_store.begin_restore(&id).expect("claim");

    let (status, body) = post_create(&state, ID, &other_root, true).await;
    assert_ne!(body["created"], false, "#13265: {status}: {body}");
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["retryable"], true, "{body}");
    assert!(state.registry.get(&id).is_none(), "nothing registered");
    drop(guard);
}

/// #13265: a create carrying an option the live answer would check (here
/// `extra_extensions`) on a parked id is refused retryably, never answered
/// `created: false` with the option dropped.
///
/// Why: `05e15b7f77` skipped every check `registered_answer` runs for a live
/// handle, so the option vanished without a signal.
/// What: parks an index, then creates with `extra_extensions`; asserts
/// `503 index_not_resident` with `retryable` and `restore_via`, nothing
/// registered, and the cold entry kept.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn create_with_an_option_on_a_parked_id_is_refused_retryably_not_dropped() {
    let _data = IsolatedDataDir::new();
    let state = mock_state().await;
    let (_dir, root) = clean_repo("options-13265-", None);
    const ID: &str = "options-13265";
    let id = IndexId::new(ID);
    let (status, body) = post_create(&state, ID, &root, true).await;
    assert_eq!(status, StatusCode::OK, "create: {body}");
    let entry = crate::service::persistence::find_index_registry_entry(ID)
        .expect("read indexes.toml")
        .expect("persisted");
    let parked = crate::service::lazy_loader::cold_park_index(
        &id,
        &state.registry,
        &state.cold_store,
        entry,
        || false,
    )
    .await;
    assert!(parked, "parked");
    state.watcher_manager.stop_for_index(&id).await;

    let mut req = create_req(ID, root.clone());
    req.lexical_only = Some(true);
    req.extra_extensions = Some(vec!["sql".to_string()]);
    let (status, body) = super::test_support::create_answer(&state, req).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "#13265: {body}");
    assert_eq!(body["error"], "index_not_resident", "{body}");
    assert_eq!(body["retryable"], true, "{body}");
    assert!(body["restore_via"].is_string(), "{body}");
    assert!(state.registry.get(&id).is_none(), "no second indexer");
    assert!(state.cold_store.contains(&id), "the cold entry stays");
}

/// #13265: a cold entry at a different root keeps the #3993 reap path.
///
/// Why: re-creating an index whose tree moved is how it gets recreated at
/// all; a parked answer for any cold entry would block that.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn create_over_a_cold_entry_at_another_root_still_reaps_it() {
    let _data = IsolatedDataDir::new();
    let state = mock_state().await;
    let (_old_dir, old_root) = clean_repo("moved-old-13265-", None);
    let (_new_dir, new_root) = clean_repo("moved-new-13265-", None);
    const ID: &str = "moved-13265";
    let id = IndexId::new(ID);
    state
        .cold_store
        .register_cold_entries(vec![PersistedIndex::new(ID, old_root)]);

    let (status, body) = post_create(&state, ID, &new_root, true).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["created"], true, "{body}");
    assert!(!state.cold_store.contains(&id), "the stale entry is reaped");
    unregister(&state, ID).await;
}

/// #13265: a failed cold entry keeps today's behavior; re-create is its remedy.
///
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn create_over_a_failed_cold_entry_still_registers() {
    let _data = IsolatedDataDir::new();
    let state = mock_state().await;
    let (_dir, root) = clean_repo("failed-13265-", None);
    const ID: &str = "failed-13265";
    let id = IndexId::new(ID);
    state
        .cold_store
        .register_cold_entries(vec![PersistedIndex::new(ID, root.clone())]);
    state.cold_store.mark_failed(&id);

    let (status, body) = post_create(&state, ID, &root, true).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["created"], true, "{body}");
    assert!(state.registry.get(&id).is_some(), "registered");
    unregister(&state, ID).await;
}

/// #13265 AC3: when a lazy load is in flight, the corpus-open refusal names
/// it as the holder.
///
/// Why: the refusal always blamed an earlier registration, a background embed
/// pass, or a delete, which sent the operator after the wrong holder.
/// What: a cold entry at another root with its restore in flight, and the new
/// registration's store held open. The create falls through to the build, the
/// open is refused, and the `503` message names the lazy load. `error`,
/// `retryable` and `failure_kind` keep their values.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn corpus_open_refusal_names_an_in_flight_lazy_load_as_the_holder() {
    let _data = IsolatedDataDir::new();
    let state = mock_state().await;
    let (_old_dir, old_root) = clean_repo("holder-old-13265-", None);
    let (_new_dir, new_root) = clean_repo("holder-new-13265-", None);
    const ID: &str = "holder-13265";
    let id = IndexId::new(ID);
    state
        .cold_store
        .register_cold_entries(vec![PersistedIndex::new(ID, old_root)]);
    let guard = state.cold_store.begin_restore(&id).expect("claim");
    // The data-dir store a new registration of `ID` resolves to.
    let redb = crate::service::persistence::corpus_redb_path_for_entry(&PersistedIndex::new(
        ID,
        new_root.clone(),
    ))
    .expect("corpus path");
    std::fs::create_dir_all(redb.parent().expect("corpus dir")).expect("create corpus dir");
    let held = CorpusStore::open(&redb).expect("hold the corpus");

    let (status, body) = post_create(&state, ID, &new_root, true).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["error"], "index_corpus_unavailable", "{body}");
    assert_eq!(body["retryable"], true, "{body}");
    assert_eq!(body["failure_kind"], "contention", "{body}");
    let message = body["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("lazy load"),
        "#13265: the refusal must name the in-flight lazy load: {body}"
    );
    assert!(
        !message.contains("background embed pass"),
        "#13265: the refusal must not blame an embed pass: {body}"
    );
    assert!(state.registry.get(&id).is_none(), "nothing registered");
    drop(held);
    drop(guard);
}
