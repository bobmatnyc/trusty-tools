//! Socket-versus-HTTP parity for the write surface (#6285 slice 4).
//!
//! Why: the failure this rules out is not the two transports answering a
//! question differently — it is one of them CHANGING something the other would
//! have refused, or reporting a change that did not happen. Every case here
//! drives the REAL RPC router and, for the HTTP side, the `*_report` core each
//! route wrapped (#9535: the router is going), so a socket that stopped running
//! that core fails these rather than surfacing in a consumer.
//!
//! **Every mutating method has a failure arm, and each one checks state.** The
//! repo's fail-open family is a failure branch that downgrades to success while
//! state advances: #6363's delete answered `200 removed:false` and left the
//! `indexes.toml` row; #5505's ingest answered `200` with graph totals that
//! excluded the contribution it had just persisted. So each refusal case asserts
//! the refusal AND re-reads the thing that must not have moved — the registry
//! entry, the `indexes.toml` row, the handle's root, the merged graph.
//!
//! **A refusal changes nothing, so both transports can be pointed at ONE
//! subject.** That is what makes these true parity assertions rather than two
//! independent checks: the same index, in the same state, refused twice. The
//! SUCCESS cases cannot do that — a create that succeeded is not a create any
//! more — so each drives two subjects built identically and compares the bodies
//! with the id excused, the same one-field exclusion `without_latency` was for
//! the query surface.
//!
//! Test: this file IS the test module for `super`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::http::StatusCode;
use trusty_common::uds::server::{RpcError, RpcRouter, CODE_INTERNAL_ERROR};

use crate::allowlist::{AllowlistConfig, AllowlistEntry, AllowlistPaths};
use crate::core::corpus::{CorpusOpenFailure, CorpusStore};
use crate::core::embed::{Embedder, MockEmbedder};
use crate::core::indexer::CodeIndexer;
use crate::core::registry::{IndexHandle, IndexId, IndexRegistry};
use crate::service::concurrency::ConcurrencyLimiter;
use crate::service::persistence;
use crate::service::query_timeout::QueryTimeoutConfig;
use crate::service::rpc::error::{
    CODE_CONFLICT, CODE_FORBIDDEN, CODE_NOT_FOUND, CODE_TOO_MANY_REQUESTS, CODE_UNAVAILABLE,
    CODE_UNAVAILABLE_PERMANENT,
};
use crate::service::rpc::test_support::{
    dispatch, http_body, http_refusal, params, rpc_err, rpc_ok,
};
use crate::service::rpc::writes;
use crate::service::server::{
    create_index_report, delete_index_report, graph_neighbors_report, index_file_report,
    ingest_graph_report, patch_index_config_report, reindex_report, relocate_index_report,
    remove_file_report, SearchAppState,
};

/// The vector dimensionality the mock embedder is built at.
const DIM: usize = 8;

// ---------------------------------------------------------------- fixtures ---

/// A real directory that passes the hard denylist.
///
/// Why not `tempfile::tempdir()`: `$TMPDIR` is `/var/folders` on macOS, which
/// `SENSITIVE_PATH_PREFIXES` denies outright — a root refused there would be
/// refused before the allowlist gate the write surface actually runs, so the
/// case would prove nothing about the decision under test. Same reason
/// `tests_allowlist_gate_767::safe_root` and `tests_6363::unapproved_root` build
/// theirs under `$HOME`.
fn safe_root(name: &str) -> PathBuf {
    let dir = dirs::home_dir()
        .expect("HOME required")
        .join(".trusty-search-6285-writes")
        .join(format!("{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create test root");
    std::fs::canonicalize(&dir).expect("canonicalize test root")
}

/// An allowlist over `dir` approving exactly `approved`.
fn allowlist(dir: &Path, approved: &[&Path]) -> AllowlistPaths {
    let paths = AllowlistPaths::default()
        .with_allowlist(dir.join("allowlist.toml"))
        .with_project_paths(dir.join("projects.json"));
    AllowlistConfig {
        entries: approved
            .iter()
            .map(|p| AllowlistEntry {
                path: p.to_path_buf(),
                name: None,
                exclude: Vec::new(),
                extensions: Vec::new(),
                skip_kg: false,
                allow_sensitive_path: false,
                sensitive_classes: Vec::new(),
                download_cloud_docs: None,
            })
            .collect(),
    }
    .save_to(&paths.allowlist_file())
    .expect("write allowlist");
    paths
}

/// One state, read by both the RPC router and the cores.
///
/// Why the SAME `Arc`: `writes::register` and the cores must read one registry,
/// one limiter and one cold store. Two `Arc::new` calls here would make every
/// assertion below pass against two independent daemons.
async fn served(state: SearchAppState) -> (Arc<SearchAppState>, RpcRouter) {
    let state = Arc::new(state);
    let embedder: Arc<dyn Embedder> = Arc::new(MockEmbedder::new(DIM));
    state.install_embedder(embedder).await;
    let rpc = writes::register(RpcRouter::new(), &state);
    (state, rpc)
}

/// An empty-registry state whose allowlist approves `approved`.
async fn empty_served(
    allowlist_dir: &Path,
    approved: &[&Path],
) -> (Arc<SearchAppState>, RpcRouter) {
    served(
        SearchAppState::new(IndexRegistry::new())
            .with_allowlist_paths(allowlist(allowlist_dir, approved)),
    )
    .await
}

/// Register one index backed by a real temp redb corpus.
fn index_with_corpus(
    registry: &IndexRegistry,
    id: &str,
    root: &Path,
) -> (tempfile::TempDir, Arc<CorpusStore>) {
    let dir = tempfile::tempdir().expect("tempdir");
    let corpus = Arc::new(CorpusStore::open(&dir.path().join("corpus.redb")).expect("open corpus"));
    let mut indexer = CodeIndexer::new(id, root.to_str().expect("utf8 root"));
    indexer.set_corpus_store(Arc::clone(&corpus));
    registry.register(IndexHandle::bare(
        IndexId::new(id),
        Arc::new(tokio::sync::RwLock::new(indexer)),
        root.to_path_buf(),
    ));
    (dir, corpus)
}

// ------------------------------------------------------------- transports ---

/// `POST /indexes/{id}/index-file`'s answer, from its core.
async fn put_file(
    state: &Arc<SearchAppState>,
    id: &str,
    body: serde_json::Value,
) -> Result<serde_json::Value, (StatusCode, serde_json::Value)> {
    index_file_report(state, id, params(body)).await
}

/// `POST /indexes/{id}/remove-file`'s answer, from its core.
async fn remove_file(
    state: &Arc<SearchAppState>,
    id: &str,
    body: serde_json::Value,
) -> Result<serde_json::Value, (StatusCode, serde_json::Value)> {
    remove_file_report(state, id, params(body)).await
}

// -------------------------------------------------------------- assertions ---

/// Overwrite the id-shaped fields, which name the SUBJECT rather than the answer.
///
/// Why: a create that succeeded is not a create any more, so a success case
/// cannot point both transports at one subject the way a refusal can. Each
/// success case therefore builds two subjects identically and compares the two
/// bodies with the fields that name WHICH subject blanked — the same one-field
/// exclusion `without_latency` is for the query surface, and everything else is
/// still compared byte for byte.
fn without_subject(mut body: serde_json::Value, fields: &[&str]) -> serde_json::Value {
    if let Some(obj) = body.as_object_mut() {
        for field in fields {
            if obj.contains_key(*field) {
                obj[*field] = serde_json::Value::String("<subject>".into());
            }
        }
    }
    body
}

/// Assert the socket's error frame is the HTTP refusal, rendered.
///
/// Why not tautological: this re-derives the frame from the HTTP `(status,
/// body)` pair that the OTHER transport actually produced, so it passes only
/// when both transports ran the same core and reached the same refusal. The
/// expected code is asserted separately so a mis-classification is caught
/// outright rather than agreed upon by both sides.
fn assert_same_refusal(
    http: &(StatusCode, serde_json::Value),
    over_socket: &RpcError,
    expected_code: i64,
    what: &str,
) {
    let (status, body) = http;
    let rendered = crate::service::rpc::error::rpc_error_from_http(*status, body);
    assert_eq!(
        over_socket.code, expected_code,
        "{what}: the socket must classify this refusal as {expected_code}, \
         got {} (HTTP said {status}: {body})",
        over_socket.code
    );
    assert_eq!(
        rendered.code, expected_code,
        "{what}: HTTP's {status} must project onto {expected_code}: {body}"
    );
    assert_eq!(
        over_socket.message, rendered.message,
        "{what}: the socket's message must be the HTTP body's own wording"
    );
}

/// True iff `id` still has a row in the persisted registry.
fn row_exists(id: &str) -> bool {
    persistence::load_index_registry()
        .expect("load registry")
        .iter()
        .any(|e| e.id == id)
}

fn create_body(id: &str, root: &Path) -> serde_json::Value {
    serde_json::json!({ "id": id, "root_path": root })
}

// ------------------------------------------------------------------ create ---

/// Why: `POST /indexes` is the door every index comes through — the #767
/// allowlist gate, the #2336/#3993 collision guards and the #4110 stage
/// derivation all live behind it, and a socket that registered through a second
/// implementation would bypass all three.
/// Test: this function IS the test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn create_over_the_socket_matches_the_http_body() {
    let isolated = crate::service::server::tests_components::IsolatedDataDir::new();
    let over_http_root = safe_root("create-http");
    let over_socket_root = safe_root("create-socket");
    let (state, rpc) = empty_served(isolated.path(), &[&over_http_root, &over_socket_root]).await;

    let over_http = http_body(
        create_index_report(&state, params(create_body("create-http", &over_http_root))).await,
    );
    let over_socket = rpc_ok(
        &rpc,
        writes::METHOD_INDEX_CREATE,
        create_body("create-socket", &over_socket_root),
    )
    .await;

    assert_eq!(over_socket["created"], serde_json::json!(true));
    assert_eq!(
        without_subject(over_socket, &["id"]),
        without_subject(over_http, &["id"]),
    );
    // The registration is the point, not the body: both ids are live.
    assert!(state.registry.get(&IndexId::new("create-http")).is_some());
    assert!(state.registry.get(&IndexId::new("create-socket")).is_some());
}

/// Why: #767's default-deny is the control that exists because 74 indexes
/// appeared with no operator action. A refusal that registered anyway on one
/// transport would restore exactly that, so this checks the registry as well as
/// the answer — and 403 is one of the three statuses slice 4 taught `code_for`,
/// because `internal_error` told the caller to file a bug about a root it can
/// approve.
/// Test: this function IS the test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn a_root_the_allowlist_has_not_approved_is_refused_and_registers_nothing() {
    let isolated = crate::service::server::tests_components::IsolatedDataDir::new();
    let unapproved = safe_root("create-unapproved");
    // An EMPTY allowlist: nothing is approved, so the refusal is the #767 gate
    // rather than the hard denylist a `/var/folders` root would have tripped.
    let (state, rpc) = empty_served(isolated.path(), &[]).await;
    let body = create_body("create-refused", &unapproved);

    let over_http = http_refusal(create_index_report(&state, params(body.clone())).await);
    assert_eq!(over_http.0, StatusCode::FORBIDDEN, "body: {}", over_http.1);
    let over_socket = rpc_err(&rpc, writes::METHOD_INDEX_CREATE, body).await;

    assert_same_refusal(&over_http, &over_socket, CODE_FORBIDDEN, "unapproved root");
    assert!(
        state
            .registry
            .get(&IndexId::new("create-refused"))
            .is_none(),
        "neither transport may register a root the allowlist refused"
    );
    assert!(
        !row_exists("create-refused"),
        "a refused create must not leave an indexes.toml row either"
    );
}

/// #11655: caps apply at registration. Re-registering an existing id with caps
/// it does not hold answers `size_caps_applied: false` with both cap sets, on
/// the socket and over HTTP alike; equal or absent caps leave the body as it was.
/// Test: this function IS the test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn a_re_registration_with_other_caps_reports_them_not_applied() {
    let isolated = crate::service::server::tests_components::IsolatedDataDir::new();
    let root = safe_root("caps-11655");
    let (state, rpc) = served(
        SearchAppState::new(planted_registry("caps-11655", &root))
            .with_allowlist_paths(allowlist(isolated.path(), &[&root])),
    )
    .await;
    let mut raised = create_body("caps-11655", &root);
    raised["source_file_max_bytes"] = serde_json::json!(2_097_152u64);

    let over_socket = rpc_ok(&rpc, writes::METHOD_INDEX_CREATE, raised.clone()).await;
    let over_http = http_body(create_index_report(&state, params(raised)).await);
    for body in [&over_socket, &over_http] {
        assert_eq!(body["created"], false, "{body}");
        assert_eq!(body["size_caps_applied"], false, "{body}");
        assert_eq!(
            body["registered_size_caps"]["source_file_max_bytes"], 1_048_576u64,
            "{body}"
        );
        assert_eq!(
            body["requested_size_caps"]["source_file_max_bytes"], 2_097_152u64,
            "{body}"
        );
        let message = body["message"].as_str().unwrap_or("");
        assert!(message.contains("re-index"), "{body}");
    }
    let handle = state
        .registry
        .get(&IndexId::new("caps-11655"))
        .expect("resident");
    assert_eq!(
        handle.size_caps.source, 1_048_576,
        "the registered caps stay"
    );

    let mut same = create_body("caps-11655", &root);
    same["source_file_max_bytes"] = serde_json::json!(1_048_576u64);
    for body in [create_body("caps-11655", &root), same] {
        let answer = rpc_ok(&rpc, writes::METHOD_INDEX_CREATE, body).await;
        assert_eq!(answer["created"], false, "{answer}");
        assert!(answer.get("size_caps_applied").is_none(), "{answer}");
    }
}

/// #11655: an out-of-range size cap is refused on the socket exactly as over
/// HTTP (`400 invalid_size_cap` → invalid params), and registers nothing.
/// Test: this function IS the test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn create_refuses_an_out_of_range_size_cap_over_the_socket() {
    let isolated = crate::service::server::tests_components::IsolatedDataDir::new();
    let root = safe_root("caps-bad-11655");
    let (state, rpc) = empty_served(isolated.path(), &[&root]).await;
    let mut body = create_body("caps-bad-11655", &root);
    body["office_file_max_bytes"] = serde_json::json!(0u64);

    let over_http = http_refusal(create_index_report(&state, params(body.clone())).await);
    assert_eq!(over_http.0, StatusCode::BAD_REQUEST, "{}", over_http.1);
    assert_eq!(over_http.1["error"], "invalid_size_cap", "{}", over_http.1);
    let over_socket = rpc_err(&rpc, writes::METHOD_INDEX_CREATE, body).await;
    assert_same_refusal(
        &over_http,
        &over_socket,
        trusty_common::uds::server::CODE_INVALID_PARAMS,
        "out-of-range size cap",
    );
    assert!(state
        .registry
        .get(&IndexId::new("caps-bad-11655"))
        .is_none());
    assert!(!row_exists("caps-bad-11655"));
}

// ------------------------------------------------------------------ delete ---

/// Why: #6363 — a registration the #767 gate dropped at warm boot lives ONLY in
/// `indexes.toml`, and `unregister_index` used to decide "does this exist?" from
/// the two in-memory stores alone. A live daemon accumulated 60 such rows, each
/// keeping `warm_boot_degraded` true and clearable only by hand-editing the
/// file. The socket must inherit that verdict exactly, so this drives the
/// SAME shape: empty stores, one seeded row, `?delete_data=true`.
/// Test: this function IS the test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn an_allowlist_excluded_registration_deletes_over_the_socket_too() {
    let isolated = crate::service::server::tests_components::IsolatedDataDir::new();
    let root = safe_root("delete-excluded");
    // Empty allowlist: this is exactly the state `retain_approved_entries`
    // leaves behind — a row in the file, nothing in either store.
    let (state, rpc) = empty_served(isolated.path(), &[]).await;

    let mut data_dirs = Vec::new();
    for id in ["delete-http", "delete-socket"] {
        persistence::upsert_index_registry_entry(persistence::PersistedIndex::new(id, &root))
            .expect("seed indexes.toml");
        let dir = isolated.path().join("indexes").join(id);
        std::fs::create_dir_all(&dir).expect("create index data dir");
        std::fs::write(dir.join("corpus.marker"), b"real corpus bytes").expect("write marker");
        data_dirs.push(dir);
        assert!(row_exists(id), "fixture must seed the {id} row");
    }

    let delete_data = params(serde_json::json!({ "delete_data": true }));
    let over_http = http_body(delete_index_report(&state, "delete-http", delete_data).await);
    let over_socket = rpc_ok(
        &rpc,
        writes::METHOD_INDEX_DELETE,
        serde_json::json!({ "index_id": "delete-socket", "delete_data": true }),
    )
    .await;

    assert_eq!(
        over_socket["removed"],
        serde_json::json!(true),
        "#6363: a registration-only id IS a registration — the socket must report \
         it removed, not answer a body with removed:false. Body: {over_socket}"
    );
    assert_eq!(
        without_subject(over_socket, &["id"]),
        without_subject(over_http, &["id"]),
    );
    for (id, dir) in ["delete-http", "delete-socket"].iter().zip(&data_dirs) {
        assert!(
            !row_exists(id),
            "#6363: the {id} indexes.toml row must be gone"
        );
        assert!(
            !dir.exists(),
            "#6363: `delete_data` must remove {}",
            dir.display()
        );
    }
}

/// Why: this is the fail-open shape stated outright. #6363 made a delete whose
/// durable cleanup failed answer `500 ok:false` instead of a `200` a caller
/// records as done while the row survives and comes back on the next boot. A
/// socket that swallowed the failure would hand an operator the same phantom
/// removal, so this asserts the refusal on BOTH transports and re-reads the row
/// afterwards.
/// Test: this function IS the test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn a_failed_delete_reports_the_failure_and_keeps_the_row_on_either_transport() {
    use std::os::unix::fs::PermissionsExt;

    let isolated = crate::service::server::tests_components::IsolatedDataDir::new();
    let root = safe_root("delete-failing");
    let (state, rpc) = empty_served(isolated.path(), &[]).await;
    persistence::upsert_index_registry_entry(persistence::PersistedIndex::new(
        "delete-failing",
        &root,
    ))
    .expect("seed indexes.toml");

    /// RAII: an assertion below panics on failure, and an unwind must not leave
    /// a read-only directory for `TempDir::drop` to fail on.
    struct ReadOnlyDir(PathBuf);
    impl Drop for ReadOnlyDir {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
        }
    }
    // Declared AFTER `isolated`, so it drops FIRST and the tempdir is writable
    // again by the time `TempDir::drop` removes it.
    let _restore = ReadOnlyDir(isolated.path().to_path_buf());
    std::fs::set_permissions(isolated.path(), std::fs::Permissions::from_mode(0o555))
        .expect("make data dir read-only");

    let over_http =
        http_refusal(delete_index_report(&state, "delete-failing", Default::default()).await);
    assert_eq!(
        over_http.0,
        StatusCode::INTERNAL_SERVER_ERROR,
        "a delete whose durable rewrite failed must not answer 2xx: {}",
        over_http.1
    );
    assert_eq!(over_http.1["ok"], serde_json::json!(false));
    assert_eq!(
        over_http.1["removed"],
        serde_json::json!(false),
        "nothing was removed — the row is still in indexes.toml: {}",
        over_http.1
    );

    // The row survived, so the socket call asks the identical question.
    let over_socket = rpc_err(
        &rpc,
        writes::METHOD_INDEX_DELETE,
        serde_json::json!({ "index_id": "delete-failing" }),
    )
    .await;
    assert_same_refusal(
        &over_http,
        &over_socket,
        CODE_INTERNAL_ERROR,
        "a delete whose indexes.toml rewrite failed",
    );

    drop(_restore);
    assert!(
        row_exists("delete-failing"),
        "the row must survive both failed deletes — otherwise the responses and \
         the file disagree in the other direction"
    );
}

/// Why: #6380 — an id is derived from its `root_path`, so a path deleted and
/// recreated between a census and the delete names a DIFFERENT, live index under
/// the same id. `expected_root_path` is what the console's prune sends to pin
/// the delete to the root it listed, and it reaches the daemon as a query
/// parameter over HTTP and as a params field over the socket. A refusal changes
/// nothing, so both transports are pointed at ONE registration.
/// Test: this function IS the test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn a_delete_whose_expected_root_moved_is_refused_on_either_transport() {
    let isolated = crate::service::server::tests_components::IsolatedDataDir::new();
    let live = safe_root("delete-moved-live");
    let (state, rpc) = empty_served(isolated.path(), &[]).await;
    persistence::upsert_index_registry_entry(persistence::PersistedIndex::new(
        "delete-moved",
        &live,
    ))
    .expect("seed indexes.toml");

    let stale = live.join("recreated-elsewhere");
    let expected = params(serde_json::json!({ "expected_root_path": stale }));
    let over_http = http_refusal(delete_index_report(&state, "delete-moved", expected).await);
    assert_eq!(
        over_http.0,
        StatusCode::CONFLICT,
        "a registration that moved must refuse the delete: {}",
        over_http.1
    );
    assert_eq!(over_http.1["removed"], serde_json::json!(false));

    let over_socket = rpc_err(
        &rpc,
        writes::METHOD_INDEX_DELETE,
        serde_json::json!({
            "index_id": "delete-moved",
            "expected_root_path": stale.display().to_string(),
        }),
    )
    .await;
    assert_same_refusal(
        &over_http,
        &over_socket,
        CODE_CONFLICT,
        "a root that moved between the census and the delete",
    );
    assert!(
        row_exists("delete-moved"),
        "#6380: neither transport may remove the row behind a refused expectation"
    );
}

/// Why: #6363's other half — an id in no store and no registry row is a 404, not
/// a `200` that reports it did nothing. That ambiguity is what hid the bug on a
/// live daemon, so the socket must not reintroduce it.
/// Test: this function IS the test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn a_delete_of_an_id_in_no_store_is_not_found_on_either_transport() {
    let isolated = crate::service::server::tests_components::IsolatedDataDir::new();
    let (state, rpc) = empty_served(isolated.path(), &[]).await;

    let over_http =
        http_refusal(delete_index_report(&state, "never-existed-6285", Default::default()).await);
    assert_eq!(over_http.0, StatusCode::NOT_FOUND, "body: {}", over_http.1);
    let over_socket = rpc_err(
        &rpc,
        writes::METHOD_INDEX_DELETE,
        serde_json::json!({ "index_id": "never-existed-6285" }),
    )
    .await;

    assert_same_refusal(
        &over_http,
        &over_socket,
        CODE_NOT_FOUND,
        "absent everywhere",
    );
}

// ---------------------------------------------------------------- relocate ---

/// Why: relocate swaps a live handle and rewrites `indexes.toml`, and #1088 /
/// #1089 established that it must preserve the persisted `colocated` flag and
/// the LRU timestamps rather than re-deriving them. A socket running a second
/// implementation would be free to drop any of that silently.
/// Test: this function IS the test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn relocate_over_the_socket_matches_the_http_body() {
    let isolated = crate::service::server::tests_components::IsolatedDataDir::new();
    let (http_from, http_to) = (safe_root("relo-http-a"), safe_root("relo-http-b"));
    let (sock_from, sock_to) = (safe_root("relo-sock-a"), safe_root("relo-sock-b"));
    let registry = IndexRegistry::new();
    let _http_corpus = index_with_corpus(&registry, "relo-http", &http_from);
    let _sock_corpus = index_with_corpus(&registry, "relo-sock", &sock_from);
    let (state, rpc) = served(
        SearchAppState::new(registry).with_allowlist_paths(allowlist(
            isolated.path(),
            &[&http_from, &http_to, &sock_from, &sock_to],
        )),
    )
    .await;

    let to = params(serde_json::json!({ "root_path": http_to }));
    let over_http = http_body(relocate_index_report(&state, "relo-http", to).await);
    let over_socket = rpc_ok(
        &rpc,
        writes::METHOD_INDEX_RELOCATE,
        serde_json::json!({ "index_id": "relo-sock", "body": { "root_path": sock_to } }),
    )
    .await;

    assert_eq!(over_socket["relocated"], serde_json::json!(true));
    assert_eq!(
        without_subject(over_socket, &["id", "new_root_path"]),
        without_subject(over_http, &["id", "new_root_path"]),
    );
    // The rebind is the point: both handles now name their new tree.
    for (id, to) in [("relo-http", &http_to), ("relo-sock", &sock_to)] {
        let handle = state
            .registry
            .get(&IndexId::new(id))
            .unwrap_or_else(|| panic!("{id} must still be registered"));
        assert_eq!(&handle.root_path, to, "{id} must be rebound");
    }
}

/// Why: a refused relocate that swapped the handle anyway would strand an index
/// on a tree it must not claim, and the caller would be told it failed. Both
/// #767's gate and #2336's collision guard sit in front of that swap, so this
/// drives the collision arm — 409, one of the statuses slice 4 taught `code_for`
/// — and re-reads the handle's root on both transports.
/// Test: this function IS the test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn a_refused_relocate_leaves_the_root_where_it_was_on_either_transport() {
    let isolated = crate::service::server::tests_components::IsolatedDataDir::new();
    let (mine, taken) = (safe_root("relo-mine"), safe_root("relo-taken"));
    let registry = IndexRegistry::new();
    let _mine_corpus = index_with_corpus(&registry, "relo-mine", &mine);
    let _taken_corpus = index_with_corpus(&registry, "relo-owner", &taken);
    let (state, rpc) = served(
        SearchAppState::new(registry)
            .with_allowlist_paths(allowlist(isolated.path(), &[&mine, &taken])),
    )
    .await;

    let body = serde_json::json!({ "root_path": taken });
    let over_http =
        http_refusal(relocate_index_report(&state, "relo-mine", params(body.clone())).await);
    assert_eq!(over_http.0, StatusCode::CONFLICT, "body: {}", over_http.1);
    let over_socket = rpc_err(
        &rpc,
        writes::METHOD_INDEX_RELOCATE,
        serde_json::json!({ "index_id": "relo-mine", "body": body }),
    )
    .await;

    assert_same_refusal(
        &over_http,
        &over_socket,
        CODE_CONFLICT,
        "root already owned",
    );
    assert_eq!(
        state
            .registry
            .get(&IndexId::new("relo-mine"))
            .expect("still registered")
            .root_path,
        mine,
        "neither refusal may leave the handle bound to the root it was refused"
    );
}

// ------------------------------------------------------------- file writes ---

/// One index with a live corpus and vector lane, over a real (empty) tree.
///
/// Why the components: `index_file` chunks, embeds and folds into the symbol
/// graph, so an indexer with no embedder would exercise a different path than
/// the daemon runs.
fn planted_registry(id: &str, root: &Path) -> IndexRegistry {
    let embedder: Arc<dyn Embedder> = Arc::new(MockEmbedder::new(DIM));
    let store: Arc<dyn crate::core::store::VectorStore> =
        Arc::new(crate::core::store::UsearchStore::new(DIM).expect("usearch"));
    let indexer =
        CodeIndexer::new(id, root.to_str().expect("utf8 root")).with_components(embedder, store);
    let registry = IndexRegistry::new();
    registry.register(IndexHandle::bare(
        IndexId::new(id),
        Arc::new(tokio::sync::RwLock::new(indexer)),
        root.to_path_buf(),
    ));
    registry
}

/// The file both per-file cases write.
const FILE: &str = "src/auth.rs";
/// Its content — one function, so the chunk count is stable across writes.
const CONTENT: &str = "fn authenticate(token: &str) -> bool { verify(token) }\n";

/// Why: `index-file` is the SUPPORTED incremental path for a network-mounted
/// root (#3408), where no watcher can fire — a caller driving it from CI is the
/// only thing keeping that index current. Writing the same file twice answers
/// the same body, so both transports can be pointed at one index and the bodies
/// compared with nothing excused.
/// Test: this function IS the test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn index_file_over_the_socket_matches_the_http_body() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (state, rpc) = served(SearchAppState::new(planted_registry("wf", tmp.path()))).await;
    let body = serde_json::json!({ "path": FILE, "content": CONTENT });

    let over_http = http_body(put_file(&state, "wf", body.clone()).await);
    let over_socket = rpc_ok(
        &rpc,
        writes::METHOD_INDEX_FILE_PUT,
        serde_json::json!({ "index_id": "wf", "body": body }),
    )
    .await;

    assert_eq!(over_socket["indexed"], serde_json::json!(true));
    assert_eq!(over_socket, over_http);
}

/// Why (#8976): a pretty-printed JSON file of 500+ lines produced zero chunks
/// and `index-file` still answered `indexed: true`, so the file stayed out of
/// search with no signal. Pre-fix the large file has no `chunks` field and
/// nothing lands, so this fails against 889f555fc3.
/// What: a 600-line JSON file lands with its chunk count reported; a blank
/// file answers `indexed: false` with a reason instead of a silent success.
/// Test: this function IS the test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn index_file_reports_chunks_and_never_indexes_an_empty_file() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (state, _rpc) = served(SearchAppState::new(planted_registry("wf", tmp.path()))).await;
    let entries: Vec<String> = (0..600).map(|i| format!("  \"key_{i}\": {i},")).collect();
    let big = format!("{{\n{}\n  \"last\": 0\n}}\n", entries.join("\n"));
    let body = serde_json::json!({ "path": "config/big.json", "content": big });

    let landed = http_body(put_file(&state, "wf", body).await);
    assert_eq!(landed["indexed"], serde_json::json!(true), "{landed}");
    let chunks = landed["chunks"].as_u64().unwrap_or(0);
    assert!(
        chunks > 0,
        "a 600-line JSON file must land chunks: {landed}"
    );
    let handle = state.registry.get(&IndexId::new("wf")).expect("resident");
    let ids = handle
        .indexer
        .read()
        .await
        .chunk_ids_for_file("config/big.json")
        .await;
    assert_eq!(
        ids.len() as u64,
        chunks,
        "the reported count is the landed count"
    );

    let blank = serde_json::json!({ "path": "config/empty.json", "content": "  \n" });
    let refused = http_body(put_file(&state, "wf", blank).await);
    assert_eq!(refused["indexed"], serde_json::json!(false), "{refused}");
    assert_eq!(
        refused["reason"],
        serde_json::json!("empty_file"),
        "{refused}"
    );
    assert_eq!(refused["chunks"], serde_json::json!(0), "{refused}");
}

/// Why (#14864): the full reindex and the watcher skip minified JavaScript,
/// but a pushed write indexed it. Red before the fix: the push lands the
/// bundle's chunks and its reply carries no `reason`.
/// What: a one-line bundle pushed over HTTP and over the socket (the MCP
/// `index_file` tool's route) indexes nothing, and each reply names the file
/// with `indexed: false` and `reason: "minified"`.
/// Test: this function IS the test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn an_index_file_push_of_minified_content_indexes_nothing_and_says_so() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let registry = planted_registry("wf14864", tmp.path());
    let (state, rpc) = served(SearchAppState::new(registry)).await;
    let packed: String = (0..40)
        .map(|i| format!("function m{i}(a){{return a+{i}}}"))
        .collect();
    let body = serde_json::json!({ "path": "src/packed.js", "content": format!("{packed}\n") });

    let over_http = http_body(put_file(&state, "wf14864", body.clone()).await);
    let over_socket = rpc_ok(
        &rpc,
        writes::METHOD_INDEX_FILE_PUT,
        serde_json::json!({ "index_id": "wf14864", "body": body }),
    )
    .await;

    for (transport, reply) in [("http", &over_http), ("socket", &over_socket)] {
        assert_eq!(
            reply["reason"],
            serde_json::json!("minified"),
            "#14864 index-file {transport}: the reply must name the minified skip: {reply}"
        );
        assert_eq!(reply["indexed"], serde_json::json!(false), "{reply}");
        assert_eq!(reply["chunks"], serde_json::json!(0), "{reply}");
        assert_eq!(reply["path"], serde_json::json!("src/packed.js"), "{reply}");
    }
    let handle = state
        .registry
        .get(&IndexId::new("wf14864"))
        .expect("resident");
    let ids = handle
        .indexer
        .read()
        .await
        .chunk_ids_for_file("src/packed.js")
        .await;
    assert!(
        ids.is_empty(),
        "#14864 index-file: a minified push must land no chunk: {ids:?}"
    );
}

/// Why (#8976 fail-open check): a write whose chunks did not land is an error,
/// and the error body must not read as indexed. The chunk cap is the error
/// source here: the chunker succeeds, the commit refuses.
/// What: an index at a one-chunk cap takes `FILE`, then refuses a second file;
/// that refusal is a 500 whose body says `indexed: false`.
/// Test: this function IS the test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn index_file_error_arm_never_reports_indexed() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let indexer = CodeIndexer::new("cap", tmp.path().to_str().expect("utf8")).with_chunk_cap(1);
    let registry = IndexRegistry::new();
    registry.register(IndexHandle::bare(
        IndexId::new("cap"),
        Arc::new(tokio::sync::RwLock::new(indexer)),
        tmp.path().to_path_buf(),
    ));
    let (state, _rpc) = served(SearchAppState::new(registry)).await;
    let fits = serde_json::json!({ "path": FILE, "content": CONTENT });
    http_body(put_file(&state, "cap", fits).await);

    let over = serde_json::json!({ "path": "src/b.rs", "content": "fn b() -> u8 { 2 }\n" });
    let (status, body) = put_file(&state, "cap", over)
        .await
        .expect_err("the chunk cap refuses the second file");
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    assert_eq!(
        body["error"],
        serde_json::json!("index_file_failed"),
        "{body}"
    );
    assert_eq!(body["indexed"], serde_json::json!(false), "{body}");
}

/// Why (#13905): a chunk write redb refused answered `Ok`, so `index-file`
/// replied `indexed: true` for a file only memory held.
/// What: an index over a redb corpus with batch writes refused takes one
/// file; the reply must be the 500 `index_file_failed` with `indexed: false`.
/// Test: this function IS the test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn index_file_request_redb_refused_is_not_indexed_true() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let store = tempfile::tempdir().expect("store");
    let corpus = Arc::new(CorpusStore::open(&store.path().join("index.redb")).expect("open"));
    let mut indexer = CodeIndexer::new("refused", tmp.path().to_str().expect("utf8"));
    indexer.set_corpus_store(corpus.clone());
    let registry = IndexRegistry::new();
    registry.register(IndexHandle::bare(
        IndexId::new("refused"),
        Arc::new(tokio::sync::RwLock::new(indexer)),
        tmp.path().to_path_buf(),
    ));
    let (state, _rpc) = served(SearchAppState::new(registry)).await;

    crate::core::indexer::set_batch_writes_fail(&corpus, true);
    let reply = put_file(
        &state,
        "refused",
        serde_json::json!({ "path": FILE, "content": CONTENT }),
    )
    .await;
    crate::core::indexer::set_batch_writes_fail(&corpus, false);

    let (status, body) = reply.expect_err("a write redb refused must not answer 200");
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    assert_eq!(
        body["error"],
        serde_json::json!("index_file_failed"),
        "{body}"
    );
    assert_ne!(body["indexed"], serde_json::json!(true), "{body}");
    assert!(
        corpus.load_all_chunks().expect("rows").is_empty(),
        "redb took no row"
    );
}

/// Why (owner ruling item 232, Q2): a tombstone write removes the file's
/// chunks, and its reply is the one `indexed: true` with zero chunks, marked
/// `removed: true`. Fails against 889f555fc3, whose reply had no `chunks` and
/// no `removed`.
/// What: index `FILE`, tombstone it, read the reply and the corpus.
/// Test: this function IS the test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn index_file_tombstone_is_the_one_indexed_reply_with_zero_chunks() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (state, _rpc) = served(SearchAppState::new(planted_registry("ts", tmp.path()))).await;
    let fits = serde_json::json!({ "path": FILE, "content": CONTENT });
    http_body(put_file(&state, "ts", fits).await);

    let tombstone = "---\nsource_status: deleted\nsource_id: auth-8976\n---\n";
    let body = serde_json::json!({ "path": FILE, "content": tombstone });
    let reply = http_body(put_file(&state, "ts", body).await);
    assert_eq!(reply["indexed"], serde_json::json!(true), "{reply}");
    assert_eq!(reply["chunks"], serde_json::json!(0), "{reply}");
    assert_eq!(reply["removed"], serde_json::json!(true), "{reply}");
    assert!(reply.get("reason").is_none(), "{reply}");
    let handle = state.registry.get(&IndexId::new("ts")).expect("resident");
    let left = handle.indexer.read().await.chunk_ids_for_file(FILE).await;
    assert!(left.is_empty(), "the tombstone removed {FILE}: {left:?}");
}

/// Why: the delete half of the same contract. `removed_chunks` is the count a
/// caller reconciles against, so a socket that reported a different one — or
/// reported one for a removal that did not happen — would silently desynchronise
/// a network-mounted index.
/// Test: this function IS the test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn remove_file_over_the_socket_matches_the_http_body() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (state, rpc) = served(SearchAppState::new(planted_registry("wf", tmp.path()))).await;
    let put = serde_json::json!({ "path": FILE, "content": CONTENT });
    let remove = serde_json::json!({ "path": FILE });

    http_body(put_file(&state, "wf", put.clone()).await);
    let over_http = http_body(remove_file(&state, "wf", remove.clone()).await);
    assert!(
        over_http["removed_chunks"].as_u64().unwrap_or(0) > 0,
        "the fixture must remove something, or this parity case proves nothing: {over_http}"
    );

    // Re-plant so the socket asks the identical question.
    http_body(put_file(&state, "wf", put).await);
    let over_socket = rpc_ok(
        &rpc,
        writes::METHOD_INDEX_FILE_REMOVE,
        serde_json::json!({ "index_id": "wf", "body": remove }),
    )
    .await;

    assert_eq!(over_socket, over_http);
}

/// Why: #4715 made an index-scoped 404 mean "no such index ANYWHERE", and #5349
/// made a write drive the lazy load rather than refuse a cold-parked index. A
/// write against an id in no store is the one case that really is absent, and it
/// must refuse rather than register anything on the way past.
/// Test: this function IS the test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn a_write_against_an_unknown_index_is_refused_and_indexes_nothing() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (state, rpc) = served(SearchAppState::new(planted_registry("wf", tmp.path()))).await;
    let body = serde_json::json!({ "path": FILE, "content": CONTENT });

    let over_http = http_refusal(put_file(&state, "absent-6285", body.clone()).await);
    assert_eq!(over_http.0, StatusCode::NOT_FOUND, "body: {}", over_http.1);
    let over_socket = rpc_err(
        &rpc,
        writes::METHOD_INDEX_FILE_PUT,
        serde_json::json!({ "index_id": "absent-6285", "body": body }),
    )
    .await;

    assert_same_refusal(
        &over_http,
        &over_socket,
        CODE_NOT_FOUND,
        "write to an absent index",
    );
    assert!(
        state.registry.get(&IndexId::new("absent-6285")).is_none(),
        "a refused write must not conjure the index it was aimed at"
    );
}

/// Why (#8922): `index-file` indexed any path and any content, so a caller
/// could put a file the walker excludes, or a sops-encrypted secrets file, into
/// the index and be told `indexed: true`.
/// What: a path under the default-skipped `data/` dir and sops content on an
/// admitted path each answer 403 `index_file_excluded` with `indexed: false`
/// on both transports, and neither leaves a chunk. Fails with the #8922 fixes disabled:
/// the route then answers 200 `indexed: true` for both.
/// Test: this function IS the test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn index_file_refuses_an_excluded_path_and_sops_content_on_either_transport() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (state, rpc) = served(SearchAppState::new(planted_registry("wf", tmp.path()))).await;
    let sops = crate::core::sops::sample_sops_yaml();
    for (path, content, reason) in [
        ("data/export.json", "{\"a\": 1}\n", "excluded_path"),
        ("config/secrets.yaml", sops.as_str(), "sops_encrypted"),
    ] {
        let body = serde_json::json!({ "path": path, "content": content });
        let over_http = http_refusal(put_file(&state, "wf", body.clone()).await);
        assert_eq!(
            over_http.0,
            StatusCode::FORBIDDEN,
            "{path}: {}",
            over_http.1
        );
        assert_eq!(over_http.1["error"], "index_file_excluded", "{path}");
        assert_eq!(over_http.1["reason"], reason, "{path}");
        assert_eq!(over_http.1["indexed"], false, "{path}");
        let over_socket = rpc_err(
            &rpc,
            writes::METHOD_INDEX_FILE_PUT,
            serde_json::json!({ "index_id": "wf", "body": body }),
        )
        .await;
        assert_same_refusal(&over_http, &over_socket, CODE_FORBIDDEN, path);
        let handle = state.registry.get(&IndexId::new("wf")).expect("resident");
        assert!(
            handle
                .indexer
                .read()
                .await
                .chunk_ids_for_file(path)
                .await
                .is_empty(),
            "{path}: a refused write must leave no chunk"
        );
    }
}

/// Why (#8922): an exclude glob that does not parse is skipped at runtime, so
/// accepting one at the API would index what it was written to exclude.
/// What: `POST /indexes` and `PATCH /indexes/{id}/config` each answer
/// `400 invalid_exclude_glob`, and neither registers nor changes anything.
/// Fails with `reject_invalid_globs` removed from either handler.
/// Test: this function IS the test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn create_and_patch_reject_an_invalid_exclude_glob() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (state, _rpc) = served(SearchAppState::new(planted_registry("wf", tmp.path()))).await;
    let bad = serde_json::json!(["secrets/[unclosed"]);

    let mut create = create_body("bad-glob-8922", tmp.path());
    create["exclude_globs"] = bad.clone();
    let (status, body) = http_refusal(create_index_report(&state, params(create)).await);
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"], "invalid_exclude_glob", "{body}");
    assert!(state.registry.get(&IndexId::new("bad-glob-8922")).is_none());

    let patch = serde_json::json!({ "exclude_globs": bad });
    let (status, body) = http_refusal(patch_index_config_report(&state, "wf", params(patch)).await);
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"], "invalid_exclude_glob", "{body}");
    let handle = state.registry.get(&IndexId::new("wf")).expect("resident");
    assert!(
        handle.exclude_globs.is_empty(),
        "a refused PATCH changes nothing"
    );
}

// ----------------------------------------------------------------- reindex ---

/// Why: the reindex TRIGGER is this slice's; the SSE progress stream is slice
/// 5's. What the trigger owes a caller is the `stream_url` it will subscribe to,
/// and a socket that built a different one would hand back a URL that answers
/// nothing. #8889: the HTTP run holds the index until it ends, so the socket
/// request retries (bounded) while it is refused as `reindex_already_running`.
/// Test: this function IS the test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn reindex_over_the_socket_matches_the_http_body() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (state, rpc) = served(SearchAppState::new(planted_registry("wf", tmp.path()))).await;

    let over_http = http_body(reindex_report(&state, "wf", Some(Default::default())).await);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let over_socket = loop {
        let params = serde_json::json!({ "index_id": "wf" });
        let response = dispatch(&rpc, writes::METHOD_INDEX_REINDEX, params).await;
        match response.error {
            Some(e)
                if e.message.starts_with("reindex_already_running")
                    && std::time::Instant::now() < deadline =>
            {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            Some(e) => panic!("search.index.reindex must answer a result: {e:?}"),
            None => break response.result.expect("a non-error frame carries a result"),
        }
    };

    assert_eq!(over_socket["queued"], serde_json::json!(true));
    assert_eq!(
        over_socket["stream_url"],
        serde_json::json!("/indexes/wf/reindex/stream"),
        "the trigger must name the slice-5 stream route: {over_socket}"
    );
    assert_eq!(over_socket, over_http);
}

/// Why: #120's cooldown exists because re-running straight after a memory-limit
/// abort hits the same limit — the unprocessed files have no content-hash
/// entries yet, so the loop never terminates. A socket that queued through the
/// cooldown would restore that loop, and 429 is one of the statuses slice 4
/// taught `code_for` precisely so the refusal does not read as "file a bug".
/// Test: this function IS the test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn a_reindex_in_cooldown_is_refused_and_queues_nothing_on_either_transport() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (state, rpc) = served(SearchAppState::new(planted_registry("wf", tmp.path()))).await;
    state
        .last_reindex_aborted_at
        .insert(IndexId::new("wf"), std::time::Instant::now());

    let over_http = http_refusal(reindex_report(&state, "wf", Some(Default::default())).await);
    assert_eq!(
        over_http.0,
        StatusCode::TOO_MANY_REQUESTS,
        "body: {}",
        over_http.1
    );
    let over_socket = rpc_err(
        &rpc,
        writes::METHOD_INDEX_REINDEX,
        serde_json::json!({ "index_id": "wf" }),
    )
    .await;

    assert_same_refusal(
        &over_http,
        &over_socket,
        CODE_TOO_MANY_REQUESTS,
        "reindex during the #120 cooldown",
    );
    assert!(
        state.reindex_progress.get(&IndexId::new("wf")).is_none(),
        "a refused trigger must not publish a progress entry an SSE subscriber \
         would then wait on forever"
    );
}

/// Why (#8105): the socket serves the same `reindex_report` body as HTTP, so a
/// write-quarantined index must be refused on both, or the socket would queue
/// the run whose completion never arrives.
/// What: sets the quarantine exactly as `build_indexer_from_entry` does on a
/// failed open (flag, kind, no corpus), then compares the two refusals.
/// Test: this function IS the test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn a_write_quarantined_reindex_is_refused_and_queues_nothing_on_either_transport() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (state, rpc) = served(SearchAppState::new(planted_registry("wq", tmp.path()))).await;
    {
        let handle = state.registry.get(&IndexId::new("wq")).expect("planted");
        let mut indexer = handle.indexer.write().await;
        indexer.corpus_open_failed = true;
        // #8085: a transient kind (`Contention`) is now re-opened in process
        // before the refusal, and this planted index has no lock holder, so it
        // would re-open. A non-transient kind keeps the refusal under test.
        indexer.corpus_open_failure = Some(CorpusOpenFailure::Unclassified);
    }

    let over_http = http_refusal(reindex_report(&state, "wq", Some(Default::default())).await);
    assert_eq!(over_http.0, StatusCode::CONFLICT, "body: {}", over_http.1);
    assert_eq!(over_http.1["error"], "index_write_quarantined");
    let over_socket = rpc_err(
        &rpc,
        writes::METHOD_INDEX_REINDEX,
        serde_json::json!({ "index_id": "wq" }),
    )
    .await;

    assert_same_refusal(
        &over_http,
        &over_socket,
        CODE_CONFLICT,
        "reindex of a write-quarantined index",
    );
    assert!(
        state.reindex_progress.get(&IndexId::new("wq")).is_none(),
        "#8105: a refused trigger must queue nothing"
    );
}

/// Why (#8883): `search.index.reindex` serves the same `reindex_report` body as
/// HTTP, so a serve-only index must be refused on both or the socket would
/// rebuild the shipped index.
/// What: plants the index with `serve_only` set, compares the two refusals
/// (`403` / `CODE_FORBIDDEN`), and checks nothing was queued. Against code
/// without the claim refusal both transports answer `queued: true`.
/// Test: this function IS the test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn a_serve_only_reindex_is_refused_and_queues_nothing_on_either_transport() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let planted = planted_registry("so", tmp.path());
    let bare = planted.get(&IndexId::new("so")).expect("planted");
    let registry = IndexRegistry::new();
    registry.register(IndexHandle {
        serve_only: true,
        ..IndexHandle::bare(
            IndexId::new("so"),
            Arc::clone(&bare.indexer),
            tmp.path().to_path_buf(),
        )
    });
    let (state, rpc) = served(SearchAppState::new(registry)).await;

    let over_http = http_refusal(reindex_report(&state, "so", Some(Default::default())).await);
    assert_eq!(over_http.0, StatusCode::FORBIDDEN, "body: {}", over_http.1);
    assert_eq!(over_http.1["error"], "index_serve_only");
    let over_socket = rpc_err(
        &rpc,
        writes::METHOD_INDEX_REINDEX,
        serde_json::json!({ "index_id": "so", "body": { "force": true } }),
    )
    .await;

    assert_same_refusal(
        &over_http,
        &over_socket,
        CODE_FORBIDDEN,
        "reindex of a serve-only index",
    );
    assert!(
        state.reindex_progress.get(&IndexId::new("so")).is_none(),
        "#8883: a refused trigger must queue nothing"
    );
}

// ------------------------------------------------------------ graph ingest ---

fn ingest_body(producer: &str) -> serde_json::Value {
    serde_json::json!({
        "schema": "navigatsql/kggraph@1",
        "producer": producer,
        "producerVersion": "0.1.0",
        "nodes": [
            { "id": "m.Save", "kind": "csharp_method" },
            { "id": "dbo.usp_x", "kind": "proc" },
            { "id": "dbo.orders", "kind": "table" },
        ],
        "edges": [
            { "from": "m.Save", "to": "dbo.usp_x", "kind": "calls_proc", "provenance": ["a.sql"] },
            { "from": "dbo.usp_x", "to": "dbo.orders", "kind": "writes", "provenance": ["a.sql"] },
        ],
    })
}

/// Why: ingest is the one write on this surface whose report is a TYPED struct,
/// so it is the one that goes through [`crate::service::rpc::as_http_body`] —
/// the re-encode that keeps a socket body byte-identical to what axum writes.
/// Its body carries no id at all, so this is a whole-body comparison with
/// nothing excused.
/// Test: this function IS the test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn graph_ingest_over_the_socket_matches_the_http_body() {
    let http_tree = tempfile::tempdir().expect("tempdir");
    let sock_tree = tempfile::tempdir().expect("tempdir");
    let registry = IndexRegistry::new();
    let _http_corpus = index_with_corpus(&registry, "gi-http", http_tree.path());
    let _sock_corpus = index_with_corpus(&registry, "gi-sock", sock_tree.path());
    let (state, rpc) = served(SearchAppState::new(registry)).await;

    let ingest = params(ingest_body("navigatsql"));
    let over_http = http_body(ingest_graph_report(&state, "gi-http", ingest).await);
    let over_socket = rpc_ok(
        &rpc,
        writes::METHOD_GRAPH_INGEST,
        serde_json::json!({ "index_id": "gi-sock", "body": ingest_body("navigatsql") }),
    )
    .await;

    assert_eq!(
        over_socket["graph_nodes"],
        serde_json::json!(3),
        "the contribution must be queryable, or this proves nothing: {over_socket}"
    );
    assert!(
        over_socket.get("derived_graph_persist_degraded").is_none(),
        "a healthy ingest carries no degraded key: {over_socket}"
    );
    assert_eq!(over_socket, over_http);
}

/// Why: #5505 is the fail-open shape named outright — the contribution was
/// stored durably, the merge into the serving graph failed, and the endpoint
/// still answered `200 replaced:true` with totals that excluded it. The caller
/// was told an ingest succeeded that no query could see. This drives the same
/// fault on both transports and then CORROBORATES the verdict against what a
/// traversal can actually reach.
/// Test: this function IS the test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn an_unmerged_contribution_is_refused_identically_and_stays_unqueryable() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let registry = IndexRegistry::new();
    let (_dir, corpus) = index_with_corpus(&registry, "gi-fail", tmp.path());
    // A row from an earlier producer that no longer deserializes: this ingest's
    // own write still succeeds, the load that follows cannot.
    crate::core::corpus::test_support::corrupt_contrib_row(&corpus, "stale-producer")
        .expect("plant corrupt contrib row");
    let (state, rpc) = served(SearchAppState::new(registry)).await;

    let ingest = params(ingest_body("navigatsql"));
    let over_http = http_refusal(ingest_graph_report(&state, "gi-fail", ingest).await);
    assert_eq!(
        over_http.0,
        StatusCode::SERVICE_UNAVAILABLE,
        "an unmerged contribution must not answer 2xx: {}",
        over_http.1
    );
    assert_eq!(
        over_http.1["error"],
        serde_json::json!("contrib_not_merged")
    );
    assert_eq!(
        over_http.1["retryable"],
        serde_json::json!(false),
        "another producer's unreadable row never clears on a re-send: {}",
        over_http.1
    );

    // Replace-per-producer: the socket's own row is rewritten and the same
    // stale row blocks the merge, so this is the identical question.
    let over_socket = rpc_err(
        &rpc,
        writes::METHOD_GRAPH_INGEST,
        serde_json::json!({ "index_id": "gi-fail", "body": ingest_body("navigatsql") }),
    )
    .await;
    assert_same_refusal(
        &over_http,
        &over_socket,
        CODE_UNAVAILABLE_PERMANENT,
        "a contribution that persisted but could not be merged",
    );

    // Corroboration: the verdict matches what a query can actually see.
    let neighbors = graph_neighbors_report(
        &state,
        "gi-fail",
        &serde_json::from_value(serde_json::json!({ "node": "dbo.orders", "direction": "in" }))
            .expect("neighbors params"),
    )
    .await
    .expect("neighbors answers");
    assert_eq!(
        neighbors["count"],
        serde_json::json!(0),
        "the contribution really is unqueryable on both transports — a success \
         answer would have been a lie: {neighbors}"
    );
}

// ------------------------------------------------------------------- lanes ---

/// Why: the admission cap exists so a burst of writes cannot degrade every
/// other response, `/health` included (#41). The four per-index socket writes
/// take it through `bulk_guarded`; without that wrapper they would bypass it.
/// What: saturates the state's `query_limiter`, then sends a `file.put` over the
/// socket and asserts the retryable `CODE_UNAVAILABLE` refusal.
/// Test: this function IS the test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn writes_are_refused_when_the_shared_limiter_is_saturated() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let state = SearchAppState::new(planted_registry("wf", tmp.path())).with_query_guards(
        ConcurrencyLimiter::with_limits(1, 0),
        QueryTimeoutConfig::from_duration(std::time::Duration::from_secs(30)),
    );
    let (state, rpc) = served(state).await;

    // Hold the only permit of the state's `query_limiter`, the one
    // `bulk_guarded` admits a socket write through, so the write below has no
    // permit left to take.
    let _held = crate::service::concurrency::admit(&state.query_limiter)
        .await
        .expect("the first admission must succeed");

    let refused = rpc_err(
        &rpc,
        writes::METHOD_INDEX_FILE_PUT,
        serde_json::json!({
            "index_id": "wf",
            "body": { "path": FILE, "content": CONTENT },
        }),
    )
    .await;
    assert_eq!(
        refused.code, CODE_UNAVAILABLE,
        "a saturated limiter is a busy daemon, not a permanent one: {refused:?}"
    );
}

/// Why: the registry-level writes are in the `free` lane — no limiter, no
/// deadline (`unguarded`). Admitting them through the limiter would make a
/// `search.index.delete` queue behind a running reindex.
/// What: saturates the state's `query_limiter`, then sends a delete for an
/// unknown id over the socket and asserts the core's `CODE_NOT_FOUND`, not the
/// limiter's `CODE_UNAVAILABLE`.
/// Test: this function IS the test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn a_registry_level_write_is_not_admission_limited() {
    let isolated = crate::service::server::tests_components::IsolatedDataDir::new();
    let state = SearchAppState::new(IndexRegistry::new())
        .with_allowlist_paths(allowlist(isolated.path(), &[]))
        .with_query_guards(
            ConcurrencyLimiter::with_limits(1, 0),
            QueryTimeoutConfig::from_duration(std::time::Duration::from_secs(30)),
        );
    let (state, rpc) = served(state).await;
    let _held = crate::service::concurrency::admit(&state.query_limiter)
        .await
        .expect("the first admission must succeed");

    // The only permit is held, yet the delete reaches its core and answers the
    // core's own `404` verdict rather than the saturated limiter's `503`.
    let answered = rpc_err(
        &rpc,
        writes::METHOD_INDEX_DELETE,
        serde_json::json!({ "index_id": "never-existed-6285" }),
    )
    .await;
    assert_eq!(
        answered.code, CODE_NOT_FOUND,
        "a delete must not queue behind a saturated write lane it is not in: {answered:?}"
    );
}

// ------------------------------------------------------- remove-file paths ---

/// Chunks the planted index holds for `key`.
async fn chunks_for(state: &SearchAppState, id: &str, key: &str) -> Vec<String> {
    let handle = state.registry.get(&IndexId::new(id)).expect("resident");
    let indexer = handle.indexer.read().await;
    indexer.chunk_ids_for_file(key).await
}

/// Why (#9236): search answers absolute paths, but `remove-file` matched the
/// stored index-relative key exactly, so an absolute path answered
/// `200 removed_chunks: 0` and left every chunk indexed.
/// What: the index-relative removal sets the expected count. Then each
/// absolute form — under the raw root, under the canonical root
/// (`/var`↔`/private/var` on macOS), and with a trailing slash — removes that
/// same count over HTTP, and the raw form does over the socket, leaving no
/// chunk. Fails without `remove_path::remove_keys`: every absolute form
/// answers `removed_chunks: 0`.
/// Test: this function IS the test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn remove_file_takes_an_absolute_in_root_path_9236() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (state, rpc) = served(SearchAppState::new(planted_registry("rp", tmp.path()))).await;
    let put = serde_json::json!({ "path": FILE, "content": CONTENT });

    http_body(put_file(&state, "rp", put.clone()).await);
    let relative = serde_json::json!({ "path": FILE });
    let expected = http_body(remove_file(&state, "rp", relative).await);
    let expected = expected["removed_chunks"].as_u64().unwrap_or(0);
    assert!(
        expected > 0,
        "the index-relative removal must remove something"
    );

    let raw = tmp.path().join(FILE);
    let canonical = std::fs::canonicalize(tmp.path())
        .expect("canonical root")
        .join(FILE);
    let trailing = format!("{}/", raw.display());
    for absolute in [
        raw.display().to_string(),
        canonical.display().to_string(),
        trailing,
    ] {
        http_body(put_file(&state, "rp", put.clone()).await);
        let body = serde_json::json!({ "path": absolute });
        let reply = http_body(remove_file(&state, "rp", body).await);
        assert_eq!(reply["removed_chunks"], expected, "{absolute}: {reply}");
        assert_eq!(reply["path"], absolute.as_str(), "{absolute}: {reply}");
        let left = chunks_for(&state, "rp", FILE).await;
        assert!(left.is_empty(), "{absolute} left {left:?}");
    }

    http_body(put_file(&state, "rp", put).await);
    let over_socket = rpc_ok(
        &rpc,
        writes::METHOD_INDEX_FILE_REMOVE,
        serde_json::json!({ "index_id": "rp", "body": { "path": raw } }),
    )
    .await;
    assert_eq!(over_socket["removed_chunks"], expected, "{over_socket}");
    assert!(chunks_for(&state, "rp", FILE).await.is_empty());
}

/// Why (#9236): an absolute path outside the root names no stored key, and a
/// `200 removed_chunks: 0` told the caller nothing was wrong.
/// What: a foreign absolute path, a `..` climb out of the root, and the root
/// itself each answer `400 remove_file_path_outside_root` whose message names
/// both accepted forms; the socket renders the same refusal as
/// `CODE_INVALID_PARAMS`; the indexed file keeps every chunk.
/// Test: this function IS the test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn remove_file_refuses_a_path_outside_the_root_9236() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (state, rpc) = served(SearchAppState::new(planted_registry("rp", tmp.path()))).await;
    let put = serde_json::json!({ "path": FILE, "content": CONTENT });
    http_body(put_file(&state, "rp", put).await);
    let before = chunks_for(&state, "rp", FILE).await;
    assert!(!before.is_empty(), "the fixture must index something");

    let root = tmp.path().display().to_string();
    for outside in [
        "/definitely/not/the/root/src/auth.rs".to_string(),
        format!("{root}/../elsewhere/{FILE}"),
        format!("{root}/"),
    ] {
        let body = serde_json::json!({ "path": outside });
        let over_http = http_refusal(remove_file(&state, "rp", body.clone()).await);
        assert_eq!(
            over_http.0,
            StatusCode::BAD_REQUEST,
            "{outside}: {}",
            over_http.1
        );
        assert_eq!(
            over_http.1["error"], "remove_file_path_outside_root",
            "{outside}"
        );
        let message = over_http.1["message"].as_str().unwrap_or_default();
        assert!(
            message.contains("index-relative path") && message.contains(&root),
            "{outside}: the message must name both accepted forms: {message}"
        );
        let over_socket = rpc_err(
            &rpc,
            writes::METHOD_INDEX_FILE_REMOVE,
            serde_json::json!({ "index_id": "rp", "body": body }),
        )
        .await;
        assert_same_refusal(
            &over_http,
            &over_socket,
            trusty_common::uds::server::CODE_INVALID_PARAMS,
            &outside,
        );
        assert_eq!(chunks_for(&state, "rp", FILE).await, before, "{outside}");
    }
}

/// Why (#9236): `index-file` stored a pushed absolute path verbatim before
/// #9510, so normalizing it away would strand those chunks — nothing could
/// remove them.
/// What: a verbatim absolute key, planted through the indexer because
/// `index-file` no longer writes one (#9510), is removed by the same absolute
/// path. Fails with the literal key dropped from `remove_keys`.
/// Test: this function IS the test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn remove_file_still_removes_a_pushed_absolute_key_9236() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (state, _rpc) = served(SearchAppState::new(planted_registry("rp", tmp.path()))).await;
    let absolute = tmp.path().join(FILE).display().to_string();
    {
        let handle = state.registry.get(&IndexId::new("rp")).expect("resident");
        let indexer = handle.indexer.read().await;
        indexer
            .index_file(&absolute, CONTENT)
            .await
            .expect("plant the pre-#9510 absolute key");
    }
    assert!(!chunks_for(&state, "rp", &absolute).await.is_empty());

    let body = serde_json::json!({ "path": absolute });
    let reply = http_body(remove_file(&state, "rp", body).await);
    assert!(reply["removed_chunks"].as_u64().unwrap_or(0) > 0, "{reply}");
    assert!(chunks_for(&state, "rp", &absolute).await.is_empty());
}

/// Why (#9236 review): `remove_keys` canonicalized the whole requested path,
/// which resolves its last component. An in-root symlink `a.rs -> b.rs`
/// therefore removed `b.rs`'s chunks and left `a.rs`'s indexed.
/// What: real files on disk — `b.rs`, the link `a.rs`, and a directory alias
/// outside the root that points at it. The raw, canonical and aliased
/// absolute forms of `a.rs` each remove `a.rs`'s chunks and leave `b.rs`'s;
/// a real file beside the root, and a `..` through the alias, stay 400.
/// Fails against 3b46800460: every form removes `b.rs`.
/// Test: this function IS the test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn remove_file_by_a_symlinked_path_removes_the_link_key_9236() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().join("root");
    std::fs::create_dir_all(&root).expect("root");
    std::fs::write(root.join("b.rs"), "fn target_9236() {}\n").expect("b.rs");
    std::os::unix::fs::symlink(root.join("b.rs"), root.join("a.rs")).expect("link");
    let alias = tmp.path().join("alias");
    std::os::unix::fs::symlink(&root, &alias).expect("alias");
    std::fs::write(tmp.path().join("outside.rs"), "fn outside() {}\n").expect("outside");
    let (state, _rpc) = served(SearchAppState::new(planted_registry("rp", &root))).await;
    let put_a = serde_json::json!({ "path": "a.rs", "content": CONTENT });
    let put_b = serde_json::json!({ "path": "b.rs", "content": "fn target_9236() {}\n" });
    http_body(put_file(&state, "rp", put_b).await);
    let b_before = chunks_for(&state, "rp", "b.rs").await;
    assert!(!b_before.is_empty(), "the fixture must index b.rs");

    let canonical = std::fs::canonicalize(&root).expect("canonical root");
    for absolute in [
        root.join("a.rs"),
        canonical.join("a.rs"),
        alias.join("a.rs"),
    ] {
        http_body(put_file(&state, "rp", put_a.clone()).await);
        let absolute = absolute.display().to_string();
        let body = serde_json::json!({ "path": absolute });
        let reply = http_body(remove_file(&state, "rp", body).await);
        assert!(
            reply["removed_chunks"].as_u64() > Some(0),
            "{absolute}: {reply}"
        );
        let left = chunks_for(&state, "rp", "a.rs").await;
        assert!(left.is_empty(), "{absolute} left a.rs: {left:?}");
        let b_now = chunks_for(&state, "rp", "b.rs").await;
        assert_eq!(b_now, b_before, "{absolute} removed the link's target");
    }

    for outside in [
        tmp.path().join("outside.rs"),
        alias.join("..").join("outside.rs"),
    ] {
        let outside = outside.display().to_string();
        let body = serde_json::json!({ "path": outside });
        let refused = http_refusal(remove_file(&state, "rp", body).await);
        assert_eq!(
            refused.0,
            StatusCode::BAD_REQUEST,
            "{outside}: {}",
            refused.1
        );
        assert_eq!(
            refused.1["error"], "remove_file_path_outside_root",
            "{outside}"
        );
        assert_eq!(
            chunks_for(&state, "rp", "b.rs").await,
            b_before,
            "{outside}"
        );
    }
}

/// Why (#9236 review): a relative path went to the store unchecked, so `""`,
/// `.` and a `..` climb answered `200 removed_chunks: 0` although the
/// changelog and the crate CLAUDE.md promise a 400 for them.
/// What: each such path answers `400 remove_file_path_outside_root` with
/// `removed_chunks: 0` over HTTP, the socket renders the same refusal, and
/// the indexed file keeps its chunks; the index-relative key still removes.
/// Fails against 3b46800460: every refused path answers 200.
/// Test: this function IS the test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn remove_file_refuses_a_relative_path_outside_the_root_9236() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (state, rpc) = served(SearchAppState::new(planted_registry("rp", tmp.path()))).await;
    let put = serde_json::json!({ "path": FILE, "content": CONTENT });
    http_body(put_file(&state, "rp", put).await);
    let before = chunks_for(&state, "rp", FILE).await;
    assert!(!before.is_empty(), "the fixture must index something");

    for refused in ["", ".", "./", "../other/x.rs", "src/../../x.rs"] {
        let body = serde_json::json!({ "path": refused });
        let over_http = http_refusal(remove_file(&state, "rp", body.clone()).await);
        assert_eq!(
            over_http.0,
            StatusCode::BAD_REQUEST,
            "{refused:?}: {}",
            over_http.1
        );
        assert_eq!(
            over_http.1["error"], "remove_file_path_outside_root",
            "{refused:?}"
        );
        assert_eq!(over_http.1["removed_chunks"], 0, "{refused:?}");
        let over_socket = rpc_err(
            &rpc,
            writes::METHOD_INDEX_FILE_REMOVE,
            serde_json::json!({ "index_id": "rp", "body": body }),
        )
        .await;
        assert_same_refusal(
            &over_http,
            &over_socket,
            trusty_common::uds::server::CODE_INVALID_PARAMS,
            refused,
        );
        assert_eq!(chunks_for(&state, "rp", FILE).await, before, "{refused:?}");
    }

    let body = serde_json::json!({ "path": FILE });
    let reply = http_body(remove_file(&state, "rp", body).await);
    assert!(reply["removed_chunks"].as_u64() > Some(0), "{reply}");
    assert!(chunks_for(&state, "rp", FILE).await.is_empty());
}

// #7434: multi-root writes, a child module so it reuses this harness.
#[path = "writes_7434_tests.rs"]
mod roots_7434;

// #9510: index-file by an absolute path, a child module reusing this harness.
#[path = "writes_9510_tests.rs"]
mod abs_path_9510;

/// #10110: the batch removal answers over the socket, and its refusal carries
/// the whole body as `data`. `rpc_error_from_http` attaches `data` to a 503
/// only, so without the dedicated wrapper a partial 500's committed counts —
/// and this 400's error code — would never reach a socket caller.
/// Test: this function IS the test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn remove_files_over_the_socket_carries_the_refusal_body() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (state, rpc) = served(SearchAppState::new(planted_registry("wf", tmp.path()))).await;
    let put = serde_json::json!({ "path": FILE, "content": CONTENT });
    http_body(put_file(&state, "wf", put).await);

    let counted = rpc_ok(
        &rpc,
        writes::METHOD_INDEX_FILES_REMOVE,
        serde_json::json!({ "index_id": "wf", "body": { "path_prefix": "src", "dry_run": true } }),
    )
    .await;
    assert_eq!(counted["matched_files"], 1, "{counted}");
    assert_eq!(
        counted["removed_files"], 0,
        "a dry run removes nothing: {counted}"
    );

    let refused = rpc_err(
        &rpc,
        writes::METHOD_INDEX_FILES_REMOVE,
        serde_json::json!({ "index_id": "wf", "body": { "paths": [] } }),
    )
    .await;
    let data = refused.data.expect("the refusal body travels as data");
    assert_eq!(data["error"], "remove_files_invalid_request", "{data}");

    let removed = rpc_ok(
        &rpc,
        writes::METHOD_INDEX_FILES_REMOVE,
        serde_json::json!({ "index_id": "wf", "body": { "path_prefix": "src" } }),
    )
    .await;
    assert_eq!(removed["removed_files"], 1, "{removed}");
    assert_eq!(
        removed["removed_chunks"], counted["matched_chunks"],
        "{removed}"
    );
}
