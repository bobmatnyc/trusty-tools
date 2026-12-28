//! #14185 — a change refused with `index_loading` reaches the index after the
//! load ends, with nobody sending it again.
//!
//! Why: no caller retries a `503 index_loading`. trusty-code's write tools log
//! it and report success, so an uncommitted edit stayed out of the index.
//! A removal of a file still on disk cannot be brought in by a reindex, so its
//! caller must be told to repeat it.
//! What: holds the detached restore open on a channel past a 1 s restore
//! bound, sends the write exactly as the caller does, releases the restore,
//! and waits for the chunks. Nothing re-sends the write.
//! Test: this file; the unpark case is in `project_park_tests`, the parts of
//! the task in `deferred_reindex_task_tests`.

use std::sync::Arc;
use std::time::Duration;

use trusty_common::uds::server::{RpcError, RpcFallback, RpcResponse, RpcRouter};

use super::files::{index_chunks_report, ChunksParams};
use super::index_resolve::TEST_DETACHED_RESTORE_HOLD;
use super::state::SearchAppState;
use crate::core::registry::{IndexId, IndexRegistry};
use crate::core::Embedder;
use crate::mcp::tools::{McpServer, Request};
use crate::service::daemon_client::tests::mock_daemon_with;
use crate::service::lazy_loader::{cold_park_index, RestoreInFlight};
use crate::service::persistence::PersistedIndex;
use crate::service::rpc::writes;

const RESTORE_BOUND_ENV: &str = "TRUSTY_WARMBOOT_INDEX_TIMEOUT_SECS";

/// Holds one id's detached restore open under a 1 s restore bound, so a
/// request meanwhile answers `index_loading`. Undone on drop, even on panic.
pub(super) struct LoadHold {
    prior_bound: Option<String>,
    release: Option<std::sync::mpsc::Sender<()>>,
}

impl LoadHold {
    pub(super) fn arm(id: &str) -> Self {
        let prior_bound = std::env::var(RESTORE_BOUND_ENV).ok();
        // SAFETY: `#[serial]` keeps every env-var mutator in this crate apart.
        unsafe { std::env::set_var(RESTORE_BOUND_ENV, "1") };
        let (release, held) = std::sync::mpsc::channel();
        *TEST_DETACHED_RESTORE_HOLD
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some((id.to_string(), held));
        Self {
            prior_bound,
            release: Some(release),
        }
    }

    /// Lets the held restore run to completion.
    pub(super) fn release(&mut self) {
        if let Some(release) = self.release.take() {
            let _ = release.send(());
        }
    }
}

impl Drop for LoadHold {
    fn drop(&mut self) {
        self.release();
        *TEST_DETACHED_RESTORE_HOLD
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        // SAFETY: as in `arm`.
        match self.prior_bound.take() {
            Some(v) => unsafe { std::env::set_var(RESTORE_BOUND_ENV, v) },
            None => unsafe { std::env::remove_var(RESTORE_BOUND_ENV) },
        }
    }
}

/// Every chunk of `id` as JSON text; `None` while the index is not resident.
async fn chunks_text(state: &Arc<SearchAppState>, id: &str) -> Option<String> {
    let params = ChunksParams {
        offset: 0,
        limit: 100,
        after: None,
        path_prefix: None,
    };
    index_chunks_report(state, id, &params)
        .await
        .ok()
        .map(|body| body["chunks"].to_string())
}

/// Wait up to 60 s for `id`'s chunks to satisfy `want`; panics naming `what`.
/// Reads only: it sends no write, reindex or search.
pub(super) async fn wait_for_chunks(
    state: &Arc<SearchAppState>,
    id: &str,
    what: &str,
    want: impl Fn(&str) -> bool,
) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        let seen = chunks_text(state, id).await;
        if seen.as_deref().is_some_and(&want) {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "{what}; the index holds: {seen:?}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

pub(super) struct Fixture {
    pub(super) data: tempfile::TempDir,
    _root_guard: tempfile::TempDir,
    pub(super) root: std::path::PathBuf,
    pub(super) entry: PersistedIndex,
    pub(super) state: Arc<SearchAppState>,
    router: RpcRouter,
}

impl Fixture {
    pub(super) async fn call(&self, method: &str, body: serde_json::Value) -> RpcResponse {
        let frame = serde_json::to_vec(&serde_json::json!({
            "jsonrpc": "2.0", "id": 1, "method": method,
            "params": { "index_id": self.entry.id, "body": body },
        }))
        .expect("frame");
        self.router.dispatch(&frame).await
    }

    /// The body of the `index_loading` refusal `method` must get.
    pub(super) async fn loading_refusal(
        &self,
        method: &str,
        body: serde_json::Value,
    ) -> serde_json::Value {
        let response = self.call(method, body).await;
        let err = response
            .error
            .unwrap_or_else(|| panic!("a loading index must refuse: {:?}", response.result));
        let data = err.data.expect("a 503 carries its body");
        assert_eq!(data["error"], "index_loading", "{data}");
        data
    }

    /// `method` is refused, and the change is promised.
    async fn refused_while_loading(&self, method: &str, body: serde_json::Value) {
        let data = self.loading_refusal(method, body).await;
        assert_eq!(data["reindex_deferred"], true, "{data}");
    }
}

/// A cold index `id` whose root holds `src/keep.rs`.
pub(super) async fn cold_index(id: &str) -> Fixture {
    let data = tempfile::tempdir().expect("tempdir");
    let (root_guard, root) = super::test_support::allowlisted_index_root("ts-14185-");
    std::fs::create_dir_all(root.join("src")).expect("src");
    std::fs::write(root.join("src/keep.rs"), "fn keep_me() -> u8 { 1 }\n").expect("keep.rs");
    let entry = PersistedIndex {
        colocated: true,
        ..PersistedIndex::new(id, &root)
    };
    let registry = data.path().join("indexes.toml");
    crate::service::persistence::save_index_registry_at(&registry, std::slice::from_ref(&entry))
        .expect("seed indexes.toml");
    let state = SearchAppState::new(IndexRegistry::new()).with_registry_path(registry);
    let embedder: Arc<dyn Embedder> = Arc::new(crate::core::embed::MockEmbedder::new(8));
    state.install_embedder(embedder).await;
    let state = Arc::new(state);
    state.cold_store.register_cold_entries(vec![entry.clone()]);
    let router = writes::register(RpcRouter::new(), &state);
    Fixture {
        data,
        _root_guard: root_guard,
        root,
        entry,
        state,
        router,
    }
}

/// An uncommitted edit whose write was refused during the load is indexed.
///
/// Why (#14185 criterion 1): trusty-code's write tools save the file, send
/// this `search.index.file.put` and report success whatever it answers. Before
/// the fix the refused edit was never indexed, so the last wait times out.
/// What: the file is on disk, the put is refused, the load is released, and
/// the edit is searchable with no further request.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn an_edit_refused_while_loading_is_indexed_after_the_load_14185() {
    let fx = cold_index("edit-14185").await;
    let edit = "fn uncommitted_edit_14185() -> u8 { 2 }\n";
    std::fs::write(fx.root.join("src/edit.rs"), edit).expect("the tool's own write");

    let mut hold = LoadHold::arm(&fx.entry.id);
    fx.refused_while_loading(
        writes::METHOD_INDEX_FILE_PUT,
        serde_json::json!({ "path": "src/edit.rs", "content": edit }),
    )
    .await;
    hold.release();

    wait_for_chunks(
        &fx.state,
        &fx.entry.id,
        "the refused edit never reached the index",
        |chunks| chunks.contains("uncommitted_edit_14185"),
    )
    .await;
}

/// A file removal refused during the load leaves the index too.
///
/// Why (#14185 criterion 1): the same refusal on the delete half left chunks
/// of a file that is gone from disk.
/// What: indexes `src/gone.rs`, parks the index, deletes the file, sends the
/// refused remove, releases the load, and waits for its chunks to go while
/// `src/keep.rs` stays.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn a_removal_refused_while_loading_is_applied_after_the_load_14185() {
    let fx = cold_index("remove-14185").await;
    let id = IndexId::new(fx.entry.id.clone());
    let gone = fx.root.join("src/gone.rs");
    std::fs::write(&gone, "fn gone_14185() -> u8 { 3 }\n").expect("gone.rs");
    for (path, content) in [
        ("src/keep.rs", "fn keep_me() -> u8 { 1 }\n"),
        ("src/gone.rs", "fn gone_14185() -> u8 { 3 }\n"),
    ] {
        let put = serde_json::json!({ "path": path, "content": content });
        let done = fx.call(writes::METHOD_INDEX_FILE_PUT, put).await;
        assert!(done.error.is_none(), "{path}: {:?}", done.error);
    }
    let state = &fx.state;
    super::test_support::load_settled(&fx.entry.id).await; // #14094
    let parked = cold_park_index(
        &id,
        &state.registry,
        &state.cold_store,
        fx.entry.clone(),
        || false,
    )
    .await;
    assert!(parked, "the index must park");
    std::fs::remove_file(&gone).expect("delete gone.rs");

    let mut hold = LoadHold::arm(&fx.entry.id);
    fx.refused_while_loading(
        writes::METHOD_INDEX_FILE_REMOVE,
        serde_json::json!({ "path": "src/gone.rs" }),
    )
    .await;
    hold.release();

    wait_for_chunks(
        state,
        &fx.entry.id,
        "the refused removal never reached the index",
        |chunks| !chunks.contains("gone_14185") && chunks.contains("keep_me"),
    )
    .await;
}

/// A warm boot is restoring `id`: it is in no cold entry, only in
/// `indexes.toml`, so every call answers `index_loading` at once. The guard
/// holds the restore open.
pub(super) async fn warm_booting(id: &str) -> (Fixture, RestoreInFlight) {
    let fx = cold_index(id).await;
    let id = IndexId::new(id);
    fx.state.cold_store.purge(&id);
    let load = fx.state.cold_store.begin_restore(&id).expect("free");
    (fx, load)
}

/// Why (#14185): the owed reindex reads the disk, so a pushed content that
/// is not there would be promised and never indexed.
/// What: one path with no file, one whose file differs; neither is promised.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn pushed_content_that_is_not_on_disk_is_not_promised_14185() {
    let fx = cold_index("off-disk-14185").await;
    let _hold = LoadHold::arm(&fx.entry.id);
    for path in ["src/absent.rs", "src/keep.rs"] {
        let put = serde_json::json!({ "path": path, "content": "fn pushed() {}\n" });
        let data = fx.loading_refusal(writes::METHOD_INDEX_FILE_PUT, put).await;
        assert_eq!(data["reindex_deferred"], false, "{path}: {data}");
        let message = data["message"].as_str().unwrap_or_default();
        assert!(message.contains("must be repeated"), "{path}: {data}");
    }
}

/// The refused removals that name a file still on disk: one file, a list whose
/// other file is gone, a prefix, and a file spelled as a folder.
fn removals_of_files_on_disk() -> [(&'static str, serde_json::Value); 4] {
    [
        (
            writes::METHOD_INDEX_FILE_REMOVE,
            serde_json::json!({ "path": "src/keep.rs" }),
        ),
        (
            writes::METHOD_INDEX_FILES_REMOVE,
            serde_json::json!({ "paths": ["src/gone.rs", "src/keep.rs"] }),
        ),
        (
            writes::METHOD_INDEX_FILES_REMOVE,
            serde_json::json!({ "path_prefix": "src" }),
        ),
        (
            writes::METHOD_INDEX_FILES_REMOVE,
            serde_json::json!({ "path_prefix": "src/keep.rs/" }),
        ),
    ]
}

/// Why (#14185): a reindex keeps the chunks of an unchanged file, so a refused
/// removal of a file on disk is lost, and the caller must learn that.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn a_refused_removal_naming_a_file_on_disk_is_not_promised_14185() {
    let (fx, _load) = warm_booting("on-disk-14185").await;
    for (method, body) in removals_of_files_on_disk() {
        let data = fx.loading_refusal(method, body.clone()).await;
        assert_eq!(data["reindex_deferred"], false, "{body}: {data}");
        let message = data["message"].as_str().unwrap_or_default();
        assert!(
            message.contains("removal was not applied") && message.contains("must be repeated"),
            "{body}: {data}"
        );
    }
}

/// Sends every call to the real write methods of one state.
struct ToDaemon(RpcRouter);

#[async_trait::async_trait]
impl RpcFallback for ToDaemon {
    async fn call(
        &self,
        method: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, RpcError> {
        let frame = serde_json::to_vec(&serde_json::json!({
            "jsonrpc": "2.0", "id": 1, "method": method, "params": params,
        }))
        .expect("frame");
        let response = self.0.dispatch(&frame).await;
        match response.error {
            Some(refused) => Err(refused),
            None => Ok(response.result.unwrap_or_default()),
        }
    }
}

/// Why (#14185): the MCP remove tools must tell the model that the removal is
/// lost; the bare `index_loading` code did not.
/// What: both tools, over a socket, against the real refusal.
/// Test: this test.
#[tokio::test]
#[serial_test::parallel]
async fn the_mcp_remove_tools_say_a_lost_removal_must_be_repeated_14185() {
    let (fx, _load) = warm_booting("mcp-remove-14185").await;
    let router = writes::register(RpcRouter::new(), &fx.state);
    let daemon = mock_daemon_with(ToDaemon(router)).await;
    let server = McpServer::new(daemon.client.clone());
    for (method, mut arguments) in removals_of_files_on_disk() {
        let tool = match method {
            writes::METHOD_INDEX_FILE_REMOVE => "remove_file",
            _ => "remove_files",
        };
        arguments["index_id"] = fx.entry.id.clone().into();
        let request = Request {
            jsonrpc: Some("2.0".into()),
            id: Some(1.into()),
            method: "tools/call".into(),
            params: Some(serde_json::json!({ "name": tool, "arguments": arguments })),
        };
        let result = server.dispatch(request).await.result.expect("in band");
        assert_eq!(result["isError"], true, "{tool}: {result}");
        let text = result["content"][0]["text"].as_str().unwrap_or_default();
        assert!(
            text.contains("removal was not applied") && text.contains("must be repeated"),
            "{tool}: {text}"
        );
    }
}
