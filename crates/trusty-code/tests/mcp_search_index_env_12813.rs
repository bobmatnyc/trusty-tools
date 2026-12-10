//! `TRUSTY_INDEX` for an MCP server tcode spawns (#12813, criterion 3).
//!
//! Why: tm exports `TRUSTY_INDEX` into every MCP server of a session, naming
//! the trusty-search index registration confirmed for the project root, and
//! `trusty-search serve` honours it (#5394). tcode spawned its MCP servers
//! with no such variable, so a trusty-search server under tcode searched
//! whatever index it guessed, not the one tm pins for the same root.
//! What: a fake trusty-search daemon on a temp socket and the real fixture MCP
//! server. Each test loads the configured servers for a project and asks the
//! fixture to echo `TRUSTY_INDEX` from its own environment. This file is its
//! own test binary because it sets process-wide variables (the socket, the
//! production-state opt-in) that the sibling `mcp_loader_e2e` tests must never
//! see; [`ENV_LOCK`] serialises the tests within it.
//! Test: this file.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use tempfile::tempdir;
use trusty_code::mcp::{McpToolSet, register_configured_tools};
use trusty_code::tools::registry::ToolRegistry;
use trusty_common::search_rpc as rpc;

#[path = "support/mcp_fixture.rs"]
mod mcp_fixture;
#[path = "support/uds_mock.rs"]
mod uds_mock;

use mcp_fixture::fixture_binary;
use uds_mock::{MockFuture, RpcError};

/// Serialises the tests in this binary: each sets process-wide variables.
static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The variable tm exports and `trusty-search serve` reads (#5394).
const INDEX_ENV: &str = "TRUSTY_INDEX";

/// The id the fake daemon says already serves the project root, as if tm had
/// registered it first. Deliberately not the root's basename.
const TM_PINNED_ID: &str = "tm-pinned-12813";

/// Point production socket discovery at `socket` and opt this test process
/// into daemon writes; clear any `TRUSTY_INDEX` inherited from the shell.
///
/// # Safety
///
/// Callers hold [`ENV_LOCK`]; no other thread in this binary reads the
/// environment concurrently.
unsafe fn set_search_env(socket: &Path, data_dir: &Path) {
    // SAFETY: see the function contract.
    unsafe {
        std::env::remove_var(INDEX_ENV);
        std::env::set_var(trusty_common::data_dir::DATA_DIR_OVERRIDE_ENV, data_dir);
        std::env::set_var(rpc::TRUSTY_SEARCH_SOCKET_ENV, socket);
        std::env::set_var(trusty_common::test_harness::ALLOW_PRODUCTION_ENV, "1");
    }
}

/// Undo [`set_search_env`], opt-in first so no write can reach a default socket.
///
/// # Safety
///
/// As [`set_search_env`].
unsafe fn clear_search_env() {
    // SAFETY: see the function contract.
    unsafe {
        std::env::remove_var(trusty_common::test_harness::ALLOW_PRODUCTION_ENV);
        std::env::remove_var(rpc::TRUSTY_SEARCH_SOCKET_ENV);
        std::env::remove_var(trusty_common::data_dir::DATA_DIR_OVERRIDE_ENV);
    }
}

/// A fake trusty-search daemon that holds the project root as [`TM_PINNED_ID`]:
/// a create of any other id is refused with the daemon's root-collision
/// wording, which names the owning index.
fn root_held_as_tm_pinned_id(method: &str, params: Value) -> MockFuture {
    let answer = match method {
        rpc::METHOD_INDEX_CREATE => {
            let root = params["root_path"].as_str().unwrap_or_default().to_string();
            if params["id"] == TM_PINNED_ID {
                Ok(json!({ "id": TM_PINNED_ID, "created": false, "root_path": root }))
            } else {
                Err(RpcError::new(
                    rpc::CODE_CONFLICT,
                    format!(
                        "root_path {root:?} is already registered to index '{TM_PINNED_ID}'; \
                         two indexes cannot share one on-disk corpus (issues #2305, #2336)"
                    ),
                ))
            }
        }
        rpc::METHOD_INDEX_STATUS => Ok(json!({ "chunk_count": 0 })),
        rpc::METHOD_INDEX_REINDEX => Ok(json!({ "queued": true })),
        other => Err(RpcError::new(-32601, format!("unexpected method: {other}"))),
    };
    Box::pin(async move { answer })
}

/// A global `servers.toml` with the fixture as one stdio server.
fn global_config(dir: &Path) -> PathBuf {
    let text = format!(
        "[[servers]]\nname = \"fixture\"\n[servers.transport]\ntype = \"stdio\"\ncommand = {:?}\n",
        fixture_binary()
    );
    let path = dir.join("servers.toml");
    std::fs::write(&path, text).expect("writing the global fixture");
    path
}

/// A git checkout named `proj-12813` under `dir`.
fn project_in(dir: &Path) -> PathBuf {
    let project = dir.join("proj-12813");
    std::fs::create_dir_all(project.join(".git")).expect("project .git");
    project
}

/// Load the configured servers for `project` and read `TRUSTY_INDEX` back out
/// of the spawned fixture's environment.
async fn index_env_seen_by_server(global: &Path, project: &Path) -> String {
    let set = McpToolSet::load_at(global, project).await;
    let mut registry = ToolRegistry::new();
    register_configured_tools(&mut registry, &set);
    let result = registry
        .dispatch("mcp__fixture__echo_env", json!({ "var": INDEX_ENV }))
        .await;
    assert!(!result.is_error(), "{}", result.content());
    result.content().to_string()
}

/// #12813 criterion 3: the MCP server tcode spawns for a project receives the
/// `TRUSTY_INDEX` tm exports for the same root.
///
/// Why: see the module doc. The root's basename is not the index here, so a
/// value derived from the path alone would be wrong; only the id the daemon
/// confirmed is.
/// What: tm's export is the id `ensure_project_indexed_with_as` confirms for
/// the root (tm's session launch, unregistered root). The test computes it
/// against the same fake daemon and asserts the fixture saw exactly that.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
async fn a_spawned_mcp_server_receives_the_index_id_tm_exports() {
    let _guard = ENV_LOCK.lock().await;
    let home = tempdir().expect("tempdir");
    let work = tempdir().expect("tempdir");
    let daemon = uds_mock::spawn(root_held_as_tm_pinned_id).await;
    // SAFETY: ENV_LOCK is held; cleared below before it is released.
    unsafe { set_search_env(daemon.socket(), home.path()) };

    let project = project_in(work.path());
    let global = global_config(home.path());
    let tm_exports = {
        let root = project.clone();
        tokio::task::spawn_blocking(move || {
            trusty_common::search_index::ensure_project_indexed_with_as(
                &root,
                None,
                trusty_common::search_index::IndexOptions::default(),
            )
        })
        .await
        .expect("tm's registration ran")
    };
    let seen = index_env_seen_by_server(&global, &project).await;

    // SAFETY: still under ENV_LOCK.
    unsafe { clear_search_env() };
    assert_eq!(tm_exports.as_deref(), Some(TM_PINNED_ID), "tm's export");
    assert_eq!(seen, TM_PINNED_ID, "the server tcode spawned saw tm's id");
}

/// #12813 fail-open check: with no trusty-search daemon, the spawned server
/// gets no `TRUSTY_INDEX` at all, never a basename guessed from the path.
///
/// Why: an id nothing confirmed points `trusty-search serve` at an index that
/// may not exist (#5091); tm withholds it in the same case.
/// What: the socket path names nothing; the fixture must report `<unset>`.
/// Test: this test.
#[tokio::test(flavor = "multi_thread")]
async fn no_daemon_means_no_index_env_rather_than_a_guess() {
    let _guard = ENV_LOCK.lock().await;
    let home = tempdir().expect("tempdir");
    let work = tempdir().expect("tempdir");
    // SAFETY: ENV_LOCK is held; cleared below before it is released.
    unsafe { set_search_env(&home.path().join("absent.sock"), home.path()) };

    let project = project_in(work.path());
    let global = global_config(home.path());
    let seen = index_env_seen_by_server(&global, &project).await;

    // SAFETY: still under ENV_LOCK.
    unsafe { clear_search_env() };
    assert_eq!(seen, "<unset>", "no confirmed index, no TRUSTY_INDEX");
}
