//! `search.project.ensure` (#10531): create, idempotence, the overlap refusal.
//!
//! Why: the call is tm's only way to give a registered project its index, so
//! the repeat call must change nothing and a nested root must register nothing.
//! Test: this module.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use trusty_common::uds::server::{RpcError, RpcResponse, RpcRouter};

use crate::core::registry::{IndexId, IndexRegistry};
use crate::core::Embedder;
use crate::service::rpc::error::CODE_CONFLICT;
use crate::service::rpc::project_ensure::{self, METHOD_PROJECT_ENSURE};
use crate::service::server::SearchAppState;

async fn dispatch(rpc: &RpcRouter, method: &str, params: serde_json::Value) -> RpcResponse {
    let frame = serde_json::to_vec(&serde_json::json!({
        "jsonrpc": "2.0", "id": 1, "method": method, "params": params,
    }))
    .expect("frame");
    rpc.dispatch(&frame).await
}

async fn rpc_ok(rpc: &RpcRouter, method: &str, params: serde_json::Value) -> serde_json::Value {
    let r = dispatch(rpc, method, params).await;
    r.result
        .unwrap_or_else(|| panic!("{method} failed: {:?}", r.error))
}

async fn rpc_err(rpc: &RpcRouter, method: &str, params: serde_json::Value) -> RpcError {
    let r = dispatch(rpc, method, params).await;
    r.error
        .unwrap_or_else(|| panic!("{method} must be refused: {:?}", r.result))
}

struct Fixture {
    _tmp: tempfile::TempDir,
    state: Arc<SearchAppState>,
    router: RpcRouter,
}

async fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().expect("tempdir");
    let state = SearchAppState::new(IndexRegistry::new())
        .with_registry_path(tmp.path().join("indexes.toml"));
    let embedder: Arc<dyn Embedder> = Arc::new(crate::core::embed::MockEmbedder::new(8));
    state.install_embedder(embedder).await;
    let state = Arc::new(state);
    let router = project_ensure::register(RpcRouter::new(), &state);
    Fixture {
        _tmp: tmp,
        state,
        router,
    }
}

fn params(key: &str, name: &str, root: &Path) -> serde_json::Value {
    serde_json::json!({ "project_key": key, "name": name, "root": root })
}

/// A fresh allowlisted directory and a child of it named `child`.
fn root_with_child(prefix: &str, child: &str) -> (tempfile::TempDir, PathBuf, PathBuf) {
    let (guard, root) = crate::service::server::test_support::allowlisted_index_root(prefix);
    let inner = root.join(child);
    std::fs::create_dir_all(&inner).expect("child dir");
    std::fs::write(inner.join("a.rs"), "fn a() {}\n").expect("file");
    (guard, root, inner)
}

fn pins(fx: &Fixture) -> Vec<String> {
    let ctx = crate::service::project_map_state::MapContext::capture(&fx.state).expect("ctx");
    let map = crate::core::project_map_io::load(&ctx.map_path).expect("map read");
    map.map(|m| m.projects.into_iter().map(|p| p.index_id).collect())
        .unwrap_or_default()
}

/// Why: acceptance 1 — register gives one pinned index with the naming id.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn ensure_creates_pins_and_queues_one_reindex() {
    let fx = fixture().await;
    let (_g, root, _) = root_with_child("ts-10531-new-", "src");
    let out = rpc_ok(&fx.router, METHOD_PROJECT_ENSURE, params("o/r", "r", &root)).await;
    let id = out["index_id"].as_str().expect("id").to_string();
    assert_eq!(out["created"], true, "{out}");
    assert_eq!(out["reindex_queued"], true, "{out}");
    // #10532: a created index runs std-v1 unless something overrides it.
    assert_eq!(out["profile_applied"], true, "{out}");
    let label = format!(
        "std-v1@{}",
        crate::core::profile::hash(&crate::core::profile::std_v1_globs())
    );
    assert_eq!(out["profile"], label.as_str(), "{out}");
    assert_eq!(out["profile_source"], "Profile", "{out}");
    assert_eq!(id, trusty_common::derive_index_id(&root), "{out}");
    assert!(fx.state.registry.get(&IndexId::new(id.clone())).is_some());
    assert_eq!(pins(&fx), vec![id], "the group is pinned");
}

/// Why: acceptance 2 — a second call returns the same id and queues nothing.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn a_second_ensure_returns_the_same_id_and_queues_no_reindex() {
    let fx = fixture().await;
    let (_g, root, _) = root_with_child("ts-10531-twice-", "src");
    let first = rpc_ok(&fx.router, METHOD_PROJECT_ENSURE, params("o/r", "r", &root)).await;
    let second = rpc_ok(
        &fx.router,
        METHOD_PROJECT_ENSURE,
        params("o/r", "renamed", &root),
    )
    .await;
    assert_eq!(second["index_id"], first["index_id"], "{second}");
    assert_eq!(second["created"], false, "{second}");
    assert_eq!(second["reindex_queued"], false, "{second}");
    assert!(second.get("reindex").is_none(), "{second}");
    assert_eq!(fx.state.registry.list().len(), 1, "no second index");
    assert_eq!(pins(&fx).len(), 1);
}

/// Why: #6866 criterion 1 — `cto-assistant` inside `cto`.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn a_root_inside_a_registered_root_is_refused_with_its_id() {
    let fx = fixture().await;
    let (_g, outer, inner) = root_with_child("ts-10531-inside-", "assistant");
    let first = rpc_ok(
        &fx.router,
        METHOD_PROJECT_ENSURE,
        params("o/cto", "cto", &outer),
    )
    .await;
    let err = rpc_err(
        &fx.router,
        METHOD_PROJECT_ENSURE,
        params("o/a", "assistant", &inner),
    )
    .await;
    assert_refused_naming(&err, "inside_existing_root", &first["index_id"]);
    assert_eq!(fx.state.registry.list().len(), 1, "nothing registered");
}

/// Why: the other direction — an ancestor would swallow a registered root.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn a_root_enclosing_a_registered_root_is_refused_with_its_id() {
    let fx = fixture().await;
    let (_g, outer, inner) = root_with_child("ts-10531-encl-", "assistant");
    let first = rpc_ok(
        &fx.router,
        METHOD_PROJECT_ENSURE,
        params("o/a", "a", &inner),
    )
    .await;
    let err = rpc_err(
        &fx.router,
        METHOD_PROJECT_ENSURE,
        params("o/cto", "cto", &outer),
    )
    .await;
    assert_refused_naming(&err, "encloses_existing_root", &first["index_id"]);
    assert_eq!(fx.state.registry.list().len(), 1, "nothing registered");
}

fn assert_refused_naming(err: &RpcError, overlap: &str, id: &serde_json::Value) {
    assert_eq!(err.code, CODE_CONFLICT, "{err:?}");
    let data = err.data.as_ref().expect("the refusal carries data");
    assert_eq!(data["error"], "project_root_overlap", "{data}");
    assert_eq!(data["overlap"], overlap, "{data}");
    assert_eq!(&data["overlapping_index_id"], id, "{data}");
}

/// Why: two projects whose roots share a basename must not share an id.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn a_taken_basename_falls_back_to_the_registry_id() {
    let fx = fixture().await;
    let (_g1, _, a) = root_with_child("ts-10531-a-", "app");
    let (_g2, _, b) = root_with_child("ts-10531-b-", "app");
    let first = rpc_ok(
        &fx.router,
        METHOD_PROJECT_ENSURE,
        params("o/app", "app", &a),
    )
    .await;
    let second = rpc_ok(
        &fx.router,
        METHOD_PROJECT_ENSURE,
        params("p/app", "app", &b),
    )
    .await;
    assert_eq!(first["index_id"], "app");
    assert_eq!(
        second["index_id"],
        trusty_common::derive_registry_index_id("app", "p/app"),
        "{second}"
    );
}

/// #12813 criterion 1, trusty-code first: `search.project.ensure` adopts the
/// path-digest index trusty-code registered for a root whose basename names
/// another tree.
///
/// Why: trusty-code's client cannot compute the registry id, so for a taken
/// basename it registers `derive_checkout_index_id`. tm's later ensure must
/// answer that index, not create its registry-id index over the same root.
/// What: on the real `search.index.create` and `search.project.ensure`
/// handlers, `svc12813` is registered at tree A; trusty-code's basename create at
/// tree B is refused and its digest create lands. The ensure for B must return
/// the digest id with `created: false`, and the registry holds two indexes.
/// The basename is unique to this test: index stores are keyed by id, so a
/// parallel test registering `app` would contend for the same store.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn ensure_adopts_the_digest_index_trusty_code_registered_first() {
    use crate::service::rpc::writes::{self, METHOD_INDEX_CREATE};
    let fx = fixture().await;
    let router = writes::register(
        project_ensure::register(RpcRouter::new(), &fx.state),
        &fx.state,
    );
    let (_g1, _, a) = root_with_child("ts-12813-a-", "svc12813");
    let (_g2, _, b) = root_with_child("ts-12813-b-", "svc12813");
    rpc_ok(
        &router,
        METHOD_PROJECT_ENSURE,
        params("o/svc", "svc12813", &a),
    )
    .await;
    // trusty-code's path: the basename create is refused, the digest lands.
    let taken = serde_json::json!({ "id": "svc12813", "root_path": b });
    rpc_err(&router, METHOD_INDEX_CREATE, taken).await;
    let digest = trusty_common::derive_checkout_index_id(&b).expect("a basename");
    let create = serde_json::json!({ "id": digest, "root_path": b });
    rpc_ok(&router, METHOD_INDEX_CREATE, create).await;

    let out = rpc_ok(
        &router,
        METHOD_PROJECT_ENSURE,
        params("p/svc", "svc12813", &b),
    )
    .await;
    assert_eq!(out["index_id"], digest.as_str(), "{out}");
    assert_eq!(out["created"], false, "{out}");
    assert_eq!(fx.state.registry.list().len(), 2, "no second index for B");
}

/// Why: a malformed request registers nothing and says why.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn an_unindexable_or_empty_request_is_refused() {
    let fx = fixture().await;
    let (_g, root, _) = root_with_child("ts-10531-bad-", "src");
    let empty = dispatch(&fx.router, METHOD_PROJECT_ENSURE, params("", "r", &root)).await;
    assert!(empty.error.is_some(), "an empty key is refused");
    let relative = rpc_err(
        &fx.router,
        METHOD_PROJECT_ENSURE,
        params("o/r", "r", Path::new("relative/dir")),
    )
    .await;
    assert!(relative.message.contains("absolute"), "{relative:?}");
    let missing = dispatch(
        &fx.router,
        METHOD_PROJECT_ENSURE,
        serde_json::json!({ "project_key": "o/r", "name": "r", "root": root, "bogus": 1 }),
    )
    .await;
    assert!(missing.error.is_some(), "unknown fields are refused");
    assert!(fx.state.registry.list().is_empty(), "nothing registered");
}

/// Why: two concurrent first calls for one root must register one index and
/// queue one reindex (#10531 review).
/// Test: this test. Before the fix both calls reported `created: true` and
/// queued a reindex, because the create result was discarded.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn concurrent_ensures_for_one_root_create_and_reindex_once() {
    let fx = fixture().await;
    let (_g, root, _) = root_with_child("ts-10531-race-", "src");
    let p = params("o/r", "r", &root);
    let (a, b) = tokio::join!(
        rpc_ok(&fx.router, METHOD_PROJECT_ENSURE, p.clone()),
        rpc_ok(&fx.router, METHOD_PROJECT_ENSURE, p.clone()),
    );
    let created = [&a, &b].iter().filter(|o| o["created"] == true).count();
    let queued = [&a, &b]
        .iter()
        .filter(|o| o["reindex_queued"] == true)
        .count();
    assert_eq!((created, queued), (1, 1), "{a} / {b}");
    assert_eq!(a["index_id"], b["index_id"]);
    assert_eq!(fx.state.registry.list().len(), 1);
}

fn globs_of(fx: &Fixture, out: &serde_json::Value) -> Vec<String> {
    let id = out["index_id"].as_str().expect("id");
    fx.state
        .registry
        .get(&IndexId::new(id))
        .expect("registered")
        .exclude_globs
        .clone()
}

/// Why: `.trusty-search.yaml`, then the registry override, then `std-v1`
/// (#10532, design section 2).
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn a_repo_yaml_exclude_beats_the_registry_override() {
    let fx = fixture().await;
    let registry = serde_json::json!(["registry/**"]);
    let with = |mut p: serde_json::Value| {
        p["exclude"] = registry.clone();
        p
    };

    let (_g1, yaml_root, _) = root_with_child("ts-10532-yaml-", "src");
    std::fs::write(
        yaml_root.join(".trusty-search.yaml"),
        "exclude:\n  - yaml/**\n",
    )
    .expect("yaml");
    let out = rpc_ok(
        &fx.router,
        METHOD_PROJECT_ENSURE,
        with(params("o/y", "y", &yaml_root)),
    )
    .await;
    assert_eq!(globs_of(&fx, &out), vec!["yaml/**".to_string()], "{out}");
    assert_eq!(out["profile_source"], "RepoConfig", "{out}");
    assert!(
        out["profile"].as_str().unwrap_or("").starts_with("custom@"),
        "{out}"
    );

    let (_g2, reg_root, _) = root_with_child("ts-10532-reg-", "src");
    let out = rpc_ok(
        &fx.router,
        METHOD_PROJECT_ENSURE,
        with(params("o/r2", "r2", &reg_root)),
    )
    .await;
    assert_eq!(
        globs_of(&fx, &out),
        vec!["registry/**".to_string()],
        "{out}"
    );
    assert_eq!(out["profile_source"], "Registry", "{out}");

    let (_g3, std_root, _) = root_with_child("ts-10532-std-", "src");
    let out = rpc_ok(
        &fx.router,
        METHOD_PROJECT_ENSURE,
        params("o/s", "s", &std_root),
    )
    .await;
    assert_eq!(
        globs_of(&fx, &out),
        crate::core::profile::std_v1_globs(),
        "{out}"
    );
}

/// Why: an unknown profile name is refused before anything registers.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::parallel]
async fn an_unknown_profile_registers_nothing() {
    let fx = fixture().await;
    let (_g, root, _) = root_with_child("ts-10532-unk-", "src");
    let mut p = params("o/r", "r", &root);
    p["profile"] = "std-v9".into();
    let err = rpc_err(&fx.router, METHOD_PROJECT_ENSURE, p).await;
    assert_eq!(
        err.data.as_ref().expect("data")["error"],
        "unknown_profile",
        "{err:?}"
    );
    assert!(fx.state.registry.list().is_empty());
}
