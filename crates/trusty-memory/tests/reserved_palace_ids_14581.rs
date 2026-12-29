//! Palace ids the service keeps for its own folders (#14581).
//!
//! Why: a new palace must never take the name of a folder trusty-memory uses
//! itself, a palace that already has such a name must stay usable, and a
//! restart must serve every palace or say which ones it does not.
//! What: drives the tool and RPC surfaces against a tempdir data root. Only
//! the public API is used, so the file also builds against earlier sources.
//! `TRUSTY_SKIP_PALACE_ENFORCEMENT` is never set here: the real gate runs.
//! Test: this IS the test module.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};
use tempfile::TempDir;
use trusty_memory::engine::palace::{Palace, PalaceId};
use trusty_memory::engine::store::PalaceStore;
use trusty_memory::service::{CreatePalaceBody, MemoryService, ServiceError};
use trusty_memory::tools::dispatch_tool;
use trusty_memory::transport::methods::health::{HealthQuery, health};
use trusty_memory::transport::{JsonRpcRequest, dispatch};
use trusty_memory::{ActivitySource, AppState, resolve_palace_registry_dir};

const RESERVED: [&str; 3] = ["palaces", "logs", "backups"];

fn state_at(root: &Path) -> AppState {
    trusty_memory::engine::retrieval::seed_shared_embedder_with_mock();
    let state = AppState::new(root.to_path_buf());
    state.set_ready();
    state
}

/// The state a daemon started on `data_dir` has.
fn restarted(data_dir: &Path) -> AppState {
    state_at(&resolve_palace_registry_dir(data_dir.to_path_buf()))
}

/// Put a palace on disk the way an earlier release left it.
fn seed_on_disk(root: &Path, id: &str) {
    let palace = Palace::new(PalaceId::new(id), id.to_string(), root.join(id));
    PalaceStore::save_palace(&palace).expect("palace.json");
}

/// Every path under `dir`, relative to it.
fn tree(dir: &Path) -> BTreeSet<PathBuf> {
    let mut out = BTreeSet::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for entry in std::fs::read_dir(&d).expect("read_dir").flatten() {
            let path = entry.path();
            out.insert(path.strip_prefix(dir).expect("under dir").to_path_buf());
            if path.is_dir() {
                stack.push(path);
            }
        }
    }
    out
}

/// A project at `projects/work/app` pinned to `palace`.
fn pinned_project(projects: &Path, palace: &str) -> PathBuf {
    let root = projects.join("work").join("app");
    std::fs::create_dir_all(root.join(".git")).expect("project marker");
    std::fs::create_dir_all(root.join(".trusty-tools")).expect("pin dir");
    std::fs::write(
        root.join(".trusty-tools/trusty-memory.yaml"),
        format!("schema_version: 1\npalace: {palace}\n"),
    )
    .expect("pin");
    root
}

/// A git repo whose remote has no owner, so the repo name alone is the id.
fn repo_without_owner(projects: &Path, repo: &str) -> PathBuf {
    let root = projects.join("checkout");
    std::fs::create_dir_all(&root).expect("repo dir");
    let remote = format!("git@example.com:{repo}.git");
    for args in [vec!["init", "-q"], vec!["remote", "add", "origin", &remote]] {
        let out = Command::new("git")
            .args(&args)
            .current_dir(&root)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .output()
            .expect("run git");
        assert!(out.status.success(), "git {args:?}: {out:?}");
    }
    root
}

async fn listed(state: &AppState) -> Vec<String> {
    let out = dispatch_tool(state, "palace_list", json!({}))
        .await
        .expect("palace_list");
    let mut ids: Vec<String> = out["palaces"]
        .as_array()
        .expect("palaces")
        .iter()
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect();
    ids.sort();
    ids
}

/// One raw RPC call: the result, or the error's code and message.
async fn rpc(state: &AppState, method: &str, params: Value) -> Result<Value, (i64, String)> {
    let request = JsonRpcRequest {
        jsonrpc: Some("2.0".to_string()),
        id: Some(json!(1)),
        method: method.to_string(),
        params: Some(params),
    };
    let response = dispatch(state, request).await;
    match response.error {
        Some(e) => Err((i64::from(e.code), e.message)),
        None => Ok(response.result.expect("result")),
    }
}

/// The payload `memory.health` answers with.
async fn health_of(state: &AppState) -> Value {
    health(state, HealthQuery::default())
        .await
        .unwrap_or_else(|_| panic!("health must answer"))
}

/// A create with `args` is refused by the reserved-id rule and writes nothing.
async fn assert_create_refused(state: &AppState, data: &Path, args: Value) {
    let before = tree(data);
    let (code, message) = rpc(state, "palace_create", args.clone())
        .await
        .expect_err("a reserved id must be refused");
    assert!(message.contains("is reserved"), "{args}: {message}");
    assert_eq!(code, -32006, "a retry cannot succeed: {message}");
    assert_eq!(tree(data), before, "{args}: nothing may be written");
}

/// Why (#14581): `force` skips the project-name check, not this rule.
/// Test: itself.
#[tokio::test]
async fn force_create_refuses_every_reserved_id() {
    let data = TempDir::new().expect("data");
    let state = state_at(data.path());
    for id in RESERVED {
        assert_create_refused(&state, data.path(), json!({"name": id, "force": true})).await;
    }
}

/// Why (#14581): a pin is a committed file, so a cloned project brings its own.
/// Test: itself.
#[tokio::test]
async fn pinned_create_refuses_a_reserved_id() {
    for id in RESERVED {
        let (data, projects) = (TempDir::new().expect("data"), TempDir::new().expect("p"));
        let cwd = pinned_project(projects.path(), id);
        let state = state_at(data.path());
        assert_create_refused(&state, data.path(), json!({"name": id, "cwd": cwd})).await;
    }
}

/// Why (#14581): the id a project derives needs no pin and no `force`.
/// Test: itself.
#[tokio::test]
async fn derived_create_refuses_a_reserved_id() {
    for id in RESERVED {
        let (data, projects) = (TempDir::new().expect("data"), TempDir::new().expect("p"));
        let cwd = repo_without_owner(projects.path(), id);
        let state = state_at(data.path());
        assert_create_refused(&state, data.path(), json!({"name": id, "cwd": cwd})).await;
    }
}

/// Why (#14581): the service surface takes names the tool's format gate never
/// sees; any spelling of a reserved id is a bad request there.
/// Test: itself.
#[tokio::test]
async fn service_create_refuses_every_spelling_of_a_reserved_id() {
    let data = TempDir::new().expect("data");
    let service = MemoryService::new(state_at(data.path()));
    let before = tree(data.path());
    for name in [
        "palaces",
        "Palaces",
        "_logs_",
        "backups.git",
        "palaces/inner",
    ] {
        let body = CreatePalaceBody {
            name: name.to_string(),
            description: None,
            cwd: None,
            force: true,
        };
        match service.create_palace(body, ActivitySource::Http).await {
            Err(ServiceError::BadRequest(m)) => assert!(m.contains("is reserved"), "{m}"),
            other => panic!("{name}: expected BadRequest, got {other:?}"),
        }
    }
    assert_eq!(tree(data.path()), before, "nothing may be written");
}

/// Why (#14581): a rename makes a new folder name just as a create does.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rename_refuses_every_reserved_id() {
    let data = TempDir::new().expect("data");
    let state = state_at(data.path());
    dispatch_tool(
        &state,
        "palace_create",
        json!({"name": "work-beta", "force": true}),
    )
    .await
    .expect("create");
    for id in RESERVED {
        let (code, message) = rpc(
            &state,
            "palace_rename",
            json!({"palace_id": "work-beta", "new_id": id}),
        )
        .await
        .expect_err("must be refused");
        assert!(message.contains("is reserved"), "{message}");
        assert_eq!(code, -32006, "{message}");
        assert!(!data.path().join(id).exists(), "{id}");
        assert!(!data.path().join("palace_aliases.json").exists(), "{id}");
    }
    assert_eq!(listed(&state).await, ["work-beta"]);
}

/// Why (#14581): the rule must not reach past the reserved ids.
/// Test: itself.
#[tokio::test]
async fn ordinary_ids_are_still_created() {
    let data = TempDir::new().expect("data");
    let state = state_at(data.path());
    for id in ["acme-palaces", "palaces-2", "work-logs", "backup"] {
        let out = dispatch_tool(&state, "palace_create", json!({"name": id, "force": true}))
            .await
            .unwrap_or_else(|e| panic!("{id}: {e:#}"));
        assert_eq!(out["status"], "created", "{out}");
    }
}

/// Why (#14581): on a nested install such a palace does no harm, so it keeps
/// working and can move to another id.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_existing_palace_with_a_reserved_id_stays_usable() {
    for id in RESERVED {
        let data = TempDir::new().expect("data");
        let nested = data.path().join("palaces");
        seed_on_disk(&nested, "work-alpha");
        seed_on_disk(&nested, id);
        let state = restarted(data.path());
        assert_eq!(state.data_root, nested);
        assert!(listed(&state).await.contains(&id.to_string()));

        let again = dispatch_tool(&state, "palace_create", json!({"name": id, "force": true}))
            .await
            .expect("a create for an existing palace answers");
        assert_eq!(again["status"], "exists", "{again}");
        let note = "the made-up widget of the reserved palace test is painted green";
        dispatch_tool(
            &state,
            "memory_remember",
            json!({"palace": id, "text": note}),
        )
        .await
        .expect("write");
        let read = dispatch_tool(&state, "memory_list", json!({"palace": id}))
            .await
            .expect("read");
        assert!(read.to_string().contains(note), "{read}");

        dispatch_tool(
            &state,
            "palace_rename",
            json!({"palace_id": id, "new_id": "kept-notes"}),
        )
        .await
        .expect("rename away");
        assert_eq!(listed(&state).await, ["kept-notes", "work-alpha"]);
        let read = dispatch_tool(&state, "memory_list", json!({"palace": id}))
            .await
            .expect("the old id still answers through its alias");
        assert!(read.to_string().contains(note), "{read}");
    }
}

/// Why (#14581): after a restart a flat install that has such a palace serves
/// every palace it served before.
/// Test: itself.
#[tokio::test]
async fn a_restart_serves_every_palace_of_a_flat_install() {
    let data = TempDir::new().expect("data");
    for id in ["work-alpha", "work-beta", "palaces"] {
        seed_on_disk(data.path(), id);
    }
    let state = restarted(data.path());
    assert_eq!(listed(&state).await, ["palaces", "work-alpha", "work-beta"]);
    let health = health_of(&state).await;
    assert_eq!(health["status"], "ok", "{health}");
}

/// Why (#14581): palaces on both levels cannot all be served from one root;
/// health names those left out and the way back, and nothing is moved.
/// Test: itself.
#[tokio::test]
async fn health_is_degraded_while_palaces_are_not_served() {
    let data = TempDir::new().expect("data");
    seed_on_disk(data.path(), "work-alpha");
    seed_on_disk(data.path(), "palaces");
    seed_on_disk(&data.path().join("palaces"), "work-new");
    let state = restarted(data.path());
    let before = tree(data.path());
    let health = health_of(&state).await;
    assert_eq!(health["status"], "degraded", "{health}");
    let detail = health["detail"].as_str().expect("detail");
    assert!(detail.contains("not served: work-new"), "{detail}");
    assert!(detail.contains("stop trusty-memory"), "{detail}");
    assert_eq!(tree(data.path()), before, "nothing may be moved");
}

/// Why (#14581): with every other palace inside the folder the nested root
/// stays, and health names the one palace that root leaves out.
/// Test: itself.
#[tokio::test]
async fn health_names_the_palace_a_nested_root_leaves_out() {
    let data = TempDir::new().expect("data");
    seed_on_disk(data.path(), "palaces");
    seed_on_disk(&data.path().join("palaces"), "work-new");
    let state = restarted(data.path());
    assert_eq!(listed(&state).await, ["work-new"]);
    let health = health_of(&state).await;
    assert_eq!(health["status"], "degraded", "{health}");
    let detail = health["detail"].as_str().expect("detail");
    assert!(detail.contains("\"palaces\" is not served"), "{detail}");
}

/// Why (#14581): a nested root leaves out every palace beside it in the data
/// folder, and health must name them, not report `ok`.
/// Test: itself.
#[tokio::test]
async fn health_names_the_palaces_beside_a_nested_root() {
    let data = TempDir::new().expect("data");
    seed_on_disk(&data.path().join("palaces"), "work-new");
    seed_on_disk(data.path(), "work-alpha");
    let state = restarted(data.path());
    assert_eq!(listed(&state).await, ["work-new"]);
    let health = health_of(&state).await;
    assert_eq!(health["status"], "degraded", "{health}");
    let detail = health["detail"].as_str().expect("detail");
    assert!(detail.contains("not served: work-alpha"), "{detail}");
}
