//! Project-setup stages: trusty-search index-register + trusty-memory palace-create.
//!
//! Why: beyond patching `.mcp.json`, fully provisioning a project means the
//! current directory is registered as a trusty-search index and has a
//! trusty-memory palace. Both operations must be idempotent — re-running
//! `ensure` must not error or duplicate — and tolerant of a daemon that is not
//! yet running (plain `tctl ensure` is commonly run before the stack is up).
//!
//! What: [`register_index`] calls `search.index.create` on trusty-search's
//! socket (idempotent: the daemon returns `created:false` for an existing id)
//! and [`create_palace`]
//! calls `palace_create` on trusty-memory's socket (idempotent: a duplicate name
//! resolves to the same palace dir). When the relevant daemon is not running,
//! the stage is reported as an idempotent no-op ("daemon not running; skipped")
//! rather than a hard failure, so `ensure` stays useful pre-boot. A reachable
//! daemon returning an error IS a hard failure (the project is mis-provisioned).
//!
//! Both stages dial Unix sockets: trusty-memory since ADR-0032 (#6286),
//! trusty-search since #9214. Neither reads an `http_addr` file.
//!
//! Test: `tests` stand up stub search and memory sockets to exercise the
//! created / already-exists / daemon-down / error branches for both stages.

use anyhow::Result;
use serde_json::json;

use super::daemon::{
    memory_serving, memory_socket, search_serving, search_socket, MEMORY_CALL_TIMEOUT,
    SEARCH_CALL_TIMEOUT,
};
use super::identity;
use super::project_folder;
use super::report::StageOutcome;

/// Stage name for the trusty-search index registration.
///
/// Why: the stage name is part of the `--json` contract and the human render;
/// a constant keeps it consistent across the outcome and any logging.
/// What: `"index-register"`.
/// Test: asserted in `tests`.
pub const STAGE_INDEX: &str = "index-register";

/// Stage name for the trusty-memory palace creation.
///
/// Why: see [`STAGE_INDEX`].
/// What: `"palace-create"`.
/// Test: asserted in `tests`.
pub const STAGE_PALACE: &str = "palace-create";

/// Stage name the install tail reports for a skipped `.mcp.json` patch (#13454).
pub const STAGE_MCP: &str = "mcp-json";

/// A failed [`StageOutcome`] helper.
///
/// Why: the failure-construction boilerplate repeats across both stages;
/// factoring it keeps each stage body focused on its happy path.
/// What: an `ok = false`, `changed = false` outcome carrying `detail`.
/// Test: exercised via the stage error-branch tests.
fn fail(stage: &str, detail: impl Into<String>) -> StageOutcome {
    StageOutcome {
        stage: stage.to_owned(),
        ok: false,
        changed: false,
        detail: detail.into(),
        skipped: None,
    }
}

/// An idempotent no-op [`StageOutcome`] helper (success, nothing changed).
///
/// Why: "already provisioned" and "daemon not running; skipped" are both
/// success-but-unchanged outcomes; a helper keeps the spelling consistent.
/// What: an `ok = true`, `changed = false` outcome carrying `detail`.
/// Test: exercised via the daemon-down and already-exists tests.
fn noop(stage: &str, detail: impl Into<String>) -> StageOutcome {
    StageOutcome {
        stage: stage.to_owned(),
        ok: true,
        changed: false,
        detail: detail.into(),
        skipped: None,
    }
}

/// A project-bound stage that did not run because there is no project folder.
///
/// Test: `no_project_folder_skips_both_stages_without_a_daemon_call`.
pub(crate) fn skip_no_project(stage: &str) -> StageOutcome {
    StageOutcome {
        skipped: Some(project_folder::REASON),
        ..noop(stage, project_folder::HINT)
    }
}

/// Register `project_root` as a trusty-search index (idempotent).
///
/// Why: the project must be a registered search index for hybrid search to work;
/// `ensure` provisions it so the user does not have to run `trusty-search index`
/// separately. The daemon's `search.index.create` is idempotent (`created:false`
/// for an existing id), so re-running is safe.
/// What: probes trusty-search's `socket`; if nothing is serving it, returns an
/// idempotent no-op. Otherwise derives the index id (directory basename), calls
/// `search.index.create` with `{id, root_path}`, and maps the answer:
/// `created:true` → changed, `created:false` → unchanged no-op, any JSON-RPC
/// error (a conflict included) or failed call → failure carrying the reason.
/// Test: `tests::register_index_dials_the_socket_not_http_addr`,
/// `register_index_already_exists`, `register_index_daemon_errors_fail_with_its_message`,
/// `register_index_dead_or_missing_socket_is_skipped`.
pub async fn register_index(
    socket: &std::path::Path,
    project_root: &std::path::Path,
) -> Result<StageOutcome> {
    // #9214: a bare connect decides "not running"; no http_addr is read.
    if !search_serving(socket).await {
        return Ok(noop(
            STAGE_INDEX,
            "trusty-search daemon not running; skipped (run `tctl start` then re-run)",
        ));
    }
    let Some(id) = identity::index_id_for(project_root) else {
        return Ok(fail(
            STAGE_INDEX,
            format!("cannot derive index id from {}", project_root.display()),
        ));
    };
    let params = json!({ "id": id, "root_path": project_root });
    let method = trusty_common::search_rpc::METHOD_INDEX_CREATE;
    let answer =
        match trusty_common::search_rpc::call_at(socket, method, params, SEARCH_CALL_TIMEOUT).await
        {
            Ok(v) => v,
            // #9214: SearchRpcError's Display carries the daemon's own message.
            Err(e) => return Ok(fail(STAGE_INDEX, format!("{method}: {e:#}"))),
        };
    // The daemon answers `{ "created": bool, .. }`; a result without the field
    // still confirms success, so read it as registered.
    let created = answer
        .get("created")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(true);
    if created {
        Ok(StageOutcome {
            stage: STAGE_INDEX.to_owned(),
            ok: true,
            changed: true,
            detail: format!("registered index '{id}'"),
            skipped: None,
        })
    } else {
        Ok(noop(
            STAGE_INDEX,
            format!("index '{id}' already registered"),
        ))
    }
}

/// Create the trusty-memory palace for `project_root` (idempotent).
///
/// Why: the project should have a memory palace so memory tools resolve to the
/// right store; `ensure` provisions it. Creating a palace whose name already
/// exists is answered `status: exists` and writes nothing (#11823), so
/// re-running is safe.
///
/// **This stage silently did nothing between #6286 pass A and this fix.**
/// `resolve_base_url(MEMORY_APP)` reads an `http_addr` file ADR-0032 stopped
/// writing, so it answered `None` on every machine and the stage reported
/// "daemon not running; skipped" whether or not one was — a green outcome for a
/// project that was never provisioned.
///
/// What: names the palace through the shared resolver first (#11823); a pin
/// that cannot be trusted fails the stage naming the pin path and reason, with
/// no fallback name and no `force` retry, whether or not the daemon is up. Then
/// probes trusty-memory's socket; if nothing is serving it, returns an
/// idempotent no-op. Otherwise asks `memory.palace_get`, and on not-found calls
/// `palace_create` with `{name, cwd}` so the daemon's name-enforcement uses the
/// project path.
/// Test: `tests::create_palace_created`, `create_palace_daemon_down`,
/// `create_palace_already_exists`, `create_palace_rpc_error`,
/// `create_palace_fails_on_a_malformed_pin_without_calling_the_daemon`.
pub async fn create_palace(
    socket: &std::path::Path,
    project_root: &std::path::Path,
) -> Result<StageOutcome> {
    // #11823: the shared resolver is the only naming rule; its error (which
    // names the pin path) fails this stage, per the step convention in `report`.
    let name = match identity::palace_name_for(project_root) {
        Ok(name) => name,
        Err(e) => return Ok(fail(STAGE_PALACE, format!("cannot name palace: {e}"))),
    };
    if !memory_serving(socket).await {
        return Ok(noop(
            STAGE_PALACE,
            "trusty-memory daemon not running; skipped (run `tctl start` then re-run)",
        ));
    }

    // Idempotency fast-path (optimization only — correctness does NOT depend on
    // it): an existing palace answers `memory.palace_get` and we no-op without a
    // create. This assumes trusty-memory derives the palace id from the name, so
    // `palace_id` equals the name (per the trusty-memory palace contract).
    // Should that ever drift, the worst case is a missed fast-path: we fall
    // through to the create below, which is itself idempotent — trusty-memory
    // answers a duplicate name `status: exists` and writes nothing (#11823).
    //
    // Only a NOT-FOUND refusal falls through. Any other error is the daemon
    // saying something went wrong, and creating on top of that would turn a
    // reportable failure into a second one.
    match call_memory(socket, "memory.palace_get", json!({ "palace_id": name })).await {
        Ok(_) => {
            return Ok(noop(
                STAGE_PALACE,
                format!("palace '{name}' already exists"),
            ));
        }
        Err(e) if !is_not_found(&e) => {
            return Ok(fail(STAGE_PALACE, format!("memory.palace_get: {e:#}")));
        }
        Err(_) => {}
    }

    match call_memory(
        socket,
        "palace_create",
        json!({ "name": name, "cwd": project_root }),
    )
    .await
    {
        Ok(_) => Ok(StageOutcome {
            stage: STAGE_PALACE.to_owned(),
            ok: true,
            changed: true,
            detail: format!("created palace '{name}'"),
            skipped: None,
        }),
        Err(e) => Ok(fail(STAGE_PALACE, format!("palace_create: {e:#}"))),
    }
}

/// One bounded trusty-memory call through the shared client.
///
/// Why: both arms of [`create_palace`] want the same budget, and the shared
/// client is the workspace's one way to reach this daemon.
async fn call_memory(
    socket: &std::path::Path,
    method: &str,
    params: serde_json::Value,
) -> anyhow::Result<serde_json::Value> {
    trusty_common::memory_rpc::call_memory_tool_at_with_timeout(
        socket,
        method,
        params,
        MEMORY_CALL_TIMEOUT,
    )
    .await
}

/// Did the daemon say the palace does not exist, rather than fail?
///
/// The REST predecessor read this off a 404; the typed error carries the same
/// distinction over the socket (#6286).
fn is_not_found(e: &anyhow::Error) -> bool {
    e.downcast_ref::<trusty_common::memory_rpc::MemoryRpcError>()
        .is_some_and(trusty_common::memory_rpc::MemoryRpcError::is_not_found)
}

/// Run both project-setup stages, returning their outcomes in order.
///
/// Why: the caller wants a single entry point that provisions the index then the
/// palace; resolving each stage's transport here keeps `mod.rs` thin.
/// What: first asks [`project_folder::find`] whether there is a project to set
/// up (#13727). Both stages need one: the palace is named after the project, and
/// the index would otherwise register whatever folder the user is in, such as
/// the home folder. `home` itself never counts as a project. No project skips
/// both; a test that fails, fails both.
/// Then resolves trusty-search's and trusty-memory's sockets, runs
/// [`register_index`] then [`create_palace`], and collects the two
/// [`StageOutcome`]s. Each transport's own init failure fails only the stage it
/// serves — an unresolvable data directory has nothing to do with whether the
/// index registered — so the report still renders either way.
/// Test: `no_project_folder_skips_both_stages_without_a_daemon_call`,
/// `an_empty_git_repository_still_runs_both_stages`,
/// `an_unanswerable_folder_test_fails_the_stages`.
pub async fn run_stages(
    project_root: &std::path::Path,
    home: Option<&std::path::Path>,
) -> Vec<StageOutcome> {
    run_stages_for(project_root, project_folder::find(project_root, home)).await
}

/// [`run_stages`] with the [`project_folder::find`] answer already taken.
///
/// Why (#13454): the install tail asks once and also gates the `.mcp.json`
/// patch on that one answer.
/// Test: `install::no_project_tests::a_read_only_non_project_cwd_installs_with_exit_0_13454`.
pub(crate) async fn run_stages_for(
    project_root: &std::path::Path,
    folder: anyhow::Result<Option<std::path::PathBuf>>,
) -> Vec<StageOutcome> {
    // #13727: decided before any stage runs, never from a stage's error.
    match folder {
        Ok(Some(_)) => {}
        Ok(None) => return vec![skip_no_project(STAGE_INDEX), skip_no_project(STAGE_PALACE)],
        Err(e) => {
            let why = format!("cannot tell whether this is a project folder: {e:#}");
            return vec![fail(STAGE_INDEX, &why), fail(STAGE_PALACE, &why)];
        }
    }

    let mut out = Vec::with_capacity(2);

    out.push(match search_socket() {
        Ok(socket) => register_index(&socket, project_root)
            .await
            .unwrap_or_else(|e| fail(STAGE_INDEX, e.to_string())),
        Err(e) => fail(STAGE_INDEX, format!("{e:#}")),
    });

    out.push(match memory_socket() {
        Ok(socket) => create_palace(&socket, project_root)
            .await
            .unwrap_or_else(|e| fail(STAGE_PALACE, e.to_string())),
        Err(e) => fail(STAGE_PALACE, format!("{e:#}")),
    });

    out
}

#[cfg(test)]
// These tests serialise on a process-global env-var lock (`ENV_TEST_LOCK`) that
// must stay held across the async daemon call (the `TRUSTY_SEARCH_SOCKET` /
// `TRUSTY_DATA_DIR_OVERRIDE` it guards are read inside that call). Holding a std `MutexGuard` across an
// `.await` is the `await_holding_lock` lint's target; here it is intentional and
// safe (test-only serialisation, no cross-task deadlock), so it is allowed.
#[allow(clippy::await_holding_lock)]
mod tests {
    use super::*;
    use crate::commands::ensure::identity::tests::{git_project, write_pin};
    use crate::commands::ensure::ENV_TEST_LOCK as ENV_LOCK;
    use crate::commands::test_support::{
        clear_data_dir_override, clear_env, search_stub, set_env, stub_data_dir,
        stub_empty_data_dir, stub_memory_socket, tcp_tripwire,
    };
    use serde_json::Value;
    use std::sync::atomic::Ordering;
    use trusty_common::search_rpc::{CODE_CONFLICT, TRUSTY_SEARCH_SOCKET_ENV};
    use trusty_common::uds::server::RpcError;

    /// A `widget` repo with remote `acme/widget`, the env override cleared.
    ///
    /// Why (#11823): the palace name now comes from the shared resolver, which
    /// reads git and `TRUSTY_MEMORY_PALACE`; the caller holds `ENV_LOCK`.
    fn widget_project() -> (tempfile::TempDir, std::path::PathBuf) {
        clear_env(&[trusty_common::PALACE_OVERRIDE_ENV]);
        git_project("widget", Some("https://github.com/acme/widget.git"))
    }

    /// Why (#9214): the index stage must dial trusty-search's socket, never the
    /// TCP address a stale `http_addr` names — that listener is going away.
    /// What: a stub socket answering `search.index.create`, reached through
    /// `TRUSTY_SEARCH_SOCKET`, and a counting TCP tripwire behind a planted
    /// `http_addr`; assert `changed`, the exact method literal and
    /// `{id, root_path}` params, and zero TCP connections.
    /// Test: This is the test.
    #[tokio::test]
    async fn register_index_dials_the_socket_not_http_addr() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (seen, daemon) = search_stub(
            "search.index.create",
            Ok(json!({ "id": "proj", "created": true })),
        )
        .await;
        let (addr, hits) = tcp_tripwire().await;
        let dir = stub_data_dir(super::super::daemon::SEARCH_APP, &addr);
        set_env(TRUSTY_SEARCH_SOCKET_ENV, daemon.socket());
        let socket = search_socket().unwrap();
        let out = register_index(&socket, std::path::Path::new("/tmp/proj"))
            .await
            .unwrap();
        clear_env(&[TRUSTY_SEARCH_SOCKET_ENV]);
        clear_data_dir_override(&dir);
        assert_eq!(
            hits.load(Ordering::SeqCst),
            0,
            "the stale http_addr was dialled"
        );
        assert!(out.ok && out.changed, "detail: {}", out.detail);
        assert_eq!(
            *seen.lock().unwrap_or_else(|e| e.into_inner()),
            vec![(
                "search.index.create".to_string(),
                json!({ "id": "proj", "root_path": "/tmp/proj" })
            )]
        );
    }

    /// Why (#9214): with no `http_addr` and no TCP listener at all, a serving
    /// socket is the whole story — the stage must still register.
    /// What: an empty data dir and a stub socket; assert `ok` + `changed`.
    /// Test: This is the test.
    #[tokio::test]
    async fn register_index_created_over_the_socket_without_http_addr() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (_seen, daemon) = search_stub(
            "search.index.create",
            Ok(json!({ "id": "proj", "created": true })),
        )
        .await;
        let dir = stub_empty_data_dir("tctl-ensure-uds");
        set_env(TRUSTY_SEARCH_SOCKET_ENV, daemon.socket());
        let socket = search_socket().unwrap();
        let out = register_index(&socket, std::path::Path::new("/tmp/proj"))
            .await
            .unwrap();
        clear_env(&[TRUSTY_SEARCH_SOCKET_ENV]);
        clear_data_dir_override(&dir);
        assert_eq!(out.stage, STAGE_INDEX);
        assert!(out.ok && out.changed, "detail: {}", out.detail);
    }

    /// Why: re-registering an existing index (`created:false`) must be an
    /// idempotent no-op (`ok`, `!changed`).
    /// What: the stub answers `{"created":false}`; assert the outcome.
    /// Test: This is the test.
    #[tokio::test]
    async fn register_index_already_exists() {
        let (_seen, daemon) = search_stub(
            "search.index.create",
            Ok(json!({ "id": "proj", "created": false })),
        )
        .await;
        let out = register_index(daemon.socket(), std::path::Path::new("/tmp/proj"))
            .await
            .unwrap();
        assert!(out.ok, "detail: {}", out.detail);
        assert!(!out.changed);
        assert!(out.detail.contains("already registered"), "{}", out.detail);
    }

    /// Why (#9214): a reachable daemon that refuses — a `409`-style conflict or
    /// any other error — means the project is mis-provisioned. That must be a
    /// hard failure carrying the daemon's own reason, never a skip.
    /// What: one stub per refusal; assert `!ok` and that the message survives.
    /// Test: This is the test.
    #[tokio::test]
    async fn register_index_daemon_errors_fail_with_its_message() {
        for (refusal, message) in [
            (
                RpcError::new(CODE_CONFLICT, "index 'proj' is registered to /elsewhere"),
                "registered to /elsewhere",
            ),
            (
                RpcError::internal("registry unreadable"),
                "registry unreadable",
            ),
        ] {
            let (_seen, daemon) = search_stub("search.index.create", Err(refusal)).await;
            let out = register_index(daemon.socket(), std::path::Path::new("/tmp/proj"))
                .await
                .unwrap();
            assert!(!out.ok, "a refusal must fail the stage: {}", out.detail);
            assert!(out.detail.contains(message), "{}", out.detail);
        }
    }

    /// Why: when the trusty-search daemon is not running, the stage must be an
    /// idempotent no-op so plain `tctl ensure` still exits 0 pre-boot. Since
    /// #9214 "not running" is a socket nothing serves: a missing path, or a
    /// stale socket file a dead daemon left behind.
    /// What: both shapes → `ok`, `!changed`, "not running". The bound fd stays
    /// open across the calls, as a child a concurrent test forked would hold
    /// it (#12083).
    /// Test: This is the test.
    #[tokio::test]
    async fn register_index_dead_or_missing_socket_is_skipped() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let stale = tmp.path().join("stale.sock");
        // #12083: an inherited copy of a listening fd made the probe `Serving`.
        let _inherited = crate::commands::test_support::stale_socket(&stale);
        assert!(stale.exists(), "the stale socket file must remain");
        for socket in [tmp.path().join("absent.sock"), stale] {
            let out = register_index(&socket, std::path::Path::new("/tmp/proj"))
                .await
                .unwrap();
            assert!(out.ok, "{}: {}", socket.display(), out.detail);
            assert!(!out.changed);
            assert!(out.detail.contains("not running"), "{}", out.detail);
        }
    }

    /// Why: when the trusty-memory daemon is not running, the palace stage must
    /// be an idempotent no-op so plain `tctl ensure` still exits 0 pre-boot.
    /// What: a socket path nothing has ever bound → `ok`, `!changed`, "not
    /// running".
    /// Test: This is the test.
    #[tokio::test]
    async fn create_palace_daemon_down() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (_proj, root) = widget_project();
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let out = create_palace(&tmp.path().join("absent.sock"), &root)
            .await
            .unwrap();
        assert_eq!(out.stage, STAGE_PALACE);
        assert!(out.ok);
        assert!(!out.changed);
        assert!(out.detail.contains("not running"), "{}", out.detail);
    }

    /// Why: a fresh palace (`memory.palace_get` refuses not-found,
    /// `palace_create` succeeds) must report `changed = true`.
    /// What: a stub socket that refuses the get with the daemon's own not-found
    /// code and accepts the create; assert `ok` + `changed`, and that the create
    /// carried both `name` and `cwd` — the daemon's name-enforcement reads the
    /// second.
    /// Test: This is the test.
    #[tokio::test]
    async fn create_palace_created() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (_proj, root) = widget_project();
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<(String, Value)>::new()));
        let recorder = std::sync::Arc::clone(&seen);
        let daemon = stub_memory_socket(move |method: &str, params: Value| {
            recorder
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push((method.to_string(), params));
            let method = method.to_string();
            Box::pin(async move {
                if method == "memory.palace_get" {
                    Err(RpcError::new(
                        trusty_common::memory_rpc::CODE_NOT_FOUND,
                        "palace not found: widget",
                    ))
                } else {
                    Ok(json!({ "id": "widget" }))
                }
            })
        })
        .await;

        let out = create_palace(daemon.socket(), &root).await.unwrap();
        assert_eq!(out.stage, STAGE_PALACE);
        assert!(out.ok, "detail: {}", out.detail);
        assert!(out.changed);

        let calls = seen.lock().unwrap_or_else(|e| e.into_inner()).clone();
        assert_eq!(
            calls.iter().map(|(m, _)| m.as_str()).collect::<Vec<_>>(),
            vec!["memory.palace_get", "palace_create"],
            "the fast-path get must precede the create"
        );
        // #11823: the resolver's `owner-repo` name, not the folder slug.
        assert_eq!(calls[0].1["palace_id"], "acme-widget");
        assert_eq!(calls[1].1["name"], "acme-widget");
        assert!(
            calls[1].1.get("force").is_none(),
            "the create must never force"
        );
        assert_eq!(
            calls[1].1["cwd"],
            root.to_str().expect("utf-8 path"),
            "the daemon's name-enforcement reads cwd; omitting it would fail a \
             real project whose slug is pinned"
        );
    }

    /// Why: an existing palace must be an idempotent no-op without issuing a
    /// create — and, since #6286, WITHOUT the fast-path being the only thing
    /// standing between a green report and a project that was never
    /// provisioned.
    /// What: a stub that answers `memory.palace_get`; assert `ok` + `!changed`
    /// and that nothing else was called.
    /// Test: This is the test.
    #[tokio::test]
    async fn create_palace_already_exists() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (_proj, root) = widget_project();
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let recorder = std::sync::Arc::clone(&seen);
        let daemon = stub_memory_socket(move |method: &str, _params: Value| {
            recorder
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(method.to_string());
            Box::pin(async move { Ok(json!({ "id": "widget", "name": "widget" })) })
        })
        .await;

        let out = create_palace(daemon.socket(), &root).await.unwrap();
        assert!(out.ok);
        assert!(!out.changed);
        assert!(out.detail.contains("already exists"));
        assert_eq!(
            *seen.lock().unwrap_or_else(|e| e.into_inner()),
            vec!["memory.palace_get".to_string()],
            "an existing palace must not be re-created"
        );
    }

    /// Why: a reachable trusty-memory that refuses the create (e.g. the name is
    /// rejected) means the project is mis-provisioned, and that must be a hard
    /// failure carrying the daemon's own message rather than a silent skip.
    /// What: a stub that refuses the get as not-found and the create with an
    /// internal error; assert `!ok` and that the message survives.
    /// Test: This is the test.
    #[tokio::test]
    async fn create_palace_rpc_error() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (_proj, root) = widget_project();
        let daemon = stub_memory_socket(|method: &str, _params: Value| {
            let method = method.to_string();
            Box::pin(async move {
                if method == "memory.palace_get" {
                    Err(RpcError::new(
                        trusty_common::memory_rpc::CODE_NOT_FOUND,
                        "palace not found",
                    ))
                } else {
                    Err(RpcError::internal("palace name rejected"))
                }
            })
        })
        .await;

        let out = create_palace(daemon.socket(), &root).await.unwrap();
        assert!(!out.ok);
        assert!(
            out.detail.contains("palace name rejected"),
            "the daemon's own reason must survive: {}",
            out.detail
        );
    }

    /// Why (#6286 review, finding 3): a `memory.palace_get` failure that is NOT
    /// not-found means the daemon is in trouble, and creating on top of it turns
    /// one reportable failure into a second. The REST predecessor had the same
    /// hazard and the same fix — only a 404 fell through to the POST.
    /// What: a stub that refuses the get with an internal error; assert the
    /// stage fails naming the get, and that no create was attempted.
    /// Test: This is the test.
    #[tokio::test]
    async fn create_palace_does_not_create_over_a_non_not_found_failure() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (_proj, root) = widget_project();
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let recorder = std::sync::Arc::clone(&seen);
        let daemon = stub_memory_socket(move |method: &str, _params: Value| {
            recorder
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(method.to_string());
            Box::pin(async move { Err(RpcError::internal("registry unreadable")) })
        })
        .await;

        let out = create_palace(daemon.socket(), &root).await.unwrap();
        assert!(!out.ok, "{}", out.detail);
        assert!(out.detail.contains("memory.palace_get"), "{}", out.detail);
        assert_eq!(
            *seen.lock().unwrap_or_else(|e| e.into_inner()),
            vec!["memory.palace_get".to_string()],
            "a failing probe must not be followed by a create"
        );
    }

    /// Why (#11823): a malformed pin used to fall back to the folder slug and
    /// create a palace nobody chose. It must fail the stage, naming the pin
    /// file, before any daemon call — so no fallback create and no `force`.
    /// What: a `widget` repo with an unparsable pin and a recording stub;
    /// assert `!ok`, the detail names the pin path, and nothing was called.
    /// Test: This is the test.
    #[tokio::test]
    async fn create_palace_fails_on_a_malformed_pin_without_calling_the_daemon() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (_proj, root) = widget_project();
        let pin = write_pin(&root, "palace: [unclosed\n");
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let recorder = std::sync::Arc::clone(&seen);
        let daemon = stub_memory_socket(move |method: &str, _params: Value| {
            recorder
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(method.to_string());
            Box::pin(async move { Ok(json!({ "id": "widget" })) })
        })
        .await;

        let out = create_palace(daemon.socket(), &root).await.unwrap();
        assert_eq!(out.stage, STAGE_PALACE);
        assert!(
            !out.ok,
            "a malformed pin must fail the stage: {}",
            out.detail
        );
        assert!(
            out.detail.contains(&pin.display().to_string()),
            "the failure must name the pin file: {}",
            out.detail
        );
        assert!(
            seen.lock().unwrap_or_else(|e| e.into_inner()).is_empty(),
            "no palace call may follow an untrustworthy pin"
        );
    }
}
