//! #12936: `extra_extensions` on `POST /indexes`, and lexical search and grep
//! over a `.sql` file the setting admitted.
//!
//! Why: the setting is only useful if a caller can set it and if the file it
//! admits is then searchable. The reported symptom was a `CREATE FUNCTION`
//! definition that search and grep never returned.
//! What: drives `create_index_report` with `extra_extensions`, then walks a
//! staged tree under the handle's policy, indexes what the walk admits, and
//! queries the lexical lane and the grep core for the function name. Also
//! pins that a re-registration and a config PATCH never drop the list while
//! answering success.
//! Test: `cargo test -p trusty-search -- tests_extra_extensions_12936`.

use super::files::grep_report;
use super::*;
use crate::core::embed::Embedder;
use crate::core::indexer::{CodeIndexer, SearchQuery, SearchStage};
use crate::core::registry::{IndexHandle, IndexId, IndexRegistry};
use axum::http::StatusCode;
use tokio::sync::RwLock;

const SQL: &str = "db/functions.sql";
const FUNCTION: &str = "compute_invoice_total";

/// `POST /indexes` stores a normalised `extra_extensions` list on the handle
/// and on the `indexes.toml` row.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn create_index_stores_extra_extensions() {
    let _isolated = super::tests_components::IsolatedDataDir::new();
    let state = SearchAppState::new(IndexRegistry::new());
    let embedder: Arc<dyn Embedder> = Arc::new(crate::core::embed::MockEmbedder::new(8));
    state.install_embedder(embedder).await;
    let state = Arc::new(state);
    let (_dir, root) = super::test_support::allowlisted_index_root("ts-12936-create-");
    let req: super::router::CreateIndexRequest = serde_json::from_value(serde_json::json!({
        "id": "x12936-create",
        "root_path": root,
        "extra_extensions": [".sql", " ", "psql"],
    }))
    .expect("create body");

    let (status, body) = super::test_support::create_answer(&state, req).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let handle = state
        .registry
        .get(&IndexId::new("x12936-create"))
        .expect("registered");
    let want = vec!["sql".to_string(), "psql".to_string()];
    assert_eq!(handle.extra_extensions, want);
    let row = crate::service::persistence::load_index_registry()
        .expect("load")
        .into_iter()
        .find(|e| e.id == "x12936-create")
        .expect("row");
    assert_eq!(row.extra_extensions, want);
}

/// A daemon state with an embedder, ready for `create_answer`.
async fn create_state() -> Arc<SearchAppState> {
    let state = SearchAppState::new(IndexRegistry::new());
    let embedder: Arc<dyn Embedder> = Arc::new(crate::core::embed::MockEmbedder::new(8));
    state.install_embedder(embedder).await;
    Arc::new(state)
}

/// `create_answer` for a JSON create body.
async fn create_json(
    state: &Arc<SearchAppState>,
    body: serde_json::Value,
) -> (StatusCode, serde_json::Value) {
    let req: super::router::CreateIndexRequest = serde_json::from_value(body).expect("create body");
    super::test_support::create_answer(state, req).await
}

/// #12936 fix 3: re-registering an existing id (what a YAML entry for an
/// existing index sends) with another `extra_extensions` list answers
/// `extra_extensions_applied: false` and the remedy, and the held list stays.
/// The same list, in another spelling, is not a difference.
#[tokio::test(flavor = "multi_thread")]
#[serial_test::serial]
async fn a_re_registration_with_other_extra_extensions_reports_them_not_applied() {
    let _isolated = super::tests_components::IsolatedDataDir::new();
    let state = create_state().await;
    let (_dir, root) = super::test_support::allowlisted_index_root("ts-12936-rereg-");
    let id = "x12936-rereg";
    let first = create_json(&state, serde_json::json!({ "id": id, "root_path": root })).await;
    assert_eq!(first.0, StatusCode::OK, "{}", first.1);

    let (status, again) = create_json(
        &state,
        serde_json::json!({ "id": id, "root_path": root, "extra_extensions": ["sql"] }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(again["created"], false, "{again}");
    assert_eq!(again["extra_extensions_applied"], false, "{again}");
    assert_eq!(
        again["requested_extra_extensions"],
        serde_json::json!(["sql"])
    );
    let message = again["message"].as_str().unwrap_or("");
    assert!(message.contains("re-index"), "{again}");
    let handle = state.registry.get(&IndexId::new(id)).expect("registered");
    assert!(handle.extra_extensions.is_empty(), "the held list stays");

    let unchanged = create_json(
        &state,
        serde_json::json!({ "id": id, "root_path": root, "extra_extensions": [] }),
    )
    .await;
    assert!(
        unchanged.1.get("extra_extensions_applied").is_none(),
        "{}",
        unchanged.1
    );
}

/// #12936 fix 2: a config PATCH naming `extra_extensions` is refused with
/// `400 extra_extensions_not_patchable` naming the supported ways to set it,
/// and changes nothing — not even the other fields in the same body.
#[tokio::test]
#[serial_test::parallel]
async fn a_config_patch_naming_extra_extensions_is_refused() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let indexer = Arc::new(RwLock::new(CodeIndexer::new("x12936-patch", tmp.path())));
    let registry = IndexRegistry::new();
    registry.register(IndexHandle::bare(
        IndexId::new("x12936-patch"),
        indexer,
        tmp.path().to_path_buf(),
    ));
    let state = Arc::new(SearchAppState::new(registry));
    let req: PatchIndexConfigRequest = serde_json::from_value(serde_json::json!({
        "extra_extensions": ["sql"],
        "include_docs": false,
    }))
    .expect("patch body");

    let (status, body) = patch_index_config_report(&state, "x12936-patch", req)
        .await
        .expect_err("refused");
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "extra_extensions_not_patchable", "{body}");
    let message = body["message"].as_str().unwrap_or("");
    for way in ["search.index.create", "trusty-search.yaml", "indexes.toml"] {
        assert!(message.contains(way), "{way} missing: {message}");
    }
    let handle = state
        .registry
        .get(&IndexId::new("x12936-patch"))
        .expect("registered");
    assert!(handle.include_docs, "a refused PATCH changes nothing");
    assert!(handle.extra_extensions.is_empty());
}

/// Stage an index over a tree holding a `.sql` function definition, index
/// what the handle's walk admits, and register it.
async fn stage(extra: &[&str]) -> (Arc<SearchAppState>, Arc<IndexHandle>, tempfile::TempDir) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().canonicalize().expect("canonical");
    let body = format!(
        "CREATE FUNCTION {FUNCTION}(id bigint) RETURNS numeric AS $$\n  SELECT 1;\n$$ LANGUAGE sql;\n"
    );
    std::fs::create_dir_all(root.join("db")).expect("mkdir");
    std::fs::write(root.join(SQL), &body).expect("write sql");
    std::fs::write(
        root.join("caller.rs"),
        format!("fn bill() {{ query(\"{FUNCTION}\"); }}\n"),
    )
    .expect("write rs");
    let indexer = Arc::new(RwLock::new(CodeIndexer::new("x12936-search", &root)));
    let mut handle = IndexHandle::bare(IndexId::new("x12936-search"), indexer, root.clone());
    handle.extra_extensions = extra.iter().map(|e| (*e).to_string()).collect();
    for path in crate::service::index_admission::walk(&handle).files {
        let rel = path.strip_prefix(&root).expect("under root");
        let content = std::fs::read_to_string(&path).expect("read");
        handle
            .indexer
            .read()
            .await
            .index_file(&rel.to_string_lossy(), &content)
            .await
            .expect("index");
    }
    let registry = IndexRegistry::new();
    let handle = registry.register(handle);
    (Arc::new(SearchAppState::new(registry)), handle, tmp)
}

fn grep_req(pattern: &str) -> crate::service::grep::GrepRequest {
    serde_json::from_value(serde_json::json!({ "pattern": pattern })).expect("grep request")
}

/// Files the lexical lane returns for `FUNCTION`.
async fn lexical_files(handle: &IndexHandle) -> Vec<String> {
    let query = SearchQuery {
        text: FUNCTION.to_string(),
        top_k: 10,
        expand_graph: false,
        stage: Some(SearchStage::Lexical),
        ..Default::default()
    };
    let hits = handle
        .indexer
        .read()
        .await
        .search(&query)
        .await
        .expect("search");
    hits.into_iter().map(|c| c.file).collect()
}

/// AC4: with `extra_extensions = ["sql"]`, lexical search and grep for the
/// `CREATE FUNCTION` name return the `.sql` file; without it they do not.
#[tokio::test]
#[serial_test::parallel]
async fn lexical_search_and_grep_find_an_admitted_sql_function() {
    let (state, handle, _tmp) = stage(&["sql"]).await;
    let chunks = handle.indexer.read().await.chunk_ids_for_file(SQL).await;
    assert!(!chunks.is_empty(), "setup: the walk must admit {SQL}");
    // Search answers absolute paths; grep answers root-relative ones.
    let files = lexical_files(&handle).await;
    assert!(
        files.iter().any(|f| f.ends_with(SQL)),
        "#12936: lexical search must return the .sql definition: {files:?}"
    );
    let resp = grep_report(&state, "x12936-search", grep_req(FUNCTION))
        .await
        .expect("grep 200");
    assert!(
        resp.matches.iter().any(|m| m.file.ends_with(SQL)),
        "#12936: grep must return the .sql definition: {:?}",
        resp.matches
    );

    let (state, handle, _tmp) = stage(&[]).await;
    let files = lexical_files(&handle).await;
    assert!(!files.iter().any(|f| f.ends_with(SQL)), "{files:?}");
    assert!(
        files.iter().any(|f| f.ends_with("caller.rs")),
        "control: {files:?}"
    );
    let resp = grep_report(&state, "x12936-search", grep_req(FUNCTION))
        .await
        .expect("grep 200");
    assert!(resp.matches.iter().all(|m| !m.file.ends_with(SQL)));
    assert!(!resp.matches.is_empty(), "control: the .rs caller matches");
}
