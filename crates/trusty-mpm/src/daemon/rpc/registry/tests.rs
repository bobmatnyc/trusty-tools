//! Transport-parity contract tests for the registry RPC methods (#6288 slice 5).
//!
//! Why these are PARITY tests and not "the socket answers JSON": the slice's
//! claim is that a route reached over the socket and the same route reached over
//! HTTP give the same answer AND leave the same state behind. A test that only
//! drives the RPC side proves the method exists; it cannot fail when the two
//! transports drift, which is the failure this slice exists to prevent. So every
//! `parity_*` case builds the axum router AND the RPC router from ONE
//! `Arc<DaemonState>` and compares.
//!
//! For a WRITE route that is not enough: two calls that return equal JSON could
//! still have persisted different things, or one could have persisted nothing.
//! So each write route's case reads the store back afterwards and asserts BOTH
//! records are there — see `assert_same_after_write`'s callers.
//!
//! ## The comparison allowlist
//!
//! Server-assigned identity fields are normalised before comparing, because two
//! calls of the same code differ there by construction, not because the
//! transports disagree: `id` and `created_at` on a Deliverable/Milestone, and
//! `code`/`expires_in_seconds` on a freshly minted pairing code. Nothing else is
//! excused.
//!
//! Test: this file IS the test module for [`super`].

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;
use trusty_common::uds::server::{
    CODE_INTERNAL_ERROR, CODE_INVALID_PARAMS, CODE_METHOD_NOT_FOUND, RpcError, RpcResponse,
    RpcRouter,
};

use super::{METHODS, register};
use crate::core::paths::FrameworkPaths;
use crate::daemon::api;
use crate::daemon::error::{
    CODE_CONFLICT, CODE_NOT_FOUND, CODE_UNAVAILABLE, CODE_UPSTREAM_FAILED, DaemonError,
};
use crate::daemon::state::DaemonState;

/// One daemon state rooted at an empty temp directory, plus the directory.
///
/// Why hermetic: a developer machine with a live `overseer.toml` or a real
/// project registry would let a store read return records this suite never
/// wrote. The caller holds the `TempDir` for the test's life.
fn hermetic() -> (Arc<DaemonState>, TempDir) {
    let dir = tempfile::tempdir().expect("temp dir for hermetic DaemonState");
    let paths = FrameworkPaths::under(dir.path());
    (Arc::new(DaemonState::with_paths(&paths)), dir)
}

/// RAII guard restoring `$HOME` on drop, panic included (#6671).
///
/// A copy of `session_manager::naming_tests`'s guard rather than a shared one:
/// module-private visibility does not cross sibling module trees, and several
/// other test modules in this crate carry the same copy for the same reason.
/// Callers MUST be `#[serial_test::serial]` — the guard makes the mutation
/// reversible, not atomic, and other tests in this binary write `$HOME`.
/// Test: used by [`hermetic_isolated_home`]'s callers.
struct HomeGuard(Option<String>);

impl Drop for HomeGuard {
    fn drop(&mut self) {
        // SAFETY: paired with `#[serial_test::serial]` — no other thread reads
        // or writes the environment concurrently.
        match self.0 {
            Some(ref p) => unsafe { std::env::set_var("HOME", p) },
            None => unsafe { std::env::remove_var("HOME") },
        }
    }
}

/// [`hermetic`], plus a scratch `$HOME` for the caller's scope (#6671).
///
/// Why: a hermetic ROOT is not a hermetic REGISTRY.
/// `DaemonState::project_registry()` seeds itself from
/// `TrustyToolsConfig::load()`, which resolves
/// `~/.trusty-tools/trusty-mpm/config.yaml` through `$HOME`, so the four callers
/// below read the DEVELOPER's registered projects — they asserted
/// `project_count == 1` on a machine answering 23. Same defect #6671 reports for
/// five integration targets, here in the lib.
/// What: returns [`hermetic`]'s state and root, the scratch home, and a
/// [`HomeGuard`]. The caller binds all four, so `$HOME` is restored when the
/// test returns or panics, and restored BEFORE the scratch home is removed —
/// tuple bindings drop in reverse order, so the guard goes first.
/// Test: `parity_manager_status_agrees_across_transports`,
/// `parity_projects_registry_list_agrees_across_transports`,
/// `parity_projects_registry_register_agrees_across_transports`,
/// `rpc_projects_registry_register_rejects_a_blank_name`.
fn hermetic_isolated_home() -> (Arc<DaemonState>, TempDir, TempDir, HomeGuard) {
    let home = tempfile::tempdir().expect("scratch $HOME");
    let prior = std::env::var("HOME").ok();
    // SAFETY: serialized via `#[serial_test::serial]` on every caller.
    unsafe { std::env::set_var("HOME", home.path()) };
    let guard = HomeGuard(prior);
    let (state, dir) = hermetic();
    (state, dir, home, guard)
}

/// The RPC router this slice registers, over `state`.
fn rpc_router(state: &Arc<DaemonState>) -> RpcRouter {
    register(RpcRouter::new(), state)
}

/// Force the manager's inference seam into "no provider configured".
///
/// Why (#1523): a hermetic ROOT is not a hermetic ENVIRONMENT.
/// `ManagerInference` resolves a provider from ambient env, so a machine with
/// `OPENROUTER_API_KEY` set builds a REAL adapter, and the digest and chat cases
/// would call a live model instead of taking the degrade path they assert.
/// `set_unconfigured` is the seam that exists for exactly this, and it makes
/// both transports take the SAME leg — which is what a parity case needs.
fn without_a_provider(state: &Arc<DaemonState>) {
    state.manager_state().inference().set_unconfigured();
}

/// Drive one HTTP request through the real daemon router and decode the answer.
///
/// Why the real router rather than calling a handler directly: the parity claim
/// is about the ROUTE, so the path, the method, and the extractors all have to
/// participate — that decoding is exactly what the socket has to reproduce.
async fn http(
    state: &Arc<DaemonState>,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let request = Request::builder().method(method).uri(uri);
    let request = match body {
        Some(v) => request
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_vec(&v).expect("encode body")))
            .expect("build request"),
        None => request.body(Body::empty()).expect("build request"),
    };

    let response = api::router(Arc::clone(state))
        .oneshot(request)
        .await
        .expect("the router must answer");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read the response body");
    // A plain-text or bodyless refusal is not JSON; report it as a string (or
    // null) rather than failing the decode, so an error-parity case can still
    // compare the status.
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()))
    };
    (status, value)
}

/// Dispatch one JSON-RPC call against `router` and return the whole frame.
async fn rpc_frame(router: &RpcRouter, method: &str, params: Value) -> Value {
    let frame = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
    let response: RpcResponse = router
        .dispatch(&serde_json::to_vec(&frame).expect("encode the request frame"))
        .await;
    serde_json::to_value(response).expect("the response frame must serialise")
}

/// The `result` half of a call that must succeed.
async fn rpc_ok(router: &RpcRouter, method: &str, params: Value) -> Value {
    let frame = rpc_frame(router, method, params).await;
    assert!(
        frame.get("error").is_none(),
        "{method} must succeed, got {frame}"
    );
    frame
        .get("result")
        .cloned()
        .unwrap_or_else(|| panic!("{method} answered no result: {frame}"))
}

/// The `error` half of a call that must be refused.
async fn rpc_err(router: &RpcRouter, method: &str, params: Value) -> Value {
    let frame = rpc_frame(router, method, params).await;
    frame
        .get("error")
        .cloned()
        .unwrap_or_else(|| panic!("{method} must be refused, got {frame}"))
}

/// Assert the two transports answered the same JSON for one route.
fn assert_same(method: &str, mut http_body: Value, mut rpc_result: Value, drop_fields: &[&str]) {
    for field in drop_fields {
        if let Some(map) = http_body.as_object_mut() {
            map.remove(*field);
        }
        if let Some(map) = rpc_result.as_object_mut() {
            map.remove(*field);
        }
    }
    assert_eq!(
        http_body, rpc_result,
        "{method} must answer identically over HTTP and the socket"
    );
}

// ── The method table ─────────────────────────────────────────────────────────

/// Why: the slice-7 client swap and trusty-console will dial these names by
/// literal, with no compile-time link to the registrations. Pinning the set here
/// turns a rename into a failing assertion rather than a consumer that silently
/// reports `method_not_found`.
/// Test: this function IS the test.
#[tokio::test]
async fn rpc_router_registers_every_documented_method() {
    let (state, _dir) = hermetic();
    let router = rpc_router(&state);
    let registered: Vec<&str> = router.method_names().collect();

    let mut documented: Vec<&str> = METHODS.to_vec();
    documented.sort_unstable();

    assert_eq!(
        registered, documented,
        "the router and METHODS must name the same set"
    );
    assert_eq!(
        METHODS.len(),
        33,
        "slice 5's twenty-nine routes, step 2a's three delegation verbs and #10988's \
         project decommission; a new one needs a row in registry.rs's table too"
    );
}

/// Why: slice 5 mounted four `mpm.bus.*` methods here, and the 2026-09-05 owner
/// ruling retired them — trusty-console hosts the only event bus, and mpm
/// publishes to it through the `trusty-common` PushClient (#6849). A later slice
/// re-mounting one would put a second bus back on the socket without anyone
/// noticing, so the absence is asserted rather than left to review.
/// Test: this function IS the test.
#[tokio::test]
async fn rpc_router_serves_no_bus_method() {
    let (state, _dir) = hermetic();
    let router = rpc_router(&state);

    assert!(
        !router.method_names().any(|m| m.starts_with("mpm.bus.")),
        "no bus method may be registered: {:?}",
        router.method_names().collect::<Vec<_>>()
    );
    assert!(
        !METHODS.iter().any(|m| m.starts_with("mpm.bus.")),
        "no bus method may be documented in METHODS"
    );
    assert!(
        router.stream_names().next().is_none(),
        "this module registers no stream methods"
    );
}

/// Why the dispatch and not just the name list: a consumer that still dials a
/// retired name must get a refusal it can branch on, not a hang or a silent
/// empty result. `method_not_found` is that refusal.
/// Test: this function IS the test.
#[tokio::test]
async fn rpc_every_retired_bus_method_answers_method_not_found() {
    let (state, _dir) = hermetic();
    let router = rpc_router(&state);

    for method in [
        "mpm.bus.register",
        "mpm.bus.deregister",
        "mpm.bus.list",
        "mpm.bus.publish",
    ] {
        let error = rpc_err(&router, method, Value::Null).await;
        assert_eq!(
            error["code"],
            json!(CODE_METHOD_NOT_FOUND),
            "{method} must be refused as unknown: {error}"
        );
    }
}

/// Why: `params` is absent on a well-formed no-argument call, and a plain unit
/// struct refuses `null` — which would make every listing fail with
/// `invalid_params`. [`super::NoParams`] exists to prevent that.
/// Test: this function IS the test.
#[tokio::test]
async fn rpc_projects_list_answers_with_no_params() {
    let (state, _dir) = hermetic();
    let result = rpc_ok(&rpc_router(&state), "mpm.projects.list", Value::Null).await;
    assert!(result["projects"].is_array(), "{result}");
}

// ── Legacy `/projects*` ──────────────────────────────────────────────────────

/// Why the register calls come first: an empty registry would make the two
/// listings trivially equal, which proves nothing about the data crossing.
/// Test: this function IS the test.
#[tokio::test]
async fn parity_projects_list_agrees_across_transports() {
    let (state, dir) = hermetic();
    let a = dir.path().join("alpha");
    std::fs::create_dir_all(&a).expect("mkdir");
    state.register_project(a);

    let (status, body) = http(&state, "GET", "/projects", None).await;
    assert_eq!(status, StatusCode::OK);
    let result = rpc_ok(&rpc_router(&state), "mpm.projects.list", Value::Null).await;
    assert_eq!(
        body["projects"].as_array().map(Vec::len),
        Some(1),
        "the registration must reach the listing: {body}"
    );
    assert_same("mpm.projects.list", body, result, &[]);
}

/// A fresh git repo at `dir/name`, with `origin` set when given (#10586).
///
/// Why: `POST /projects` refuses a directory with no `origin` remote, so every
/// case that registers through it needs a real repo. `None` means git is not
/// on this runner, and the caller returns early.
fn git_repo(dir: &TempDir, name: &str, origin: Option<&str>) -> Option<std::path::PathBuf> {
    let repo = dir.path().join(name);
    std::fs::create_dir_all(&repo).expect("mkdir repo");
    let git_ok = |args: &[&str]| {
        trusty_common::git::command_in(&repo)
            .args(args)
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    };
    if !git_ok(&["init", "-q", "."]) {
        return None;
    }
    if let Some(url) = origin {
        assert!(git_ok(&["remote", "add", "origin", url]), "add origin");
    }
    Some(repo)
}

/// Why this asserts the STORE and not just the two answers: register is a write,
/// and two equal responses could both have persisted nothing.
/// Test: this function IS the test.
#[tokio::test]
// #10586: register now writes the project registry, which seeds from `$HOME`.
#[serial_test::serial]
async fn parity_projects_register_agrees_across_transports() {
    let (state, dir, _home_dir, _home) = hermetic_isolated_home();
    let Some(over_http) = git_repo(&dir, "via-http", Some("https://example.invalid/a.git")) else {
        return; // no git on this runner
    };
    let Some(over_rpc) = git_repo(&dir, "via-rpc", Some("https://example.invalid/b.git")) else {
        return;
    };

    let (status, body) = http(
        &state,
        "POST",
        "/projects",
        Some(json!({ "path": over_http })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let result = rpc_ok(
        &rpc_router(&state),
        "mpm.projects.register",
        json!({ "path": over_rpc }),
    )
    .await;

    // The two answers differ only in the path each announced, so compare the
    // shape by key set and then prove BOTH writes landed.
    assert_eq!(
        body.as_object().map(|m| m.keys().collect::<Vec<_>>()),
        result.as_object().map(|m| m.keys().collect::<Vec<_>>()),
        "both transports must answer the same ProjectInfo shape"
    );
    // #11253: register keys the map on the canonical path.
    let canonical = |p: &std::path::Path| p.canonicalize().expect("canonical repo");
    assert!(
        state.project(&canonical(&over_http)).is_some(),
        "the HTTP register must have persisted"
    );
    assert!(
        state.project(&canonical(&over_rpc)).is_some(),
        "the RPC register must have persisted the same way"
    );
}

/// #7171: `register_project_op` is the "operator points trusty-mpm at an
/// existing repo" provisioning hook — it must disable git's own background
/// maintenance/gc on that repo, the same way `ensure_base_clone` does for a
/// fresh clone.
///
/// Test: this function IS the test.
#[tokio::test]
// #10586: register now writes the project registry, which seeds from `$HOME`.
#[serial_test::serial]
async fn register_project_op_disables_git_auto_maintenance() {
    let (state, dir, _home_dir, _home) = hermetic_isolated_home();
    let Some(repo) = git_repo(&dir, "existing-repo", Some("https://example.invalid/r.git")) else {
        return; // no git on this runner
    };

    super::projects::register_project_op(&state, repo.clone())
        .await
        .expect("a repo with an origin registers");

    let get = |key: &str| {
        trusty_common::git::command_in(&repo)
            .args(["config", "--get", key])
            .output()
            .ok()
            .filter(|out| out.status.success())
            .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
    };
    assert_eq!(
        get("maintenance.auto").as_deref(),
        Some("false"),
        "register_project_op must disable maintenance.auto on the repo it registers"
    );
    assert_eq!(
        get("gc.auto").as_deref(),
        Some("0"),
        "register_project_op must disable gc.auto on the repo it registers"
    );
}

/// `tm project init` then `tm project list` on an empty `$HOME` (#10586).
///
/// Why: init posted to `/projects`, which wrote only the in-memory map, while
/// list reads registry B (`/api/v1/projects`), so list stayed empty. Red before
/// the fix: the registry answers zero projects.
/// Test: this function IS the test.
#[tokio::test]
#[serial_test::serial]
async fn project_init_then_registry_list_shows_the_project_10586() {
    let (state, dir, _home_dir, _home) = hermetic_isolated_home();
    let url = "https://example.invalid/acme/gizmo.git";
    let Some(repo) = git_repo(&dir, "gizmo", Some(url)) else {
        return; // no git on this runner
    };

    let (status, init) = http(&state, "POST", "/projects", Some(json!({ "path": repo }))).await;
    assert_eq!(status, StatusCode::OK, "{init}");
    // A second init of the same directory must not add a second record.
    let (status, _) = http(&state, "POST", "/projects", Some(json!({ "path": repo }))).await;
    assert_eq!(status, StatusCode::OK);

    let (status, list) = http(&state, "GET", "/api/v1/projects", None).await;
    assert_eq!(status, StatusCode::OK);
    let projects = list["projects"].as_array().expect("projects array");
    assert_eq!(projects.len(), 1, "init must persist one record: {list}");
    assert_eq!(projects[0]["name"], init["name"], "{list}");
    assert_eq!(projects[0]["repo_url"], url, "{list}");

    // A fresh process reads the same file: load a new registry from disk.
    let store_dir = crate::project::registry_data_dir_under(state.framework_root());
    let fresh = crate::project::ProjectRegistry::load(&store_dir)
        .await
        .expect("load registry from disk");
    let names: Vec<String> = fresh
        .list()
        .await
        .expect("list")
        .into_iter()
        .map(|p| p.name)
        .collect();
    assert_eq!(
        names,
        vec![init["name"].as_str().unwrap_or_default().to_string()]
    );
}

/// Why (#11253): one checkout reached by a symlink, a trailing slash or, on a
/// case-insensitive file system, another case must give one in-memory project,
/// one registry record and one name — the checkout's real directory name.
/// Test: this function IS the test.
#[cfg(unix)]
#[tokio::test]
#[serial_test::serial]
async fn project_init_spellings_of_one_checkout_yield_one_record_11253() {
    let (state, dir, _home_dir, _home) = hermetic_isolated_home();
    let Some(repo) = git_repo(
        &dir,
        "gizmo",
        Some("https://example.invalid/acme/gizmo.git"),
    ) else {
        return; // no git on this runner
    };
    let canonical = repo.canonicalize().expect("canonical checkout");
    let alias = dir.path().join("alias");
    std::os::unix::fs::symlink(&repo, &alias).expect("symlink");
    // The symlink goes first: before the fix it named the record `alias`.
    let mut spellings = vec![
        alias.display().to_string(),
        format!("{}/", repo.display()),
        repo.display().to_string(),
    ];
    let upper = dir.path().join("GIZMO");
    if upper.exists() {
        spellings.push(upper.display().to_string()); // case-insensitive FS only
    }
    for spelled in &spellings {
        let (status, body) = http(
            &state,
            "POST",
            "/projects",
            Some(json!({ "path": spelled })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{spelled}: {body}");
        assert_eq!(body["name"], "gizmo", "{spelled}: {body}");
        assert_eq!(body["path"], json!(canonical), "{spelled}: {body}");
    }
    let listed = state.list_projects();
    assert_eq!(listed.len(), 1, "one checkout, one project: {listed:?}");
    let (status, list) = http(&state, "GET", "/api/v1/projects", None).await;
    assert_eq!(status, StatusCode::OK);
    let names: Vec<&Value> = list["projects"]
        .as_array()
        .expect("projects array")
        .iter()
        .map(|p| &p["name"])
        .collect();
    assert_eq!(names, vec!["gizmo"], "{list}");
}

/// Why (#11253): a path that cannot be resolved is refused with the cause,
/// never registered under its raw spelling.
/// Test: this function IS the test.
#[tokio::test]
#[serial_test::serial]
async fn project_init_unresolvable_path_is_refused_11253() {
    let (state, dir, _home_dir, _home) = hermetic_isolated_home();
    let missing = dir.path().join("never-created");
    let (status, body) = http(
        &state,
        "POST",
        "/projects",
        Some(json!({ "path": missing })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.to_string().contains("could not resolve"), "{body}");
    assert!(state.list_projects().is_empty());
}

/// Why (#11253): `project info` through a symlink answers the project `init`
/// registered, under init's canonical path, over both transports.
/// Test: this function IS the test.
#[cfg(unix)]
#[tokio::test]
#[serial_test::serial]
async fn projects_current_answers_init_spelling_for_an_alias_path_11253() {
    let (state, dir, _home_dir, _home) = hermetic_isolated_home();
    let real = dir.path().join("beta");
    std::fs::create_dir_all(&real).expect("mkdir");
    let canonical = real.canonicalize().expect("canonical");
    state.register_project(canonical.clone());
    let alias = dir.path().join("beta-link");
    std::os::unix::fs::symlink(&real, &alias).expect("symlink");

    let (status, body, rpc) = current_both(&state, &alias).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["path"], json!(canonical), "{body}");
    assert_eq!(rpc.expect("rpc ok")["path"], json!(canonical));
}

/// Init with no `origin` remote is refused and writes nothing (#10586, owner
/// ruling 2026-10-31).
///
/// Test: this function IS the test.
#[tokio::test]
#[serial_test::serial]
async fn project_init_without_origin_is_refused_and_persists_nothing_10586() {
    let (state, dir, _home_dir, _home) = hermetic_isolated_home();
    let Some(repo) = git_repo(&dir, "no-origin", None) else {
        return; // no git on this runner
    };

    let (status, body) = http(&state, "POST", "/projects", Some(json!({ "path": repo }))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body["error"].as_str().is_some_and(|e| e.contains("origin")),
        "the refusal must name the missing remote: {body}"
    );
    let error = rpc_err(
        &rpc_router(&state),
        "mpm.projects.register",
        json!({ "path": repo }),
    )
    .await;
    assert_eq!(error["code"], json!(CODE_INVALID_PARAMS), "{error}");

    assert!(
        state.project(&repo).is_none(),
        "nothing in the in-memory map"
    );
    let registry = state.project_registry().await;
    assert!(
        registry.list().await.expect("list").is_empty(),
        "nothing in registry B"
    );
}

/// Init never overwrites or duplicates a record `tm projects register` wrote
/// for the same `origin` (#10586).
///
/// Test: this function IS the test.
#[tokio::test]
#[serial_test::serial]
async fn project_init_keeps_an_existing_registry_record_10586() {
    let (state, dir, _home_dir, _home) = hermetic_isolated_home();
    let url = "https://example.invalid/acme/gizmo.git";
    let Some(repo) = git_repo(&dir, "checkout-dir", Some(url)) else {
        return; // no git on this runner
    };
    let seed = json!({ "name": "gnomish", "repo_url": url, "description": "kept" });
    let (status, _) = http(&state, "POST", "/api/v1/projects", Some(seed)).await;
    assert_eq!(status, StatusCode::CREATED);

    let (status, _) = http(&state, "POST", "/projects", Some(json!({ "path": repo }))).await;
    assert_eq!(status, StatusCode::OK);

    let registry = state.project_registry().await;
    let projects = registry.list().await.expect("list");
    assert_eq!(projects.len(), 1, "{projects:?}");
    assert_eq!(projects[0].name, "gnomish");
    assert_eq!(projects[0].description.as_deref(), Some("kept"));
}

/// Init with an ssh `origin` keeps a record stored under the https form of the
/// same repo and another name (#10586 critic HIGH).
///
/// Why: the old check compared URL strings, so it missed this record, and
/// `upsert` then refused the insert on the shared `owner/repo` key: a 500
/// "project registry write failed" on every init. Red on 545160a18b.
/// Test: this function IS the test.
#[tokio::test]
#[serial_test::serial]
async fn project_init_with_ssh_origin_keeps_the_https_record_10586() {
    let (state, dir, _home_dir, _home) = hermetic_isolated_home();
    let origin = "git@github.com:Acme/Gizmo.git";
    let Some(repo) = git_repo(&dir, "checkout-dir", Some(origin)) else {
        return; // no git on this runner
    };
    let stored = "https://github.com/acme/gizmo";
    let seed = json!({ "name": "gnomish", "repo_url": stored });
    let (status, _) = http(&state, "POST", "/api/v1/projects", Some(seed)).await;
    assert_eq!(status, StatusCode::CREATED);

    let (status, body) = http(&state, "POST", "/projects", Some(json!({ "path": repo }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let registry = state.project_registry().await;
    let projects = registry.list().await.expect("list");
    assert_eq!(projects.len(), 1, "no second record: {projects:?}");
    assert_eq!(projects[0].name, "gnomish");
    assert_eq!(projects[0].repo_url, stored);
}

/// Why: #14528 — `tm project init` is a registration, so it builds the first
/// index of the checkout it is pointed at, once; a dead daemon is reported.
/// Test: this function IS the test. On the old code init sends nothing.
#[tokio::test]
#[serial_test::serial]
async fn project_init_builds_the_first_index_once_14528() {
    use crate::daemon::search_project_ensure::search_project_ensure_tests::FakeSearch;
    let (state, dir, _home_dir, _home) = hermetic_isolated_home();
    let url = "https://github.com/acme/gizmo";
    let Some(repo) = git_repo(&dir, "gizmo", Some(url)) else {
        return; // no git on this runner
    };
    let search = FakeSearch::start(&[]).await;
    let _here = search.point_here();
    for _ in 0..2 {
        let (status, body) = http(&state, "POST", "/projects", Some(json!({ "path": repo }))).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(body.get("search_index_error").is_none(), "{body}");
    }
    assert_eq!(search.builds(), 1, "{:?}", search.calls());

    let other = Some("https://github.com/acme/sprocket");
    let repo = git_repo(&dir, "sprocket", other).expect("git worked above");
    let _down = crate::secret_source::test_env::EnvVarGuard::set(
        trusty_common::search_rpc::TRUSTY_SEARCH_SOCKET_ENV,
        dir.path().join("none.sock"),
    );
    let (status, body) = http(&state, "POST", "/projects", Some(json!({ "path": repo }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let told = body["search_index_error"].as_str().unwrap_or_default();
    assert!(
        told.contains("has no search index") && told.contains("`trusty-search index "),
        "{body}"
    );
}

/// A registry write failure reaches the caller with the store's own text
/// (#10586 critic MEDIUM).
///
/// Why: the generic "project registry write failed" hid the cause. A directory
/// where `projects.json` belongs makes the locked read-modify-write fail with
/// an I/O error on every platform and as any user.
/// Test: this function IS the test.
#[tokio::test]
#[serial_test::serial]
async fn project_init_registry_write_failure_names_the_cause_10586() {
    let (state, dir, _home_dir, _home) = hermetic_isolated_home();
    let Some(repo) = git_repo(&dir, "gizmo", Some("https://github.com/acme/gizmo")) else {
        return; // no git on this runner
    };
    // Load the (empty) registry first, then break its backing file.
    let _ = state.project_registry().await;
    let store_dir = crate::project::registry_data_dir_under(state.framework_root());
    std::fs::create_dir_all(store_dir.join("projects.json")).expect("mkdir in place of the file");

    let (status, body) = http(&state, "POST", "/projects", Some(json!({ "path": repo }))).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    let error = body["error"].as_str().unwrap_or_default();
    assert!(error.contains("project registry write failed: "), "{body}");
    assert!(
        error.contains("project store"),
        "the store's own text: {body}"
    );
    // #10586: a failed write must not leave the init half-done in memory.
    assert!(
        state.project(&repo).is_none(),
        "a failed registry write must not register the project in memory"
    );
}

/// Seed a registry-B record straight into the store, bypassing the HTTP
/// route's own URL handling (#10586).
async fn seed_registry_record(state: &Arc<DaemonState>, name: &str, repo_url: &str) {
    let project: crate::project::Project = serde_json::from_value(
        json!({ "name": name, "repo_url": repo_url, "default_branch": "main" }),
    )
    .expect("project json");
    let registry = state.project_registry().await;
    registry.register(project).await.expect("seed record");
}

/// Init whose `origin` is a DIFFERENT repo that only shares `owner/repo` with a
/// stored record reports the kept record instead of silent success (#10586
/// delta critic M2).
///
/// Why: the `owner/repo` key drops the host, so `gitlab.com/acme/gizmo` matches
/// a stored `github.com/acme/gizmo`; init wrote nothing and answered a bare
/// 200. Red on 027373c6e9: no `kept_existing` in the body.
/// Test: this function IS the test.
#[tokio::test]
#[serial_test::serial]
async fn project_init_reports_the_kept_record_for_a_different_origin_10586() {
    let (state, dir, _home_dir, _home) = hermetic_isolated_home();
    let Some(repo) = git_repo(
        &dir,
        "checkout-dir",
        Some("https://gitlab.com/acme/gizmo.git"),
    ) else {
        return; // no git on this runner
    };
    let stored = "https://github.com/acme/gizmo";
    seed_registry_record(&state, "gnomish", stored).await;

    let (status, body) = http(&state, "POST", "/projects", Some(json!({ "path": repo }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["kept_existing"]["name"], "gnomish", "{body}");
    assert_eq!(body["kept_existing"]["repo_url"], stored, "{body}");

    let registry = state.project_registry().await;
    let projects = registry.list().await.expect("list");
    assert_eq!(projects.len(), 1, "no second record: {projects:?}");
    assert_eq!(projects[0].repo_url, stored);
}

/// The kept record's `repo_url` leaves the daemon with no userinfo, on both
/// transports, and a written record carries no `kept_existing` (#10586).
///
/// Why: a pre-#9124 record can still hold `https://user:token@host/o/r`, and
/// the field is shown in Telegram and the CLI.
/// Test: this function IS the test.
#[tokio::test]
#[serial_test::serial]
async fn project_init_kept_record_url_carries_no_userinfo_10586() {
    let (state, dir, _home_dir, _home) = hermetic_isolated_home();
    // Same directory name as the stored record, different origin: the name arm.
    let Some(repo) = git_repo(&dir, "gizmo", Some("https://gitlab.com/other/thing.git")) else {
        return; // no git on this runner
    };
    let token = "ghp_10586SyntheticNotARealToken";
    seed_registry_record(
        &state,
        "gizmo",
        &format!("https://octo:{token}@github.com/acme/gizmo"),
    )
    .await;

    let (status, body) = http(&state, "POST", "/projects", Some(json!({ "path": repo }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let result = rpc_ok(
        &rpc_router(&state),
        "mpm.projects.register",
        json!({ "path": repo }),
    )
    .await;
    for kept in [&body["kept_existing"], &result["kept_existing"]] {
        assert_eq!(kept["name"], "gizmo", "{kept}");
        let url = kept["repo_url"].as_str().expect("repo_url string");
        assert_eq!(url, "https://github.com/acme/gizmo");
        assert!(!url.contains(token) && !url.contains("octo") && !url.contains('@'));
    }

    let Some(fresh) = git_repo(&dir, "fresh", Some("https://github.com/acme/fresh.git")) else {
        return;
    };
    let (status, body) = http(&state, "POST", "/projects", Some(json!({ "path": fresh }))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        body.get("kept_existing").is_none(),
        "a write keeps nothing: {body}"
    );
}

/// Test: this function IS the test.
#[tokio::test]
async fn parity_projects_current_agrees_across_transports() {
    let (state, dir) = hermetic();
    let path = dir.path().join("alpha");
    std::fs::create_dir_all(&path).expect("mkdir");
    state.register_project(path.clone());

    let uri = format!("/projects/current?path={}", path.display());
    let (status, body) = http(&state, "GET", &uri, None).await;
    assert_eq!(status, StatusCode::OK);
    let result = rpc_ok(
        &rpc_router(&state),
        "mpm.projects.current",
        json!({ "path": path }),
    )
    .await;
    assert_same("mpm.projects.current", body, result, &[]);
}

/// Why: an unregistered path is this route's only failure, and the two
/// transports must agree it is a not-found rather than an empty answer.
/// Test: this function IS the test.
#[tokio::test]
async fn rpc_projects_current_unregistered_path_is_not_found() {
    let (state, dir) = hermetic();
    let path = dir.path().join("never-registered");

    let uri = format!("/projects/current?path={}", path.display());
    let (status, _) = http(&state, "GET", &uri, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let error = rpc_err(
        &rpc_router(&state),
        "mpm.projects.current",
        json!({ "path": path }),
    )
    .await;
    assert_eq!(error["code"], json!(CODE_NOT_FOUND), "{error}");
}

/// #11345: a daemon restarted over `dir`; nothing was announced to it.
fn restarted(dir: &TempDir) -> Arc<DaemonState> {
    Arc::new(DaemonState::with_paths(&FrameworkPaths::under(dir.path())))
}

/// #11345: `/projects/current` and `mpm.projects.current` for `path`; the
/// HTTP status, HTTP body and RPC outcome (result on `Ok`, error on `Err`).
async fn current_both(
    state: &Arc<DaemonState>,
    path: &std::path::Path,
) -> (StatusCode, Value, Result<Value, Value>) {
    let uri = format!("/projects/current?path={}", path.display());
    let (status, body) = http(state, "GET", &uri, None).await;
    let params = json!({ "path": path });
    let rpc = if status == StatusCode::OK {
        Ok(rpc_ok(&rpc_router(state), "mpm.projects.current", params).await)
    } else {
        Err(rpc_err(&rpc_router(state), "mpm.projects.current", params).await)
    };
    (status, body, rpc)
}

/// #11345: a checkout registered in `projects.json` by URL resolves after a
/// restart that left the in-memory map empty.
/// Test: this function IS the test.
#[tokio::test]
// The registry seeds from `$HOME`, and the URL checkout derives from it.
#[serial_test::serial]
async fn projects_current_resolves_a_url_registration_after_restart_11345() {
    let (before, dir, _home_dir, _home) = hermetic_isolated_home();
    let checkout = crate::core::repo_paths::base_clone_path("acme", "widget");
    std::fs::create_dir_all(&checkout).expect("mkdir url checkout");
    before
        .project_registry()
        .await
        .register(crate::project::Project {
            name: "widget".to_string(),
            repo_url: "https://github.com/acme/widget.git".to_string(),
            default_branch: "main".to_string(),
            stack_hint: None,
            tags: Vec::new(),
            description: None,
            gh_user: None,
            gh_account: None,
            github: None,
            commit_name: None,
            commit_email: None,
            worktree: None,
            project_key: None,
            decommissioned_at: None,
            archived_at: None,
            registered_via: None,
        })
        .await
        .expect("persist the URL row");
    drop(before);

    let (status, body, rpc) = current_both(&restarted(&dir), &checkout).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["name"], json!("widget"), "{body}");
    assert_eq!(rpc.expect("rpc ok")["name"], json!("widget"));
}

/// #11345: a checkout registered in `project-paths.json` by alias resolves
/// after a restart.
/// Test: this function IS the test.
#[tokio::test]
#[serial_test::serial]
async fn projects_current_resolves_an_alias_registration_after_restart_11345() {
    let (before, dir, _home_dir, _home) = hermetic_isolated_home();
    let aliased = dir.path().join("aliased-checkout");
    std::fs::create_dir_all(&aliased).expect("mkdir alias checkout");
    let mut aliases =
        crate::core::project_aliases::ProjectAliasStore::load(before.framework_root())
            .expect("load alias store");
    assert!(aliases.try_register("aliased", &aliased));
    aliases.save().expect("persist the alias row");
    drop(before);

    let (status, body, rpc) = current_both(&restarted(&dir), &aliased).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["name"], json!("aliased"), "{body}");
    assert_eq!(rpc.expect("rpc ok")["name"], json!("aliased"));
}

/// #11345: an unregistered directory is still a not-found, and a fresh
/// install with no `project-paths.json` at all is not an error.
/// Test: this function IS the test.
#[tokio::test]
#[serial_test::serial]
async fn projects_current_unregistered_without_alias_store_is_not_found_11345() {
    let (state, dir, _home_dir, _home) = hermetic_isolated_home();
    assert!(!state.framework_root().join("project-paths.json").exists());
    let unregistered = dir.path().join("never-registered");
    std::fs::create_dir_all(&unregistered).expect("mkdir unregistered");

    let (status, body, rpc) = current_both(&state, &unregistered).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(rpc.expect_err("rpc err")["code"], json!(CODE_NOT_FOUND));
}

/// #11345: an unreadable `project-paths.json` is an internal error on both
/// transports, never a silent not-found.
/// Test: this function IS the test.
#[tokio::test]
#[serial_test::serial]
async fn projects_current_unreadable_alias_store_is_internal_error_11345() {
    let (state, dir, _home_dir, _home) = hermetic_isolated_home();
    std::fs::create_dir_all(state.framework_root()).expect("mkdir framework root");
    std::fs::write(
        state.framework_root().join("project-paths.json"),
        "{ not json",
    )
    .expect("write corrupt alias store");
    let path = dir.path().join("anything");

    let (status, body, rpc) = current_both(&state, &path).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    assert_eq!(
        rpc.expect_err("rpc err")["code"],
        json!(CODE_INTERNAL_ERROR)
    );
}

/// #11345: a `projects.json` corrupted after the registry loaded is an
/// internal error on both transports, never a silent not-found.
/// Test: this function IS the test.
#[tokio::test]
#[serial_test::serial]
async fn projects_current_unreadable_registry_is_internal_error_11345() {
    let (state, dir, _home_dir, _home) = hermetic_isolated_home();
    // Load first; a load failure falls back to a temp registry by design.
    state.project_registry().await;
    let data_dir = crate::project::registry_data_dir_under(state.framework_root());
    std::fs::create_dir_all(&data_dir).expect("mkdir registry dir");
    std::fs::write(data_dir.join("projects.json"), "{ not json").expect("corrupt projects.json");
    let path = dir.path().join("anything");

    let (status, body, rpc) = current_both(&state, &path).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    assert_eq!(
        rpc.expect_err("rpc err")["code"],
        json!(CODE_INTERNAL_ERROR)
    );
}

/// Why serial: discovery reads `~/.claude/projects/`, and other tests in this
/// binary move `$HOME` process-wide. One landing between the two calls would
/// make the HTTP answer read a temp home and the socket answer the real one,
/// failing the comparison while proving nothing about the transports.
/// Test: this function IS the test.
#[serial_test::serial]
#[tokio::test]
async fn parity_projects_discover_agrees_across_transports() {
    let (state, _dir) = hermetic();
    let (status, body) = http(&state, "GET", "/projects/discover", None).await;
    assert_eq!(status, StatusCode::OK);
    let result = rpc_ok(&rpc_router(&state), "mpm.projects.discover", Value::Null).await;
    assert_same("mpm.projects.discover", body, result, &[]);
}

// ── Registry-B `/api/v1/projects*` ───────────────────────────────────────────

/// Register one registry-B project directly through the store.
async fn seed_project(state: &Arc<DaemonState>, name: &str) {
    let registry = state.project_registry().await;
    registry
        .register(crate::project::Project {
            name: name.to_string(),
            repo_url: format!("https://example.invalid/{name}"),
            default_branch: "main".to_string(),
            stack_hint: None,
            tags: Vec::new(),
            description: None,
            gh_user: None,
            gh_account: None,
            github: None,
            commit_name: None,
            commit_email: None,
            worktree: None,
            project_key: None,
            decommissioned_at: None,
            archived_at: None,
            registered_via: None,
        })
        .await
        .expect("seed the project registry");
}

/// Test: this function IS the test.
#[tokio::test]
// #6671: reads the project registry, which seeds from `$HOME`.
#[serial_test::serial]
async fn parity_projects_registry_list_agrees_across_transports() {
    let (state, _dir, _home_dir, _home) = hermetic_isolated_home();
    seed_project(&state, "alpha").await;

    let (status, body) = http(&state, "GET", "/api/v1/projects", None).await;
    assert_eq!(status, StatusCode::OK);
    let result = rpc_ok(
        &rpc_router(&state),
        "mpm.projects.registry.list",
        Value::Null,
    )
    .await;
    assert_eq!(body["count"], json!(1), "the seed must reach the listing");
    assert_same("mpm.projects.registry.list", body, result, &[]);
}

/// Why the store read at the end: register is a write, and this is the file the
/// registry-B surface persists to. Two equal `201` bodies would not prove either
/// call reached it.
/// Test: this function IS the test.
#[tokio::test]
// #6671: reads the project registry, which seeds from `$HOME`.
#[serial_test::serial]
async fn parity_projects_registry_register_agrees_across_transports() {
    let (state, _dir, _home_dir, _home) = hermetic_isolated_home();

    let body_for = |name: &str| {
        json!({
            "name": name,
            "repo_url": "https://example.invalid/repo",
            "description": "seeded by the parity suite",
        })
    };

    let (status, http_body) = http(
        &state,
        "POST",
        "/api/v1/projects",
        Some(body_for("via-http")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let rpc_body = rpc_ok(
        &rpc_router(&state),
        "mpm.projects.registry.register",
        body_for("via-rpc"),
    )
    .await;

    // Same record shape, differing only in the name each call chose.
    assert_same(
        "mpm.projects.registry.register",
        http_body,
        rpc_body,
        // #10530: a non-GitHub `repo_url` mints a random `local:<uuid>` key per record.
        &["name", "project_key"],
    );

    // Both writes must be in the ONE registry file.
    let registry = state.project_registry().await;
    let mut names: Vec<String> = registry
        .list()
        .await
        .expect("list the registry")
        .into_iter()
        .map(|p| p.name)
        .collect();
    names.sort();
    assert_eq!(
        names,
        vec!["via-http".to_string(), "via-rpc".to_string()],
        "both transports must have persisted into the same registry"
    );
}

/// Test: this function IS the test.
#[tokio::test]
async fn parity_projects_registry_get_agrees_across_transports() {
    let (state, _dir) = hermetic();
    seed_project(&state, "alpha").await;

    let (status, body) = http(&state, "GET", "/api/v1/projects/alpha", None).await;
    assert_eq!(status, StatusCode::OK);
    let result = rpc_ok(
        &rpc_router(&state),
        "mpm.projects.registry.get",
        json!({ "name": "alpha" }),
    )
    .await;
    assert_same("mpm.projects.registry.get", body, result, &[]);
}

/// #10988: both transports decommission through one body; each marks its own
/// project, and the reports agree apart from the name and timestamp.
/// Test: this function IS the test.
#[tokio::test]
async fn parity_projects_registry_decommission_agrees_across_transports() {
    let (state, _dir) = hermetic();
    seed_project(&state, "via-http").await;
    seed_project(&state, "via-rpc").await;

    let (status, body) = http(
        &state,
        "POST",
        "/api/v1/projects/via-http/decommission",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let result = rpc_ok(
        &rpc_router(&state),
        "mpm.projects.registry.decommission",
        json!({ "name": "via-rpc" }),
    )
    .await;
    assert!(body["project"]["decommissioned_at"].is_string(), "{body}");
    let strip = |mut v: Value| {
        let p = v["project"].as_object_mut().expect("project");
        for key in ["name", "repo_url", "project_key", "decommissioned_at"] {
            p.remove(key);
        }
        v
    };
    assert_same(
        "mpm.projects.registry.decommission",
        strip(body),
        strip(result),
        &[],
    );
    let registry = state.project_registry().await;
    for name in ["via-http", "via-rpc"] {
        assert!(registry.get(name).await.expect("row").is_decommissioned());
    }
    let (status, _) = http(&state, "POST", "/api/v1/projects/nope/decommission", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

/// Why: an unknown project is a `404` with a plain-text body over HTTP, which
/// has no JSON-RPC counterpart — the code has to carry the whole distinction.
/// Test: this function IS the test.
#[tokio::test]
async fn rpc_projects_registry_get_unknown_project_is_not_found() {
    let (state, _dir) = hermetic();

    let (status, body) = http(&state, "GET", "/api/v1/projects/nope", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(
        body,
        json!("project nope not found"),
        "the plain-text HTTP body must be unchanged by the extraction"
    );

    let error = rpc_err(
        &rpc_router(&state),
        "mpm.projects.registry.get",
        json!({ "name": "nope" }),
    )
    .await;
    assert_eq!(error["code"], json!(CODE_NOT_FOUND), "{error}");
}

/// Why two different fields: a PATCH that set the same field twice could pass
/// while one transport silently no-opped. Each call edits its own project and
/// the store is read back for both.
/// Test: this function IS the test.
#[tokio::test]
async fn parity_projects_registry_patch_agrees_across_transports() {
    let (state, _dir) = hermetic();
    seed_project(&state, "via-http").await;
    seed_project(&state, "via-rpc").await;

    let (status, http_body) = http(
        &state,
        "PATCH",
        "/api/v1/projects/via-http",
        Some(json!({ "description": "patched" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let rpc_body = rpc_ok(
        &rpc_router(&state),
        "mpm.projects.registry.patch",
        json!({ "name": "via-rpc", "description": "patched" }),
    )
    .await;
    assert_same(
        "mpm.projects.registry.patch",
        http_body,
        rpc_body,
        // #10530: a non-GitHub `repo_url` mints a random `local:<uuid>` key per record.
        &["name", "repo_url", "project_key"],
    );

    let registry = state.project_registry().await;
    for name in ["via-http", "via-rpc"] {
        let stored = registry.get(name).await.expect("the project must persist");
        assert_eq!(
            stored.description.as_deref(),
            Some("patched"),
            "{name}: the patch must be in the store, not only in the answer"
        );
    }
}

/// Why the RPC half asserts a BLANK `repo_url` and not the rename: over HTTP a
/// rename is a body `name` disagreeing with the path `name`, and the params
/// struct flattens the body around ONE `name` field — so the two can never
/// disagree on the socket, and the rename rejection is unreachable there by
/// construction rather than by a check. That is strictly stronger than the HTTP
/// guard, not weaker. What both transports CAN express is a blank required
/// field, which runs through the same validation, before the store is touched.
/// Test: this function IS the test.
#[tokio::test]
async fn rpc_projects_registry_patch_rejects_a_blank_required_field() {
    let (state, _dir) = hermetic();
    seed_project(&state, "alpha").await;

    // The HTTP-only rename guard still holds.
    let (status, _) = http(
        &state,
        "PATCH",
        "/api/v1/projects/alpha",
        Some(json!({ "name": "renamed" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, _) = http(
        &state,
        "PATCH",
        "/api/v1/projects/alpha",
        Some(json!({ "repo_url": "  " })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let error = rpc_err(
        &rpc_router(&state),
        "mpm.projects.registry.patch",
        json!({ "name": "alpha", "repo_url": "  " }),
    )
    .await;
    assert_eq!(error["code"], json!(CODE_INVALID_PARAMS), "{error}");

    let registry = state.project_registry().await;
    let stored = registry.get("alpha").await.expect("still registered");
    assert_eq!(
        stored.repo_url, "https://example.invalid/alpha",
        "a rejected patch must leave the record untouched on both paths"
    );
}

/// Why: a blank name is rejected before the store is touched on both paths.
/// Test: this function IS the test.
#[tokio::test]
// #6671: reads the project registry, which seeds from `$HOME`.
#[serial_test::serial]
async fn rpc_projects_registry_register_rejects_a_blank_name() {
    let (state, _dir, _home_dir, _home) = hermetic_isolated_home();
    let payload = json!({ "name": "   ", "repo_url": "https://example.invalid/r" });

    let (status, _) = http(&state, "POST", "/api/v1/projects", Some(payload.clone())).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let error = rpc_err(
        &rpc_router(&state),
        "mpm.projects.registry.register",
        payload,
    )
    .await;
    assert_eq!(error["code"], json!(CODE_INVALID_PARAMS), "{error}");

    let registry = state.project_registry().await;
    assert!(
        registry.list().await.expect("list").is_empty(),
        "a rejected register must leave the registry untouched on both paths"
    );
}

/// Test: this function IS the test.
#[tokio::test]
async fn parity_project_status_agrees_across_transports() {
    let (state, _dir) = hermetic();
    seed_project(&state, "alpha").await;

    let (status, body) = http(&state, "GET", "/api/v1/projects/alpha/status", None).await;
    assert_eq!(status, StatusCode::OK);
    let result = rpc_ok(
        &rpc_router(&state),
        "mpm.projects.status",
        json!({ "name": "alpha" }),
    )
    .await;
    assert_same("mpm.projects.status", body, result, &[]);
}

/// Test: this function IS the test.
#[tokio::test]
async fn rpc_project_status_unknown_project_is_not_found() {
    let (state, _dir) = hermetic();

    let (status, _) = http(&state, "GET", "/api/v1/projects/nope/status", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let error = rpc_err(
        &rpc_router(&state),
        "mpm.projects.status",
        json!({ "name": "nope" }),
    )
    .await;
    assert_eq!(error["code"], json!(CODE_NOT_FOUND), "{error}");
}

// ── Deliverables and Milestones ──────────────────────────────────────────────

/// The two fields the server assigns per record, which two calls of the same
/// code differ on by construction.
const RECORD_IDENTITY: &[&str] = &["id", "created_at"];

/// A minimal create body for a Deliverable.
fn deliverable_body(name: &str) -> Value {
    json!({ "name": name, "kind": "feature", "estimated_effort": "M" })
}

/// A minimal create body for a Milestone.
fn milestone_body(name: &str) -> Value {
    json!({ "name": name, "target_date": "2030-01-01T00:00:00Z" })
}

/// Why the store read: create is a write into the deliverable store, and two
/// equal `201` bodies would not prove either call reached it.
/// Test: this function IS the test.
#[tokio::test]
async fn parity_deliverable_create_agrees_across_transports() {
    let (state, _dir) = hermetic();

    let (status, http_body) = http(
        &state,
        "POST",
        "/api/v1/projects/alpha/deliverables",
        Some(deliverable_body("shared")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let rpc_body = rpc_ok(
        &rpc_router(&state),
        "mpm.deliverables.create",
        json!({ "project": "alpha", "name": "shared", "kind": "feature",
                "estimated_effort": "M" }),
    )
    .await;
    assert_same(
        "mpm.deliverables.create",
        http_body,
        rpc_body,
        RECORD_IDENTITY,
    );

    let mgr = state.deliverable_manager().await;
    let stored = mgr
        .deliverables_by_project("alpha")
        .await
        .expect("read the deliverable store");
    assert_eq!(
        stored.len(),
        2,
        "both transports must have persisted into the same store"
    );
}

/// Test: this function IS the test.
#[tokio::test]
async fn parity_deliverable_list_agrees_across_transports() {
    let (state, _dir) = hermetic();
    http(
        &state,
        "POST",
        "/api/v1/projects/alpha/deliverables",
        Some(deliverable_body("seeded")),
    )
    .await;

    let (status, body) = http(&state, "GET", "/api/v1/projects/alpha/deliverables", None).await;
    assert_eq!(status, StatusCode::OK);
    let result = rpc_ok(
        &rpc_router(&state),
        "mpm.deliverables.list",
        json!({ "project": "alpha" }),
    )
    .await;
    assert_eq!(
        body["deliverables"].as_array().map(Vec::len),
        Some(1),
        "the seed must reach the listing: {body}"
    );
    assert_same("mpm.deliverables.list", body, result, &[]);
}

/// Why the filter is passed explicitly: it proves the ARGUMENT survives the
/// transport change, not only the unfiltered default.
/// Test: this function IS the test.
#[tokio::test]
async fn parity_deliverable_list_status_filter_agrees_across_transports() {
    let (state, _dir) = hermetic();
    http(
        &state,
        "POST",
        "/api/v1/projects/alpha/deliverables",
        Some(deliverable_body("seeded")),
    )
    .await;

    let (status, body) = http(
        &state,
        "GET",
        "/api/v1/projects/alpha/deliverables?status=blocked",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body["deliverables"].as_array().map(Vec::len),
        Some(0),
        "the filter must exclude the proposed record: {body}"
    );
    let result = rpc_ok(
        &rpc_router(&state),
        "mpm.deliverables.list",
        json!({ "project": "alpha", "status": "blocked" }),
    )
    .await;
    assert_same("mpm.deliverables.list", body, result, &[]);
}

/// Create one Deliverable over HTTP and return its id.
async fn seed_deliverable(state: &Arc<DaemonState>, project: &str, name: &str) -> String {
    let (_, body) = http(
        state,
        "POST",
        &format!("/api/v1/projects/{project}/deliverables"),
        Some(deliverable_body(name)),
    )
    .await;
    body["id"].as_str().expect("a created id").to_string()
}

/// Test: this function IS the test.
#[tokio::test]
async fn parity_deliverable_get_agrees_across_transports() {
    let (state, _dir) = hermetic();
    let id = seed_deliverable(&state, "alpha", "seeded").await;

    let (status, body) = http(
        &state,
        "GET",
        &format!("/api/v1/projects/alpha/deliverables/{id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let result = rpc_ok(
        &rpc_router(&state),
        "mpm.deliverables.get",
        json!({ "project": "alpha", "id": id }),
    )
    .await;
    assert_same("mpm.deliverables.get", body, result, &[]);
}

/// Why two records: a patch is a write, so each transport edits its own and the
/// store is read back for both.
/// Test: this function IS the test.
#[tokio::test]
async fn parity_deliverable_patch_agrees_across_transports() {
    let (state, _dir) = hermetic();
    let via_http = seed_deliverable(&state, "alpha", "via-http").await;
    let via_rpc = seed_deliverable(&state, "alpha", "via-rpc").await;

    let (status, http_body) = http(
        &state,
        "PATCH",
        &format!("/api/v1/projects/alpha/deliverables/{via_http}"),
        Some(json!({ "status": "in-progress" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let rpc_body = rpc_ok(
        &rpc_router(&state),
        "mpm.deliverables.patch",
        json!({ "project": "alpha", "id": via_rpc, "status": "in-progress" }),
    )
    .await;
    assert_same(
        "mpm.deliverables.patch",
        http_body,
        rpc_body,
        &["id", "created_at", "name"],
    );

    let mgr = state.deliverable_manager().await;
    for id in [&via_http, &via_rpc] {
        let stored = mgr.get_deliverable(id).await.expect("the record persists");
        assert_eq!(
            stored.status,
            crate::deliverable::DeliverableStatus::InProgress,
            "{id}: the transition must be in the store, not only in the answer"
        );
    }
}

/// Why: §10.3 rejects `proposed → complete`, and that rejection runs inside the
/// same write-locked closure on both transports. It is the sharpest available
/// proof that the state machine did not move.
/// Test: this function IS the test.
#[tokio::test]
async fn rpc_deliverable_patch_rejects_an_illegal_transition() {
    let (state, _dir) = hermetic();
    let id = seed_deliverable(&state, "alpha", "seeded").await;

    let error = rpc_err(
        &rpc_router(&state),
        "mpm.deliverables.patch",
        json!({ "project": "alpha", "id": id, "status": "complete" }),
    )
    .await;
    assert_eq!(error["code"], json!(CODE_CONFLICT), "{error}");

    let mgr = state.deliverable_manager().await;
    let stored = mgr.get_deliverable(&id).await.expect("the record persists");
    assert_eq!(
        stored.status,
        crate::deliverable::DeliverableStatus::Proposed,
        "a rejected transition must leave the record untouched over the socket too"
    );
}

/// Test: this function IS the test.
#[tokio::test]
async fn rpc_deliverable_create_rejects_a_blank_name() {
    let (state, _dir) = hermetic();

    let (status, _) = http(
        &state,
        "POST",
        "/api/v1/projects/alpha/deliverables",
        Some(deliverable_body("   ")),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let error = rpc_err(
        &rpc_router(&state),
        "mpm.deliverables.create",
        json!({ "project": "alpha", "name": "   ", "kind": "feature",
                "estimated_effort": "M" }),
    )
    .await;
    assert_eq!(error["code"], json!(CODE_INVALID_PARAMS), "{error}");

    let mgr = state.deliverable_manager().await;
    assert!(
        mgr.deliverables_by_project("alpha")
            .await
            .expect("read")
            .is_empty(),
        "a rejected create must persist nothing on either path"
    );
}

/// Test: this function IS the test.
#[tokio::test]
async fn rpc_deliverable_get_wrong_project_is_not_found() {
    let (state, _dir) = hermetic();
    let id = seed_deliverable(&state, "alpha", "seeded").await;

    let (status, _) = http(
        &state,
        "GET",
        &format!("/api/v1/projects/beta/deliverables/{id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let error = rpc_err(
        &rpc_router(&state),
        "mpm.deliverables.get",
        json!({ "project": "beta", "id": id }),
    )
    .await;
    assert_eq!(error["code"], json!(CODE_NOT_FOUND), "{error}");
}

/// Test: this function IS the test.
#[tokio::test]
async fn parity_milestone_create_agrees_across_transports() {
    let (state, _dir) = hermetic();

    let (status, http_body) = http(
        &state,
        "POST",
        "/api/v1/projects/alpha/milestones",
        Some(milestone_body("shared")),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let rpc_body = rpc_ok(
        &rpc_router(&state),
        "mpm.milestones.create",
        json!({ "project": "alpha", "name": "shared",
                "target_date": "2030-01-01T00:00:00Z" }),
    )
    .await;
    assert_same(
        "mpm.milestones.create",
        http_body,
        rpc_body,
        RECORD_IDENTITY,
    );

    let mgr = state.deliverable_manager().await;
    assert_eq!(
        mgr.milestones_by_project("alpha")
            .await
            .expect("read the milestone store")
            .len(),
        2,
        "both transports must have persisted into the same store"
    );
}

/// Test: this function IS the test.
#[tokio::test]
async fn parity_milestone_list_agrees_across_transports() {
    let (state, _dir) = hermetic();
    http(
        &state,
        "POST",
        "/api/v1/projects/alpha/milestones",
        Some(milestone_body("seeded")),
    )
    .await;

    let (status, body) = http(&state, "GET", "/api/v1/projects/alpha/milestones", None).await;
    assert_eq!(status, StatusCode::OK);
    let result = rpc_ok(
        &rpc_router(&state),
        "mpm.milestones.list",
        json!({ "project": "alpha" }),
    )
    .await;
    assert_eq!(
        body["milestones"].as_array().map(Vec::len),
        Some(1),
        "{body}"
    );
    assert_same("mpm.milestones.list", body, result, &[]);
}

/// Create one Milestone over HTTP and return its id.
async fn seed_milestone(state: &Arc<DaemonState>, project: &str, name: &str) -> String {
    let (_, body) = http(
        state,
        "POST",
        &format!("/api/v1/projects/{project}/milestones"),
        Some(milestone_body(name)),
    )
    .await;
    body["id"].as_str().expect("a created id").to_string()
}

/// Test: this function IS the test.
#[tokio::test]
async fn parity_milestone_get_agrees_across_transports() {
    let (state, _dir) = hermetic();
    let id = seed_milestone(&state, "alpha", "seeded").await;

    let (status, body) = http(
        &state,
        "GET",
        &format!("/api/v1/projects/alpha/milestones/{id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let result = rpc_ok(
        &rpc_router(&state),
        "mpm.milestones.get",
        json!({ "project": "alpha", "id": id }),
    )
    .await;
    assert_same("mpm.milestones.get", body, result, &[]);
}

/// Test: this function IS the test.
#[tokio::test]
async fn parity_milestone_patch_agrees_across_transports() {
    let (state, _dir) = hermetic();
    let via_http = seed_milestone(&state, "alpha", "via-http").await;
    let via_rpc = seed_milestone(&state, "alpha", "via-rpc").await;

    let (status, http_body) = http(
        &state,
        "PATCH",
        &format!("/api/v1/projects/alpha/milestones/{via_http}"),
        Some(json!({ "description": "patched" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let rpc_body = rpc_ok(
        &rpc_router(&state),
        "mpm.milestones.patch",
        json!({ "project": "alpha", "id": via_rpc, "description": "patched" }),
    )
    .await;
    assert_same(
        "mpm.milestones.patch",
        http_body,
        rpc_body,
        &["id", "created_at", "name"],
    );

    let mgr = state.deliverable_manager().await;
    for id in [&via_http, &via_rpc] {
        let stored = mgr.get_milestone(id).await.expect("the record persists");
        assert_eq!(
            stored.description, "patched",
            "{id}: the patch must be in the store, not only in the answer"
        );
    }
}

// ── L3 manager ───────────────────────────────────────────────────────────────

/// Test: this function IS the test.
#[tokio::test]
async fn parity_manager_version_agrees_across_transports() {
    let (state, _dir) = hermetic();
    let (status, body) = http(&state, "GET", "/api/v1/manager/version", None).await;
    assert_eq!(status, StatusCode::OK);
    let result = rpc_ok(&rpc_router(&state), "mpm.manager.version", Value::Null).await;
    assert_same("mpm.manager.version", body, result, &[]);
}

/// Test: this function IS the test.
#[tokio::test]
// #6671: reads the project registry, which seeds from `$HOME`.
#[serial_test::serial]
async fn parity_manager_status_agrees_across_transports() {
    let (state, _dir, _home_dir, _home) = hermetic_isolated_home();
    seed_project(&state, "alpha").await;

    let (status, body) = http(&state, "GET", "/api/v1/manager/status", None).await;
    assert_eq!(status, StatusCode::OK);
    let result = rpc_ok(&rpc_router(&state), "mpm.manager.status", Value::Null).await;
    assert_eq!(body["project_count"], json!(1), "{body}");
    assert_same("mpm.manager.status", body, result, &[]);
}

/// Why the HTTP status is 503 and the RPC call still succeeds: the degrade leg
/// carries a COMPLETE body — the deterministic narrative plus the rollup — which
/// a JSON-RPC error frame cannot hold. Over the socket the body is the result,
/// and the `error` field already on it carries the distinction. This asserts
/// both halves of that claim at once.
/// Test: this function IS the test.
#[tokio::test]
async fn parity_manager_digest_agrees_across_transports() {
    let (state, _dir) = hermetic();
    without_a_provider(&state);

    let (status, body) = http(&state, "GET", "/api/v1/manager/digest", None).await;
    assert_eq!(
        status,
        StatusCode::SERVICE_UNAVAILABLE,
        "with the provider forced off, this is the degrade leg"
    );
    let result = rpc_ok(&rpc_router(&state), "mpm.manager.digest", Value::Null).await;
    assert_eq!(
        result["error"],
        json!("inference_unavailable"),
        "the body must carry the distinction the status carried: {result}"
    );
    assert_same("mpm.manager.digest", body, result, &[]);
}

/// Test: this function IS the test.
#[tokio::test]
async fn rpc_manager_digest_rejects_a_malformed_scope() {
    let (state, _dir) = hermetic();

    let (status, _) = http(&state, "GET", "/api/v1/manager/digest?scope=nonsense", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let error = rpc_err(
        &rpc_router(&state),
        "mpm.manager.digest",
        json!({ "scope": "nonsense" }),
    )
    .await;
    assert_eq!(error["code"], json!(CODE_INVALID_PARAMS), "{error}");
}

/// Test: this function IS the test.
#[tokio::test]
async fn rpc_manager_digest_unknown_project_is_not_found() {
    let (state, _dir) = hermetic();

    let (status, _) = http(
        &state,
        "GET",
        "/api/v1/manager/digest?scope=project:nope",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let error = rpc_err(
        &rpc_router(&state),
        "mpm.manager.digest",
        json!({ "scope": "project:nope" }),
    )
    .await;
    assert_eq!(error["code"], json!(CODE_NOT_FOUND), "{error}");
}

/// Why the no-provider leg is the comparable one: with the seam forced off both
/// transports take the same 503 path, and no live model is called from a unit
/// suite.
/// Test: this function IS the test.
#[tokio::test]
async fn parity_manager_chat_agrees_across_transports() {
    let (state, _dir) = hermetic();
    without_a_provider(&state);
    let payload = json!({ "conversation_key": "k", "message": "hello" });

    let (status, body) = http(
        &state,
        "POST",
        "/api/v1/manager/chat",
        Some(payload.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["error"], json!("inference_unavailable"), "{body}");

    let error = rpc_err(&rpc_router(&state), "mpm.manager.chat", payload).await;
    assert_eq!(
        error["code"],
        json!(CODE_UNAVAILABLE),
        "the socket must report the same class the 503 did: {error}"
    );
}

/// Test: this function IS the test.
#[tokio::test]
async fn rpc_manager_chat_rejects_a_blank_conversation_key() {
    let (state, _dir) = hermetic();
    let payload = json!({ "conversation_key": "  ", "message": "hello" });

    let (status, body) = http(
        &state,
        "POST",
        "/api/v1/manager/chat",
        Some(payload.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body["error"],
        json!("invalid_request"),
        "the typed HTTP error body must be unchanged by the extraction: {body}"
    );

    let error = rpc_err(&rpc_router(&state), "mpm.manager.chat", payload).await;
    assert_eq!(error["code"], json!(CODE_INVALID_PARAMS), "{error}");
}

/// Test: this function IS the test.
#[tokio::test]
async fn parity_manager_route_task_agrees_across_transports() {
    let (state, _dir) = hermetic();
    let payload = json!({ "text": "fix the parser" });

    let (status, body) = http(
        &state,
        "POST",
        "/api/v1/manager/route-task",
        Some(payload.clone()),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "an empty registry is an advisory 200"
    );
    let result = rpc_ok(&rpc_router(&state), "mpm.manager.route_task", payload).await;
    assert_same("mpm.manager.route_task", body, result, &[]);
}

/// Test: this function IS the test.
#[tokio::test]
async fn rpc_manager_route_task_rejects_blank_text() {
    let (state, _dir) = hermetic();
    let payload = json!({ "text": "   " });

    let (status, body) = http(
        &state,
        "POST",
        "/api/v1/manager/route-task",
        Some(payload.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], json!("invalid_request"), "{body}");

    let error = rpc_err(&rpc_router(&state), "mpm.manager.route_task", payload).await;
    assert_eq!(error["code"], json!(CODE_INVALID_PARAMS), "{error}");
}

/// Why the propose leg and not the confirm leg: `confirm: false` is the arm that
/// must execute NOTHING, and proving both transports take it is what shows the
/// mutation gate did not move into a handler.
/// Test: this function IS the test.
#[tokio::test]
async fn parity_manager_act_propose_agrees_across_transports() {
    let (state, _dir) = hermetic();
    let payload = json!({
        "conversation_key": "k",
        "action": { "type": "summarize", "session": "s" },
    });

    let (status, body) = http(&state, "POST", "/api/v1/manager/act", Some(payload.clone())).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], json!("proposed"), "{body}");
    let result = rpc_ok(&rpc_router(&state), "mpm.manager.act", payload).await;
    assert_same("mpm.manager.act", body, result, &[]);
}

/// Test: this function IS the test.
#[tokio::test]
async fn rpc_manager_act_rejects_a_blank_conversation_key() {
    let (state, _dir) = hermetic();
    let payload = json!({
        "conversation_key": "  ",
        "action": { "type": "summarize", "session": "s" },
    });

    let (status, body) = http(&state, "POST", "/api/v1/manager/act", Some(payload.clone())).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], json!("invalid_request"), "{body}");

    let error = rpc_err(&rpc_router(&state), "mpm.manager.act", payload).await;
    assert_eq!(error["code"], json!(CODE_INVALID_PARAMS), "{error}");
}

// ── Pairing ──────────────────────────────────────────────────────────────────

/// Why `code` and `expires_in_seconds` are dropped: each call mints a fresh
/// six-character code, and the TTL is measured from the mint. The SHAPE is what
/// the two transports must agree on.
/// Test: this function IS the test.
#[tokio::test]
async fn parity_pair_request_agrees_across_transports() {
    let (state, _dir) = hermetic();

    let (status, body) = http(&state, "POST", "/pair/request", None).await;
    assert_eq!(status, StatusCode::OK);
    let result = rpc_ok(&rpc_router(&state), "mpm.pair.request", Value::Null).await;
    assert!(
        body["code"].as_str().is_some_and(|c| !c.is_empty()),
        "the HTTP call must mint a code: {body}"
    );
    assert!(
        result["code"].as_str().is_some_and(|c| !c.is_empty()),
        "the RPC call must mint one too: {result}"
    );
    assert_same("mpm.pair.request", body, result, &["code"]);
}

/// Why the code is minted first and used twice: the second confirm must fail —
/// a pairing code is one-time — so this proves the socket call really consumed
/// the same single-use code the HTTP call would have.
/// Test: this function IS the test.
#[tokio::test]
async fn parity_pair_confirm_agrees_across_transports() {
    let (state, _dir) = hermetic();

    let (_, minted) = http(&state, "POST", "/pair/request", None).await;
    let code = minted["code"].as_str().expect("a minted code").to_string();

    let result = rpc_ok(
        &rpc_router(&state),
        "mpm.pair.confirm",
        json!({ "code": code, "chat_id": 4242 }),
    )
    .await;
    assert_eq!(result["success"], json!(true), "{result}");
    assert_eq!(result["chat_id"], json!(4242), "{result}");

    // The store, not just the answer.
    let (_, status_body) = http(&state, "GET", "/pair/status", None).await;
    assert_eq!(status_body["paired"], json!(true), "{status_body}");
    assert_eq!(status_body["chat_id"], json!(4242), "{status_body}");

    // The same code a second time is refused, over HTTP, in the same body shape.
    let (status, second) = http(
        &state,
        "POST",
        "/pair/confirm",
        Some(json!({ "code": code, "chat_id": 9 })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "the refusal is in the body, not the status"
    );
    assert_eq!(second["success"], json!(false), "{second}");
}

/// Why the refusal is asserted as a BODY and not an error frame: the route has
/// always reported a bad code inside a `200`, so a bot can tell "your code was
/// wrong" from "the daemon is unreachable". Turning it into an RPC error would
/// erase that distinction for a socket caller.
/// Test: this function IS the test.
#[tokio::test]
async fn rpc_pair_confirm_rejects_a_bad_code_in_the_body() {
    let (state, _dir) = hermetic();

    let (status, body) = http(
        &state,
        "POST",
        "/pair/confirm",
        Some(json!({ "code": "ZZZZZZ", "chat_id": 1 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let result = rpc_ok(
        &rpc_router(&state),
        "mpm.pair.confirm",
        json!({ "code": "ZZZZZZ", "chat_id": 1 }),
    )
    .await;
    assert_eq!(result["success"], json!(false), "{result}");
    assert_eq!(
        result["error"],
        json!("invalid or expired code"),
        "the reason must cross the socket verbatim: {result}"
    );
    assert_same("mpm.pair.confirm", body, result, &[]);
}

/// Test: this function IS the test.
#[tokio::test]
async fn parity_pair_status_agrees_across_transports() {
    let (state, _dir) = hermetic();

    let (status, body) = http(&state, "GET", "/pair/status", None).await;
    assert_eq!(status, StatusCode::OK);
    let result = rpc_ok(&rpc_router(&state), "mpm.pair.status", Value::Null).await;
    assert_eq!(body["paired"], json!(false), "{body}");
    assert_same("mpm.pair.status", body, result, &[]);
}

/// Why the pairing is established first: a reset against an unpaired daemon
/// would answer `{ reset: true }` either way, proving nothing.
/// Test: this function IS the test.
#[tokio::test]
async fn parity_pair_reset_agrees_across_transports() {
    let (state, _dir) = hermetic();
    let (_, minted) = http(&state, "POST", "/pair/request", None).await;
    let code = minted["code"].as_str().expect("a minted code").to_string();
    http(
        &state,
        "POST",
        "/pair/confirm",
        Some(json!({ "code": code, "chat_id": 7 })),
    )
    .await;

    let result = rpc_ok(&rpc_router(&state), "mpm.pair.reset", Value::Null).await;
    assert_eq!(result, json!({ "reset": true }), "{result}");

    let (_, after) = http(&state, "GET", "/pair/status", None).await;
    assert_eq!(
        after["paired"],
        json!(false),
        "the reset must clear the binding, not only answer: {after}"
    );

    // And the HTTP verb answers identically against an already-clear daemon.
    let (status, body) = http(&state, "POST", "/pair/reset", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_same("mpm.pair.reset", body, result, &[]);
}

// ── Delegation query ─────────────────────────────────────────────────────────

/// A dispatch payload the guard would send for an unisolated subagent.
fn dispatch_payload(cwd: &std::path::Path, tool_use_id: &str) -> Value {
    json!({
        "cwd": cwd.display().to_string(),
        "tool": "Task",
        "tool_use_id": tool_use_id,
        "input": { "subagent_type": "rust-engineer" }
    })
}

/// Why two different session ids and two different `tool_use_id`s: the route
/// answers AND claims in one critical section, so reusing either would let the
/// second call see the first's own claim and change the answer for reasons that
/// have nothing to do with the transport.
/// Test: this function IS the test.
#[tokio::test]
async fn parity_delegation_shared_tree_dispatch_agrees_across_transports() {
    let (state, dir) = hermetic();
    let a = uuid::Uuid::new_v4().to_string();
    let b = uuid::Uuid::new_v4().to_string();
    let tree_http = dir.path().join("tree-http");
    let tree_rpc = dir.path().join("tree-rpc");

    let (status, body) = http(
        &state,
        "POST",
        &format!("/api/v1/sessions/{a}/delegations/shared-tree-dispatch"),
        Some(json!({ "payload": dispatch_payload(&tree_http, "tu-http") })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let mut params = json!({ "id": b });
    params["payload"] = dispatch_payload(&tree_rpc, "tu-rpc");
    let result = rpc_ok(
        &rpc_router(&state),
        "mpm.delegation.shared_tree_dispatch",
        params,
    )
    .await;

    assert_eq!(
        body["claimed"],
        json!(true),
        "an empty tree must be claimed over HTTP: {body}"
    );
    assert_same("mpm.delegation.shared_tree_dispatch", body, result, &[]);
}

/// Test: this function IS the test.
#[tokio::test]
async fn parity_delegation_granted_worktree_agrees_across_transports() {
    let (state, dir) = hermetic();
    let a = uuid::Uuid::new_v4().to_string();
    let b = uuid::Uuid::new_v4().to_string();
    let tree_http = dir.path().join("granted-http");
    let tree_rpc = dir.path().join("granted-rpc");

    let mut http_payload = dispatch_payload(&tree_http, "tu-http");
    http_payload["input"]["isolation"] = json!("worktree");
    let mut rpc_payload = dispatch_payload(&tree_rpc, "tu-rpc");
    rpc_payload["input"]["isolation"] = json!("worktree");

    let (status, body) = http(
        &state,
        "POST",
        &format!("/api/v1/sessions/{a}/delegations/granted-worktree"),
        Some(json!({ "payload": http_payload })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let mut params = json!({ "id": b });
    params["payload"] = rpc_payload;
    let result = rpc_ok(
        &rpc_router(&state),
        "mpm.delegation.granted_worktree",
        params,
    )
    .await;
    assert_same("mpm.delegation.granted_worktree", body, result, &[]);
}

/// Why: a malformed session id is a `400` over HTTP, and the guard reads a
/// coded refusal differently from an empty answer — the two must not collapse.
/// Test: this function IS the test.
#[tokio::test]
async fn rpc_delegation_rejects_a_malformed_session_id() {
    let (state, dir) = hermetic();

    let (status, _) = http(
        &state,
        "POST",
        "/api/v1/sessions/not-a-uuid/delegations/shared-tree-dispatch",
        Some(json!({ "payload": dispatch_payload(dir.path(), "tu") })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let mut params = json!({ "id": "not-a-uuid" });
    params["payload"] = dispatch_payload(dir.path(), "tu");
    let error = rpc_err(
        &rpc_router(&state),
        "mpm.delegation.shared_tree_dispatch",
        params,
    )
    .await;
    assert_eq!(error["code"], json!(CODE_INVALID_PARAMS), "{error}");
}

// ── Error mapping, both ways ─────────────────────────────────────────────────

/// Why this pins the enum to the status table rather than testing one route: a
/// code derived from a status is only trustworthy while the derivation stays
/// total. A new [`DaemonError`] variant that forgets its row lands on the
/// catch-all, and the catch-all is what this asserts against.
/// Test: this function IS the test.
#[test]
fn rpc_error_codes_track_http_statuses_for_this_slice() {
    // The `DaemonError` classes this slice's routes actually raise.
    for (error, expected) in [
        (
            DaemonError::InvalidRequest("bad".into()),
            CODE_INVALID_PARAMS,
        ),
        (DaemonError::NotFound("gone".into()), CODE_NOT_FOUND),
        (
            DaemonError::ServiceUnavailable("no provider".into()),
            CODE_UNAVAILABLE,
        ),
        (
            DaemonError::UpstreamFailed("provider erred".into()),
            CODE_UPSTREAM_FAILED,
        ),
        (
            DaemonError::InvalidTransition {
                from: "proposed".into(),
                to: "complete".into(),
                allowed: vec!["in-progress".into()],
            },
            CODE_CONFLICT,
        ),
        (
            DaemonError::DeliverableNotFound { id: "d".into() },
            CODE_NOT_FOUND,
        ),
        (
            DaemonError::MilestoneNotFound { id: "m".into() },
            CODE_NOT_FOUND,
        ),
    ] {
        let message = error.to_string();
        let rpc: RpcError = error.into();
        assert_eq!(rpc.code, expected, "{message}");
        assert_eq!(
            rpc.message, message,
            "the message must cross verbatim so a parity assertion means something"
        );
    }
}

// ── Step 2a: the delegation listing and both repair verbs (#6288) ────────────

/// Drive one HTTP request carrying extra headers through the real router.
///
/// Why: the repair routes read their caller session from a header, so the
/// parity cases need to send one; [`http`] sends none.
async fn http_with_headers(
    state: &Arc<DaemonState>,
    method: &str,
    uri: &str,
    headers: &[(&str, String)],
) -> (StatusCode, Value) {
    let mut request = Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        request = request.header(*name, value.as_str());
    }
    let request = request.body(Body::empty()).expect("build request");
    let response = api::router(Arc::clone(state))
        .oneshot(request)
        .await
        .expect("the router must answer");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read the response body");
    let value = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
    (status, value)
}

/// One running `version-control` record owned by `owner`, keyed by `agent_id`.
fn live_record(
    state: &DaemonState,
    owner: crate::core::session::SessionId,
    agent_id: &str,
) -> crate::core::agent::Delegation {
    let mut d = crate::core::agent::Delegation::observed(
        owner,
        "version-control",
        "task",
        Some(format!("toolu-{agent_id}")),
    );
    d.agent_id = Some(agent_id.to_string());
    state.upsert_delegation(d.clone());
    d
}

/// An Active session record for `id`, so a record it owns reads as live.
fn active_owner(state: &DaemonState) -> crate::core::session::SessionId {
    use crate::core::session::{ControlModel, Session, SessionId};
    let id = SessionId(uuid::Uuid::new_v4());
    state.register_session(Session::new(id, "/repo", ControlModel::Tmux, None));
    id
}

/// The header the HTTP repair routes read the caller from before #8531.
fn caller_header(session: crate::core::session::SessionId) -> (&'static str, String) {
    ("x-tm-caller-session", session.0.to_string())
}

/// #8531, the issue's acceptance case: a request that carries the owner's
/// session id but comes from a process outside the owner's process tree is
/// refused — on HTTP, where the id rides the old header, and on the socket,
/// where it rides the old `caller_session` param. Before #8531 both ended
/// the owner's live record.
/// Test: this function IS the test.
#[tokio::test]
async fn an_asserted_owner_session_id_is_refused_on_both_transports_8531() {
    let (state, _dir) = hermetic();
    let owner = active_owner(&state);
    live_record(&state, owner, "i-http");
    live_record(&state, owner, "i-rpc");

    let (status, body) = http_with_headers(
        &state,
        "POST",
        "/api/v1/delegations/i-http/repair",
        &[("x-tm-caller-session", owner.0.to_string())],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["outcome"], json!("refused"), "HTTP: {body}");

    let result = rpc_ok(
        &rpc_router(&state),
        "mpm.delegation.repair",
        json!({ "agent_id": "i-rpc", "caller_session": owner.0.to_string() }),
    )
    .await;
    assert_eq!(result["outcome"], json!("refused"), "socket: {result}");

    assert!(
        state
            .all_delegations()
            .iter()
            .all(|d| d.status == crate::core::agent::DelegationStatus::Running),
        "an asserted owner id ends no record"
    );
}

/// Why: the listing is read-only, so both transports can list the SAME record
/// and must return the same view. `age_secs` is measured at each call, so it is
/// the one field excused.
/// Test: this function IS the test.
#[tokio::test]
async fn parity_delegation_list_agrees_across_transports() {
    let (state, _dir) = hermetic();
    let owner = crate::core::session::SessionId(uuid::Uuid::new_v4());
    let mut d = crate::core::agent::Delegation::observed(
        owner,
        "rust-engineer",
        "task",
        Some("toolu-list".into()),
    );
    d.cwd = Some(std::path::PathBuf::from("/repo"));
    state.upsert_delegation(d.clone());

    let (status, mut body) = http(&state, "GET", "/api/v1/delegations?cwd=/repo", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let mut result = rpc_ok(
        &rpc_router(&state),
        "mpm.delegation.list",
        json!({ "cwd": "/repo" }),
    )
    .await;

    for listing in [&mut body, &mut result] {
        for record in listing["records"].as_array_mut().expect("records") {
            record.as_object_mut().expect("record").remove("age_secs");
        }
    }
    assert_eq!(
        body["records"][0]["delegation_id"],
        json!(d.id.0.to_string())
    );
    assert_same("mpm.delegation.list", body, result, &[]);
}

/// Why: HTTP refuses a listing with no `?cwd=` as a 400; the socket must
/// refuse too rather than list some default directory.
/// Test: this function IS the test.
#[tokio::test]
async fn rpc_delegation_list_requires_a_cwd() {
    let (state, _dir) = hermetic();
    let (status, _) = http(&state, "GET", "/api/v1/delegations", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let error = rpc_err(&rpc_router(&state), "mpm.delegation.list", json!({})).await;
    assert_eq!(error["code"], json!(CODE_INVALID_PARAMS), "{error}");
}

/// Why: #8531 — neither the old header on HTTP nor the old `caller_session`
/// param on the socket establishes anyone. The two must reach the same
/// verdict for a stranger, an anonymous caller, and the owner's asserted id,
/// or one transport is a way around the #8257 owner ruling.
/// Test: this function IS the test.
#[tokio::test]
async fn parity_delegation_repair_agrees_across_transports() {
    let (state, _dir) = hermetic();
    let owner = active_owner(&state);
    live_record(&state, owner, "a-http");
    live_record(&state, owner, "a-rpc");
    let router = rpc_router(&state);
    let stranger = crate::core::session::SessionId(uuid::Uuid::new_v4());

    for caller in [Some(stranger), None, Some(owner)] {
        let headers: Vec<_> = caller.map(caller_header).into_iter().collect();
        let (status, body) = http_with_headers(
            &state,
            "POST",
            "/api/v1/delegations/a-http/repair",
            &headers,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");

        let mut params = json!({ "agent_id": "a-rpc" });
        if let Some(c) = caller {
            params["caller_session"] = json!(c.0.to_string());
        }
        let result = rpc_ok(&router, "mpm.delegation.repair", params).await;

        // #8531: an asserted id, the owner's included, establishes nobody.
        assert_eq!(
            body["outcome"],
            json!("refused"),
            "caller {caller:?} must be refused: {body}"
        );
        // #8531: each reason names its own transport's missing proof.
        assert_same("mpm.delegation.repair", body, result, &["reason"]);
    }
}

/// Why: the by-id form is the only address a type-matched record has (#8257),
/// and it parses the id before anything else — both answers must agree.
/// Test: this function IS the test.
#[tokio::test]
async fn parity_delegation_repair_by_id_agrees_across_transports() {
    let (state, _dir) = hermetic();
    let owner = active_owner(&state);
    let over_http = live_record(&state, owner, "b-http");
    let over_rpc = live_record(&state, owner, "b-rpc");

    let (status, body) = http_with_headers(
        &state,
        "POST",
        &format!("/api/v1/delegations/by-id/{}/repair", over_http.id.0),
        &[caller_header(owner)],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let result = rpc_ok(
        &rpc_router(&state),
        "mpm.delegation.repair_by_id",
        json!({
            "delegation_id": over_rpc.id.0.to_string(),
            "caller_session": owner.0.to_string(),
        }),
    )
    .await;
    // #8531: the owner's asserted id is refused on both transports.
    assert_eq!(body["outcome"], json!("refused"), "{body}");
    // #8531: each reason names its own transport's missing proof.
    assert_same("mpm.delegation.repair_by_id", body, result, &["reason"]);
}

/// Why: a malformed id is a 400 over HTTP; the socket must refuse with the
/// matching code and the same message, never attempt a repair.
/// Test: this function IS the test.
#[tokio::test]
async fn rpc_delegation_repair_by_id_rejects_a_malformed_id() {
    let (state, _dir) = hermetic();
    let (status, body) = http(
        &state,
        "POST",
        "/api/v1/delegations/by-id/not-a-uuid/repair",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let error = rpc_err(
        &rpc_router(&state),
        "mpm.delegation.repair_by_id",
        json!({ "delegation_id": "not-a-uuid" }),
    )
    .await;
    assert_eq!(error["code"], json!(CODE_INVALID_PARAMS), "{error}");
    assert_eq!(
        error["message"], body["error"],
        "the message crosses verbatim"
    );
}

/// Why (the Fail-Open Check): the socket has no header, so a caller param that
/// is not text is the new failure branch. It must establish nobody — the live
/// record stays, as it does for a header that is not text.
/// Test: this function IS the test.
#[tokio::test]
async fn rpc_delegation_repair_caller_that_is_not_text_is_unestablished() {
    let (state, _dir) = hermetic();
    let owner = active_owner(&state);
    live_record(&state, owner, "c-live");

    for caller in [
        json!(42),
        json!({ "session": owner.0.to_string() }),
        json!([owner.0.to_string()]),
    ] {
        let result = rpc_ok(
            &rpc_router(&state),
            "mpm.delegation.repair",
            json!({ "agent_id": "c-live", "caller_session": caller }),
        )
        .await;
        assert_eq!(result["outcome"], json!("refused"), "{caller}: {result}");
    }
    assert_eq!(
        state.all_delegations()[0].status,
        crate::core::agent::DelegationStatus::Running,
        "a refused repair writes nothing"
    );
}

/// The stored `registered_via` of `name`, read through `GET /api/v1/projects`.
async fn listed_origin(state: &Arc<DaemonState>, name: &str) -> Value {
    let (status, list) = http(state, "GET", "/api/v1/projects", None).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let row = list["projects"]
        .as_array()
        .and_then(|rows| rows.iter().find(|p| p["name"] == name).cloned())
        .unwrap_or_else(|| panic!("{name} is listed: {list}"));
    row.get("registered_via").cloned().unwrap_or(Value::Null)
}

/// AC 1 and AC 4 (#12216): `POST /api/v1/projects` (`tm projects register`)
/// writes `explicit`, and `POST /projects` (`tm project init`) upgrades an
/// `auto` row it keeps to `explicit`.
/// Test: this function IS the test.
#[tokio::test]
// #6671: reads the project registry, which seeds from `$HOME`.
#[serial_test::serial]
async fn explicit_routes_record_explicit_origin_12216() {
    let (state, dir, _home_dir, _home) = hermetic_isolated_home();
    let url = "https://example.invalid/acme/gizmo.git";
    let Some(repo) = git_repo(&dir, "gizmo", Some(url)) else {
        return; // no git on this runner
    };
    // An `auto` row for the checkout, as a session start would leave it.
    let store_dir = crate::project::registry_data_dir_under(state.framework_root());
    std::fs::create_dir_all(&store_dir).expect("mkdir registry");
    let auto_row = json!({ "projects": { "gizmo": {
        "name": "gizmo", "repo_url": url, "default_branch": "main",
        "registered_via": "auto",
    }}});
    std::fs::write(store_dir.join("projects.json"), auto_row.to_string()).expect("seed row");

    let (status, init) = http(&state, "POST", "/projects", Some(json!({ "path": repo }))).await;
    assert_eq!(status, StatusCode::OK, "{init}");
    assert_eq!(listed_origin(&state, "gizmo").await, "explicit");

    let body = json!({ "name": "widget", "repo_url": "https://example.invalid/acme/widget" });
    let (status, registered) = http(&state, "POST", "/api/v1/projects", Some(body)).await;
    assert_eq!(status, StatusCode::CREATED, "{registered}");
    assert_eq!(listed_origin(&state, "widget").await, "explicit");
}
