//! #13576: a clean (status 0) exit of the python sidecar, at daemon level.
//!
//! Why: before #13576 a clean exit ended supervision with no give-up signal,
//! so `/health` kept `active=python`, `state=ready` while every embed failed,
//! and the fallback to ort and the python re-arm (#12582) never ran.
//! What: drives `drive_python_lifecycle` with a bootstrap fake whose adapter
//! is a real `LazyEmbedderHandle` over a POSIX-shell mock sidecar, then reads
//! `health_report`. The mock serves until a `quit` file exists, exits 0 after
//! its next answer, and leaves a background `sleep` holding its stdout so the
//! supervisor sees the exit through `child.wait()` only. Later runs either
//! serve (`serve-after-quit`) or answer their startup probe and exit 0 again.
//! A run that starts while a `hang` file exists never answers (#13581).
//! Real time, not paused: real child processes are involved. A child of
//! `tests` so it reuses that module's fakes.
//! Test: the tests below.

use std::time::Duration;

use serde_json::Value;

use super::super::embedder::LazySlotEmbedderAdapter;
use super::super::graceful_bootstrap::{
    adapter_supervisor_config, PythonAdapterTeardown, PythonBootstrap, VenvCheck,
};
use super::super::python_rearm::drive_python_lifecycle;
use super::super::swap_back_watchdog::SwapBackOps;
use super::*;
use crate::service::embedder_supervisor::{LazyEmbedderHandle, SupervisorConfig};

/// The watchdog poll interval the tests drive.
const POLL: Duration = Duration::from_millis(5);

/// Real-time bound on any one wait.
const WAIT_SECS: u64 = 30;

/// Write the mock python sidecar launcher into a fresh temp dir.
fn write_mock_launcher() -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().expect("create tempdir");
    let path = dir.path().join("mock-embedderd-py.sh");
    // See #10248
    trusty_common::exec_stub::write_executable(
        &path,
        r#"#!/bin/sh
here=$(dirname "$0")
echo $$ >> "$here/spawns"
[ -e "$here/hang" ] && { touch "$here/hanging"; exec sleep 600; }
answer() {
  id=$(printf '%s' "$1" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  [ -n "$id" ] || id=1
  printf '{"jsonrpc":"2.0","result":{"embeddings":[[0.1]]},"id":%s}\n' "$id"
}
leave() {
  sleep 5 </dev/null 2>/dev/null &
  exit 0
}
if [ ! -e "$here/first-done" ]; then
  touch "$here/first-done"
  while IFS= read -r line; do
    answer "$line"
    [ -e "$here/quit" ] && leave
  done
  exit 0
fi
if [ -e "$here/serve-after-quit" ]; then
  while IFS= read -r line; do answer "$line"; done
  exit 0
fi
IFS= read -r line
answer "$line"
leave
"#,
    )
    .expect("write mock launcher");
    (dir, path)
}

/// A python bootstrap whose adapter is a real supervised `LazyEmbedderHandle`
/// over the mock launcher, with a fast restart policy.
struct SupervisedBootstrap {
    launcher: std::path::PathBuf,
    max_restarts: u32,
}

impl PythonBootstrap for SupervisedBootstrap {
    fn ensure_venv(&self, _check: VenvCheck) -> anyhow::Result<()> {
        Ok(())
    }

    fn locate_launcher(&self) -> anyhow::Result<std::path::PathBuf> {
        Ok(self.launcher.clone())
    }

    fn build_adapter(
        &self,
        launcher: std::path::PathBuf,
        startup_budget: Duration,
    ) -> (
        OrchestratorArc<dyn crate::core::Embedder>,
        Option<OrchestratorArc<OrchestratorAtomicU32>>,
        OrchestratorArc<dyn PythonAdapterTeardown>,
    ) {
        let base = SupervisorConfig {
            backoff_max_secs: 0,
            max_restarts: self.max_restarts,
            idle_shutdown_secs: 0,
            ..SupervisorConfig::default()
        };
        let config = adapter_supervisor_config(base, startup_budget);
        let handle = OrchestratorArc::new(LazyEmbedderHandle::new(launcher, config));
        let pid_slot = handle.app_pid_slot();
        let teardown: OrchestratorArc<dyn PythonAdapterTeardown> =
            OrchestratorArc::clone(&handle) as _;
        let adapter: OrchestratorArc<dyn crate::core::Embedder> =
            OrchestratorArc::new(LazySlotEmbedderAdapter {
                handle,
                is_python: true,
            });
        (adapter, Some(pid_slot), teardown)
    }

    fn probe_timeout(&self) -> Duration {
        Duration::from_secs(10)
    }
}

/// A switchable on ort mid-bootstrap, installed in a fresh state, with the
/// lifecycle task driving `bootstrap`.
fn start_supervised(
    launcher: std::path::PathBuf,
    max_restarts: u32,
) -> (OrchestratorArc<SwitchableEmbedder>, SearchAppState) {
    let ort: OrchestratorArc<dyn crate::core::Embedder> =
        OrchestratorArc::new(FakeOrtEmbedder::new());
    let switchable = OrchestratorArc::new(SwitchableEmbedder::new(
        ort,
        test_ort_bootstrapping_active(),
    ));
    let state = SearchAppState::new(crate::core::registry::IndexRegistry::new());
    state.install_switchable_embedder(OrchestratorArc::clone(&switchable));
    let (swap_ops, _ort_builds) = FakeSwapBackOps::new();
    let ops: OrchestratorArc<dyn PythonBootstrap> = OrchestratorArc::new(SupervisedBootstrap {
        launcher,
        max_restarts,
    });
    let swap_ops: OrchestratorArc<dyn SwapBackOps> = swap_ops as _;
    let task = tokio::spawn(drive_python_lifecycle(
        OrchestratorArc::clone(&switchable),
        state.clone(),
        ops,
        swap_ops,
        1,
        POLL,
    ));
    switchable.bootstrap_control().attach_task(task);
    (switchable, state)
}

/// Poll `cond` every 20 ms for up to [`WAIT_SECS`]; true once it holds.
async fn wait_for(mut cond: impl FnMut() -> bool) -> bool {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(WAIT_SECS);
    while tokio::time::Instant::now() < deadline {
        if cond() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    cond()
}

fn is(sw: &SwitchableEmbedder, kind: SwitchableBackendKind, s: SwitchableBootstrapState) -> bool {
    let active = sw.active();
    active.kind == kind && active.bootstrap == s
}

/// `/health` as JSON for `state`, read through the daemon socket. This file
/// is in the binary crate, where the lib's `pub(crate)` `health_report` is out
/// of reach; the socket serves the same body (#6285).
async fn health(state: &SearchAppState) -> Value {
    let socket_dir = tempfile::tempdir().expect("create the socket dir");
    let socket = socket_dir.path().join("ts.sock");
    let bound = crate::service::socket::bind(&socket)
        .await
        .expect("bind the test socket");
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(crate::service::socket::serve_until_shutdown(
        bound,
        OrchestratorArc::new(state.clone()),
        async {
            let _ = stopped.await;
        },
    ));
    let client = crate::service::daemon_client::DaemonClient::at(&socket);
    let body = client.health().await.expect("search.health failed");
    drop(stop);
    body
}

/// Python serves, its sidecar exits 0 once, and the supervisor restarts it:
/// embedding works again on a new pid and `/health` reports python ready with
/// no error and no retry scheduled. Fails on the pre-fix code: supervision
/// stopped, so no new pid appeared and every embed failed.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial]
async fn python_clean_exit_restarts_and_health_stays_python_ready_13576() {
    use SwitchableBackendKind::Python;
    use SwitchableBootstrapState::Ready;
    let (dir, launcher) = write_mock_launcher();
    std::fs::write(dir.path().join("serve-after-quit"), b"").expect("write flag");
    let (switchable, state) = start_supervised(launcher, 5);

    assert!(
        wait_for(|| is(&switchable, Python, Ready)).await,
        "the bootstrap must swap to python, got {:?}",
        switchable.active().bootstrap
    );
    let first_pid = state.current_embedderd_pid().expect("python pid");

    std::fs::write(dir.path().join("quit"), b"").expect("write quit");
    let answered = switchable.embed_batch(&["last call before exit"]).await;
    assert!(answered.is_ok(), "the call before the exit: {answered:?}");

    let deadline = tokio::time::Instant::now() + Duration::from_secs(WAIT_SECS);
    let mut recovered = false;
    while tokio::time::Instant::now() < deadline {
        let pid = state.current_embedderd_pid().unwrap_or(0);
        if pid != 0 && pid != first_pid && switchable.embed_batch(&["after"]).await.is_ok() {
            recovered = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        recovered,
        "#13576: the clean exit was never restarted (pid {:?}, was {first_pid})",
        state.current_embedderd_pid()
    );
    assert!(is(&switchable, Python, Ready), "python still serves");

    let json = health(&state).await;
    assert_eq!(json["embedder_bootstrap"], "ready");
    let py = json.get("python_bootstrap").expect("python_bootstrap");
    assert_eq!(py["active"].as_str(), Some("python"));
    assert_eq!(py["state"].as_str(), Some("ready"));
    assert!(py["last_error"].is_null(), "{py}");
    assert!(py["next_retry_at"].is_null(), "{py}");

    assert!(
        switchable
            .bootstrap_control()
            .shutdown(Duration::from_secs(5))
            .await
    );
}

/// Python serves, then every run exits 0: the restarts exhaust
/// `max_restarts`, the watchdog falls back to ort, and `/health` reports the
/// fallback with the error and the next re-arm time. Fails on the pre-fix
/// code: no give-up signal was set, so the daemon stayed on python.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial]
async fn python_clean_exits_exhaust_restarts_and_fall_back_to_ort_13576() {
    use SwitchableBackendKind::{Ort, Python};
    use SwitchableBootstrapState::{FellBackToOrt, Ready};
    let (dir, launcher) = write_mock_launcher();
    let (switchable, state) = start_supervised(launcher, 1);

    assert!(
        wait_for(|| is(&switchable, Python, Ready)).await,
        "the bootstrap must swap to python, got {:?}",
        switchable.active().bootstrap
    );
    std::fs::write(dir.path().join("quit"), b"").expect("write quit");
    let answered = switchable.embed_batch(&["last call before exit"]).await;
    assert!(answered.is_ok(), "the call before the exit: {answered:?}");

    assert!(
        wait_for(|| is(&switchable, Ort, FellBackToOrt)).await,
        "#13576: repeated clean exits must fall back to ort, got {:?} / {:?}",
        switchable.active().kind,
        switchable.active().bootstrap
    );
    assert!(
        wait_for(|| {
            let r = switchable.bootstrap_control().report();
            r.last_error.is_some() && r.next_retry_at.is_some()
        })
        .await,
        "the fallback must record why and schedule the re-arm, got {:?}",
        switchable.bootstrap_control().report()
    );
    let spawns = std::fs::read_to_string(dir.path().join("spawns")).unwrap_or_default();
    assert_eq!(
        spawns.lines().count(),
        2,
        "the first run plus max_restarts=1 restart"
    );
    assert!(
        switchable.embed_batch(&["on ort"]).await.is_ok(),
        "ort serves after the fallback"
    );

    let json = health(&state).await;
    assert_eq!(json["status"], "degraded");
    assert_eq!(json["embedder_bootstrap"], "fell_back_to_ort");
    let py = json.get("python_bootstrap").expect("python_bootstrap");
    assert_eq!(py["active"].as_str(), Some("ort"));
    assert_eq!(py["intended"].as_str(), Some("python"));
    assert_eq!(py["state"].as_str(), Some("fell_back_to_ort"));
    assert!(py["last_error"].as_str().is_some(), "{py}");
    let at = py["next_retry_at"].as_str().expect("next_retry_at");
    chrono::DateTime::parse_from_rfc3339(at).expect("RFC 3339");

    assert!(
        switchable
            .bootstrap_control()
            .shutdown(Duration::from_secs(5))
            .await
    );
}

/// #13581: python serves, a max-calls recycle starts a replacement that
/// hangs, and the old sidecar exits 0 meanwhile. Every restart exits 0 too, so
/// `max_restarts` runs out and the watchdog falls back to ort. Fails on the
/// pre-fix code: that exit ended supervision with no give-up signal, so the
/// daemon stayed on python.
/// Test: this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial]
async fn python_clean_exit_after_a_recycle_falls_back_to_ort_13581() {
    use SwitchableBackendKind::{Ort, Python};
    use SwitchableBootstrapState::{FellBackToOrt, Ready};
    // Far above the calls the bootstrap itself makes.
    const MAX_CALLS: usize = 50;
    let _calls = EnvGuard::set("TRUSTY_EMBEDDERD_RECYCLE_MAX_CALLS", &MAX_CALLS.to_string());
    let _check = EnvGuard::set("TRUSTY_EMBEDDERD_RECYCLE_CHECK_SECS", "1");
    let (dir, launcher) = write_mock_launcher();
    let (switchable, _state) = start_supervised(launcher, 1);
    assert!(
        wait_for(|| is(&switchable, Python, Ready)).await,
        "the bootstrap must swap to python, got {:?}",
        switchable.active().bootstrap
    );

    std::fs::write(dir.path().join("hang"), b"").expect("write hang");
    for _ in 0..MAX_CALLS {
        let answered = switchable.embed_batch(&["towards the recycle"]).await;
        assert!(answered.is_ok(), "a call before the recycle: {answered:?}");
    }
    assert!(
        wait_for(|| dir.path().join("hanging").exists()).await,
        "no recycle replacement was started"
    );
    std::fs::remove_file(dir.path().join("hang")).expect("remove hang");
    std::fs::write(dir.path().join("quit"), b"").expect("write quit");
    let answered = switchable.embed_batch(&["last call before exit"]).await;
    assert!(answered.is_ok(), "the call before the exit: {answered:?}");

    assert!(
        wait_for(|| is(&switchable, Ort, FellBackToOrt)).await,
        "#13581: a clean exit after a recycle must fall back to ort, got {:?} / {:?}",
        switchable.active().kind,
        switchable.active().bootstrap
    );
    assert!(
        switchable.embed_batch(&["on ort"]).await.is_ok(),
        "ort serves after the fallback"
    );
    assert!(
        switchable
            .bootstrap_control()
            .shutdown(Duration::from_secs(5))
            .await
    );
}
