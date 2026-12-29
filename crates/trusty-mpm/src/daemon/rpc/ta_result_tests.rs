//! Tests for `mpm.channels.result.send` on the daemon (#13316 S1).
//!
//! Why: the method must exist on the socket router only, and a caller the
//! kernel does not name as the pinned `ta` must be refused with the closed
//! error name, one audit line and nothing sent.
//! What: the real method over a hermetic daemon state; the real HTTP router
//! for the absent route; the daemon's own [`DaemonResultEnv`] over policy
//! files in a temp home.
//! Test: this is the test module.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::connect_info::MockConnectInfo;
use axum::http::{Request, StatusCode};
use serde_json::{Value, json};
use tower::ServiceExt as _;
use trusty_channels::policy::{Channel, Route};
use trusty_common::uds::server::{RpcResponse, RpcRouter};

use super::{DaemonResultEnv, METHODS, register, result_send_op, to_rpc};
use crate::channels::audit_log::audit_path;
use crate::channels::result_ledger::results_path;
use crate::channels::result_send::{RESULT_KIND, RESULT_SEND_METHOD, ResultEnv as _, ResultError};
use crate::channels::slack_bot::{SlackBot, host_file};
use crate::daemon::error::{CODE_FORBIDDEN, CODE_UPSTREAM_FAILED};
use crate::daemon::services::delegation_repair_caller::RepairPeer;
use crate::daemon::services::ta_caller_proof::TaPeer;
use crate::daemon::state::DaemonState;

async fn daemon() -> (Arc<DaemonState>, tempfile::TempDir) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = std::fs::canonicalize(tmp.path()).expect("canonical");
    let state = Arc::new(DaemonState::with_root_isolated_managed(root).await);
    (state, tmp)
}

fn params() -> Value {
    json!({ "key": "inst/task-1", "label": "Nightly plan", "body": "done" })
}

/// The method is on this family's socket router, under its documented name.
#[tokio::test]
async fn the_result_method_is_served_on_the_socket_router() {
    let (state, _tmp) = daemon().await;
    let router = register(RpcRouter::new(), &state);
    let names: Vec<&str> = router.method_names().collect();
    assert_eq!(names, METHODS);
    assert_eq!(METHODS, [RESULT_SEND_METHOD]);
}

/// 🔴 #13316 ruling: socket only; no HTTP path answers the method.
#[tokio::test(flavor = "multi_thread")]
async fn the_result_method_has_no_http_route() {
    let (state, _tmp) = daemon().await;
    for uri in [
        "/api/v1/channels/result-send",
        "/api/v1/channels/result",
        "/api/v1/channels/results",
        "/api/v1/channels/result/send",
    ] {
        let request = Request::builder()
            .method("POST")
            .uri(uri)
            .header("content-type", "application/json")
            .body(Body::from(params().to_string()))
            .expect("request");
        let router = crate::daemon::api::router(Arc::clone(&state)).layer(MockConnectInfo(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        ));
        let response = router.oneshot(request).await.expect("the router answers");
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{uri}");
    }
}

/// 🔴 A dispatch with no kernel peer (as over HTTP `/rpc`) and an HTTP
/// peer are `caller_unproven`: -32003, named in `data`, one audit line,
/// no ledger.
#[tokio::test(flavor = "multi_thread")]
async fn an_http_or_pidless_peer_is_caller_unproven_over_the_method() {
    let (state, _tmp) = daemon().await;
    let home = state.user_home().expect("pinned home");
    let router = register(RpcRouter::new(), &state);
    let frame =
        json!({"jsonrpc": "2.0", "id": 1, "method": RESULT_SEND_METHOD, "params": params()});
    let response: RpcResponse = router.dispatch(frame.to_string().as_bytes()).await;
    let error = response.error.expect("refused");
    assert_eq!(error.code, CODE_FORBIDDEN, "{}", error.message);
    let data = error.data.expect("data");
    assert_eq!(data["error"], "caller_unproven");
    assert_eq!(data["retryable"], false);

    let http = result_send_op(&state, TaPeer::Http, params()).await;
    assert_eq!(http.expect_err("refused").code(), "caller_unproven");
    let pidless = TaPeer::Socket(RepairPeer::Unproven("no peer pid".into()));
    let got = result_send_op(&state, pidless, params()).await;
    assert_eq!(got.expect_err("refused").code(), "caller_unproven");

    let audit = std::fs::read_to_string(audit_path(&home)).expect("audit lines");
    assert_eq!(audit.lines().count(), 3, "one per refusal: {audit}");
    assert!(
        audit
            .lines()
            .all(|l| l.contains("caller_unproven") && l.contains("result")),
        "{audit}"
    );
    assert!(!results_path(&home).exists(), "the ledger is never opened");
}

/// The JSON-RPC error carries the status's code and the closed name.
#[test]
fn a_refusal_carries_its_name_in_data() {
    let e = to_rpc(ResultError::SendOutcomeUnknown("timeout".into()));
    assert_eq!(e.code, CODE_UPSTREAM_FAILED);
    let data = e.data.expect("data");
    assert_eq!(data["error"], "send_outcome_unknown");
    assert_eq!(data["retryable"], true);
    let e = to_rpc(ResultError::KeyConflict("k".into()));
    assert_eq!(e.code, crate::daemon::error::CODE_CONFLICT);
}

/// The daemon's env with no proven caller; its bot base is never dialled.
fn env(state: &Arc<DaemonState>) -> DaemonResultEnv {
    DaemonResultEnv {
        state: Arc::clone(state),
        home: state.user_home(),
        bot: SlackBot::with_base("http://127.0.0.1:9"),
        proven: None,
    }
}

/// The daemon's pinned home, created.
fn home_of(state: &DaemonState) -> PathBuf {
    let home = state.user_home().expect("pinned home");
    std::fs::create_dir_all(&home).expect("home");
    home
}

/// Write the host ceiling under `home`: Slack may send `result` for `project`.
fn write_host(home: &Path, project: &Path) {
    let path = host_file(home);
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    let text = format!(
        "channels:\n  version: 1\n  slack:\n    enabled: true\n    connection: {{ bot_ref: \
         slack, app_ref: slack-app }}\n    kinds: [question, result]\n    projects: [\"{}\"]\n",
        project.display()
    );
    std::fs::write(&path, text).expect("write host");
}

/// Run git in `dir` with every `GIT_*` variable cleared and a fixed identity.
fn git(dir: &Path, args: &[&str]) {
    let mut cmd = trusty_common::git::command();
    cmd.current_dir(dir).args([
        "-c",
        "user.name=test",
        "-c",
        "user.email=test@example.com",
        "-c",
        "commit.gpgsign=false",
        "-c",
        "core.hooksPath=/dev/null",
    ]);
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("GIT_") {
            cmd.env_remove(key);
        }
    }
    let out = cmd.args(args).output().expect("run git");
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

/// `env.destination()` once the first policy load has finished; bounded.
async fn settled_destination(env: &DaemonResultEnv) -> Result<Route, String> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        let got = env.destination();
        let loading = got.as_ref().is_err_and(|e| e == "snapshot_never_loaded");
        if !loading || tokio::time::Instant::now() >= deadline {
            return got;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// 🔴 #13316 Fail-Open Check: the daemon's recheck refuses when no caller
/// was proven.
#[tokio::test]
async fn the_daemon_env_recheck_refuses_without_a_proven_caller() {
    let (state, _tmp) = daemon().await;
    let refused = env(&state).recheck();
    assert_eq!(refused, Err("no proven caller to recheck".to_owned()));
}

/// 🔴 #13316 Fail-Open Check: no destination before a policy load has
/// finished, and none from a denied load (a symlinked project).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_daemon_env_has_no_destination_without_a_served_policy() {
    let (state, _tmp) = daemon().await;
    let home = home_of(&state);
    std::fs::create_dir(home.join("real")).expect("real dir");
    std::os::unix::fs::symlink(home.join("real"), home.join("link")).expect("link");
    write_host(&home, &home.join("link"));
    let env = env(&state);
    // The first check starts the load and is judged before it ends.
    let cold = env.destination().expect_err("never loaded");
    assert_eq!(cold, "snapshot_never_loaded");
    let denied = settled_destination(&env).await.expect_err("denied");
    assert_eq!(denied, "snapshot_denied");
}

/// 🔴 #13316 AC1: the destination is the one route the committed policy
/// binds to `result`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_daemon_env_destination_is_the_bound_result_route() {
    let (state, _tmp) = daemon().await;
    let home = home_of(&state);
    let project = home.join("proj");
    std::fs::create_dir_all(project.join(".trusty-channels")).expect("mkdir");
    std::fs::write(
        project.join(".trusty-channels/routes.toml"),
        "version = 2\n\n[[slack.routes]]\nname = \"owner-dm\"\nrecipient = \"UOWNER\"\n\
         kinds = [\"result\"]\n",
    )
    .expect("write routes");
    git(&project, &["init", "-q", "-b", "main"]);
    git(&project, &["add", ".trusty-channels/routes.toml"]);
    git(&project, &["commit", "-q", "-m", "routes"]);
    write_host(&home, &project);
    let route = settled_destination(&env(&state)).await.expect("served");
    assert_eq!(route.name(), "owner-dm");
    assert_eq!(route.channel(), Channel::Slack);
    assert_eq!(route.recipient(), "UOWNER");
    assert!(route.allows(RESULT_KIND));
}
