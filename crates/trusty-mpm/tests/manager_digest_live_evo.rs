//! Live build-host proof for `TRUSTY_MANAGER_DIGEST_MODEL` (Bob ruling D2n, 2026-12-13).
//!
//! Why: the test sets process env, so it lives in the serial `env_serial`
//! target (#8345), not the parallel `integration` target.
//! What: `#[ignore]` live test; set `TRUSTY_DIGEST_LIVE_HOST` to the
//! OpenAI-compatible base URL, then run
//! `cargo test -p trusty-mpm --test env_serial -- --ignored --nocapture manager_digest_live_evo_digest_model`.

use std::future::IntoFuture;
use std::sync::Arc;

use serde_json::Value;
use trusty_mpm::daemon::manager::inference::{DIGEST_MODEL_ENV, resolve_manager_model};
use trusty_mpm::daemon::{api, state::DaemonState};
use trusty_mpm::deliverable::{
    Deliverable, DeliverableId, DeliverableKind, DeliverableStatus, EstimationTier,
};
use trusty_mpm::project::Project;
use trusty_mpm::runtime::RuntimeKind;
use trusty_mpm::session_manager::ManagedSessionId;

/// Base URL of the live OpenAI-compatible server; the test skips when unset.
const LIVE_HOST_ENV: &str = "TRUSTY_DIGEST_LIVE_HOST";

/// Sets env vars for one test and restores each prior value on drop, panic too.
///
/// Why: `env_serial` modules must not leave `$HOME` repointed (#6127).
/// Test: `no_env_serial_module_keeps_a_process_wide_scratch_home` scans for it.
struct EnvRestore {
    prev: Vec<(&'static str, Option<std::ffi::OsString>)>,
}

impl EnvRestore {
    fn set(vars: &[(&'static str, &std::ffi::OsStr)]) -> Self {
        let prev = vars
            .iter()
            .map(|(k, _)| (*k, std::env::var_os(k)))
            .collect();
        for (k, v) in vars {
            // SAFETY: `env_serial` runs one test at a time (#8345).
            unsafe { std::env::set_var(k, v) };
        }
        Self { prev }
    }
}

impl Drop for EnvRestore {
    fn drop(&mut self) {
        for (k, v) in self.prev.drain(..).rev() {
            // SAFETY: see `set`.
            unsafe {
                match v {
                    Some(v) => std::env::set_var(k, v),
                    None => std::env::remove_var(k),
                }
            }
        }
    }
}

/// Serve the real router on an ephemeral loopback port; return its base URL.
async fn serve(state: Arc<DaemonState>) -> String {
    let router = api::router(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(axum::serve(listener, router).into_future());
    format!("http://{addr}")
}

/// A fresh, hermetic daemon state under a temp framework root.
async fn fresh_state() -> Arc<DaemonState> {
    let root = tempfile::tempdir().unwrap().keep();
    Arc::new(DaemonState::with_root_isolated_managed(root).await)
}

/// Register a project fixture on the given daemon state.
async fn register_project(state: &Arc<DaemonState>, name: &str, repo_url: &str) {
    state
        .project_registry()
        .await
        .register(Project {
            name: name.to_string(),
            repo_url: repo_url.to_string(),
            default_branch: "main".to_string(),
            stack_hint: None,
            tags: vec![],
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
        .expect("register project");
}

/// Seed a managed session bound to `repo_url` (starts in `Provisioning`).
async fn seed_session(state: &Arc<DaemonState>, repo_url: &str, task: &str) {
    let id = ManagedSessionId::new();
    state
        .session_manager()
        .await
        .create_with_id(
            id,
            task.to_string(),
            None,
            None,
            None,
            Some(repo_url.to_string()),
            Some("main".to_string()),
            RuntimeKind::default(),
            false,
            false,
        )
        .await
        .expect("seed session");
}

/// Seed a Deliverable scoped to `project_name` with the given status.
async fn seed_deliverable(state: &Arc<DaemonState>, project_name: &str, status: DeliverableStatus) {
    let d = Deliverable {
        id: DeliverableId::new(),
        project_name: project_name.to_string(),
        name: "fixture".to_string(),
        description: String::new(),
        kind: DeliverableKind::Feature,
        ticket_ref: None,
        spec_ref: None,
        status,
        estimated_effort: EstimationTier::M,
        created_at: chrono::Utc::now(),
        target_date: None,
    };
    state
        .deliverable_manager()
        .await
        .upsert_deliverable(d)
        .await
        .expect("seed deliverable");
}

/// Why: live proof that the production digest path honours
/// `TRUSTY_MANAGER_DIGEST_MODEL` and reaches a local OpenAI-compatible server
/// (`TRUSTY_DIGEST_LIVE_HOST`, e.g. an ssh tunnel to the build host) while chat/route_task
/// keep the shared manager model. See Bob ruling D2n (2026-12-13).
/// What: under a scratch `$HOME`, sets the digest model and `OLLAMA_HOST` (all
/// restored on drop), builds a
/// fresh `DaemonState` (production `ManagerInference::provision`), seeds
/// real-shaped portfolio state, calls the real digest route over loopback HTTP,
/// and prints only `generated_by`, `model` and elapsed ms.
/// Test: itself; run with `--ignored --nocapture manager_digest_live_evo_digest_model`.
#[tokio::test]
#[ignore = "live: build-host tunnel"]
async fn manager_digest_live_evo_digest_model() {
    const DIGEST_MODEL: &str = "ollama/Qwen4-35B-A3B-Q4";
    let Some(host) = std::env::var_os(LIVE_HOST_ENV) else {
        println!("skipped: set {LIVE_HOST_ENV} to the live OpenAI-compatible base URL");
        return;
    };
    let home = tempfile::tempdir().unwrap(); // #6671, #6127
    // Set before the state reads the env at provision.
    let _env = EnvRestore::set(&[
        ("HOME", home.path().as_os_str()),
        (DIGEST_MODEL_ENV, DIGEST_MODEL.as_ref()),
        ("OLLAMA_HOST", &host),
    ]);
    let state = fresh_state().await;
    register_project(&state, "alpha", "https://github.com/acme/alpha").await;
    register_project(&state, "beta", "https://github.com/acme/beta").await;
    seed_session(
        &state,
        "https://github.com/acme/alpha",
        "fix flaky pm_guard test",
    )
    .await;
    seed_session(
        &state,
        "https://github.com/acme/beta",
        "port digest model setting",
    )
    .await;
    seed_deliverable(&state, "alpha", DeliverableStatus::Blocked).await;
    seed_deliverable(&state, "beta", DeliverableStatus::InProgress).await;

    // Isolation: chat/route_task still resolve the shared manager model.
    let manager = state.manager_state();
    let inference = manager.inference();
    let shared = resolve_manager_model();
    assert_eq!(inference.model(), shared);
    assert_ne!(inference.model(), DIGEST_MODEL);
    if let Ok((m, _)) = inference.resolve() {
        assert_eq!(
            m, shared,
            "chat/route_task resolve must keep the manager model"
        );
    }
    let (digest_model, _) = inference.resolve_for_digest().expect("digest adapter");
    assert_eq!(digest_model, DIGEST_MODEL);
    println!("isolation: chat/route_task model={shared} digest model={digest_model}");

    let base = serve(Arc::clone(&state)).await;
    let started = std::time::Instant::now();
    let resp = reqwest::Client::new()
        .get(format!("{base}/api/v1/manager/digest?scope=portfolio"))
        .send()
        .await
        .unwrap();
    let elapsed = started.elapsed().as_millis();
    let status = resp.status();
    let body: Value = resp.json().await.unwrap();
    println!(
        "status={status} generated_by={} model={} elapsed_ms={elapsed}",
        body["generated_by"], body["model"]
    );
    assert_eq!(body["generated_by"], "llm", "error={}", body["error"]);
    assert!(
        body["model"]
            .as_str()
            .unwrap_or("")
            .contains("Qwen4-35B-A3B-Q4"),
        "model={}",
        body["model"]
    );
}
