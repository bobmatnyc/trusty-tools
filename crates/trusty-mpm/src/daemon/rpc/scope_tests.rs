//! Tests for the `scope.*` socket methods (#14699): the router, the error
//! frames, the store-backed liveness, and one round trip over a real socket
//! where this test process is the kernel peer.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use trusty_common::uds::server::{RpcResponse, RpcRouter, RpcServeOptions, serve_until};
use trusty_secrets::ancestry::{OsProcessTable, ProcessTable, StartTime};

use super::{METHODS, record_liveness, register, to_rpc};
use crate::daemon::state::DaemonState;
use crate::scope::ops::Liveness;
use crate::scope::{Binding, Refusal, Root, ScopeSessionKind};
use crate::session_manager::tests::{FakeTmuxDriver, make_active_test_record};
use crate::session_manager::{ManagedError, ManagedSessionState, SessionManager, SessionRecord};

async fn daemon() -> (Arc<DaemonState>, Arc<SessionManager>, tempfile::TempDir) {
    let dir = crate::test_support::hermetic_temp_dir();
    let mgr = Arc::new(
        SessionManager::new(dir.path(), FakeTmuxDriver::new())
            .await
            .expect("manager"),
    );
    let state = Arc::new(DaemonState::with_session_manager(Arc::clone(&mgr)));
    (state, mgr, dir)
}

async fn call(router: &RpcRouter, method: &str, params: Value) -> Value {
    let frame = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
    let response: RpcResponse = router.dispatch(&serde_json::to_vec(&frame).unwrap()).await;
    serde_json::to_value(response).unwrap()
}

/// `pid`'s start in Unix microseconds, the unit the wire carries (#14699).
fn unix_micros(pid: u32) -> u64 {
    OsProcessTable.start_unix_micros(pid).expect("unix start")
}

/// The raw start time of `pid`. `StartTime` is opaque outside trusty-secrets;
/// its `Debug` form is `StartTime(<raw>)`.
fn raw_start(pid: u32) -> u64 {
    let debug = format!("{:?}", OsProcessTable.start_time(pid).expect("start time"));
    debug
        .trim_start_matches("StartTime(")
        .trim_end_matches(')')
        .parse()
        .expect("raw start time")
}

async fn seed(
    mgr: &SessionManager,
    name: &str,
    pid: u32,
    kind: ScopeSessionKind,
    palace: &str,
) -> SessionRecord {
    let record = make_active_test_record(name, "t", "/tmp");
    mgr.store
        .write()
        .await
        .upsert(record.clone())
        .await
        .unwrap();
    mgr.scope()
        .register(Binding {
            session_id: record.id,
            kind,
            palace_id: palace.into(),
            root: Root {
                pid,
                start: StartTime::from_raw(raw_start(pid)),
            },
        })
        .unwrap();
    record
}

#[tokio::test]
async fn the_scope_methods_are_served_on_the_socket_router() {
    let (state, _mgr, _dir) = daemon().await;
    let router = register(RpcRouter::new(), &state);
    let mut names: Vec<&str> = router.method_names().collect();
    names.sort_unstable();
    let mut documented = METHODS.to_vec();
    documented.sort_unstable();
    assert_eq!(names, documented);
    assert_eq!(
        documented,
        [
            "scope.binding_lookup",
            "scope.grant_check",
            "scope.grant_issue",
            "scope.grant_list",
            "scope.grant_revoke"
        ]
    );
}

/// 🔴 Fail-open check: with no kernel peer (a direct dispatch, as HTTP or a
/// spawned task would be) every caller-derived method is refused, and the
/// two queries answer unbound and denied.
#[tokio::test]
async fn without_a_kernel_peer_the_methods_refuse_or_deny() {
    let (state, mgr, _dir) = daemon().await;
    let me = std::process::id();
    let a = seed(&mgr, "tm-a", me, ScopeSessionKind::Pm, "palace-a").await;
    let router = register(RpcRouter::new(), &state);
    let issue = json!({"grantee_session_id": a.id.to_string(), "target_palace_id": "palace-b",
        "verbs": ["read"], "ttl_secs": 60});
    for (method, params) in [
        ("scope.grant_issue", issue),
        ("scope.grant_revoke", json!({"grant_id": "g"})),
        ("scope.grant_list", Value::Null),
    ] {
        let frame = call(&router, method, params).await;
        assert_eq!(frame["error"]["code"], json!(-32003), "{method}: {frame}");
        assert_eq!(
            frame["error"]["data"]["error"],
            json!("no_peer"),
            "{method}: {frame}"
        );
    }
    let frame = call(
        &router,
        "scope.binding_lookup",
        json!({"chain": [{"pid": me, "start_time_us": 1}]}),
    )
    .await;
    assert_eq!(frame["result"], json!({"bound": false}), "{frame}");
    let frame = call(
        &router,
        "scope.grant_check",
        json!({"session_id": a.id.to_string(), "palace_id": "palace-b", "verb": "read"}),
    )
    .await;
    assert_eq!(
        frame["result"],
        json!({"allowed": false, "grant_id": null}),
        "{frame}"
    );
    // Malformed params are an invalid-params frame, never a success.
    let frame = call(&router, "scope.grant_check", json!({"session_id": "x"})).await;
    assert_eq!(frame["error"]["code"], json!(-32602), "{frame}");
    let frame = call(&router, "scope.binding_lookup", json!({"chain": "x"})).await;
    assert_eq!(frame["error"]["code"], json!(-32602), "{frame}");
}

#[test]
fn every_refusal_maps_to_a_code_and_names_itself_in_data() {
    for (refusal, code) in [
        (Refusal::NoPeer("x".into()), -32003),
        (Refusal::CallerUnbound("x".into()), -32003),
        (Refusal::NotPm("micro"), -32003),
        (Refusal::GranteeNotBound, -32602),
        (Refusal::InvalidPalace, -32602),
        (Refusal::InvalidVerbs, -32602),
        (Refusal::InvalidTtl, -32602),
        (Refusal::GrantNotFound, -32004),
        (Refusal::Unavailable, -32002),
    ] {
        let e = serde_json::to_value(to_rpc(&refusal)).unwrap();
        assert_eq!(e["code"], json!(code), "{refusal:?}");
        assert_eq!(e["data"], json!({"error": refusal.code()}), "{refusal:?}");
    }
}

#[test]
fn record_liveness_maps_every_state() {
    let with = |state| {
        let mut r = make_active_test_record("tm-x", "t", "/tmp");
        r.state = state;
        record_liveness(Ok(r))
    };
    assert_eq!(with(ManagedSessionState::Active), Liveness::Live);
    assert_eq!(with(ManagedSessionState::Provisioning), Liveness::Live);
    for ended in [
        ManagedSessionState::Stopped,
        ManagedSessionState::Errored,
        ManagedSessionState::Decommissioned,
        ManagedSessionState::Deleted,
    ] {
        let label = format!("{ended:?}");
        assert_eq!(with(ended), Liveness::Ended, "{label}");
    }
    assert_eq!(
        record_liveness(Err(ManagedError::SessionNotFound("x".into()))),
        Liveness::Ended
    );
    assert_eq!(
        record_liveness(Err(ManagedError::TmuxUnavailable("x".into()))),
        Liveness::Unknown
    );
}

/// A PM session whose root is this test process issues, lists, checks and
/// revokes a grant over a real socket: the kernel names this process as the
/// peer, so tm finds the issuer without any param naming it.
#[tokio::test(flavor = "multi_thread")]
async fn a_pm_round_trips_a_grant_over_the_real_socket() {
    let (state, mgr, _dir) = daemon().await;
    let me = std::process::id();
    let parent = OsProcessTable.parent(me).expect("parent");
    let pm = seed(&mgr, "tm-pm", me, ScopeSessionKind::Pm, "palace-a").await;
    // #14699: the grantee is a worker session; a PM still grants to it.
    let worker = seed(
        &mgr,
        "tm-worker",
        parent,
        ScopeSessionKind::Worker,
        "palace-w",
    )
    .await;

    let sock_dir = crate::test_support::hermetic_temp_dir();
    let socket = sock_dir.path().join("s.sock");
    let listener = trusty_common::uds::bind_hardened(&socket).expect("bind");
    let router = Arc::new(register(RpcRouter::new(), &state));
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        serve_until(&listener, router, RpcServeOptions::default(), async {
            let _ = stopped.await;
        })
        .await;
    });
    let send = |method: &'static str, params: Value| {
        let socket = socket.clone();
        async move {
            let frame = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
            let r: RpcResponse =
                trusty_common::uds::send_framed_request(&socket, &frame, Duration::from_secs(10))
                    .await
                    .expect("exchange");
            serde_json::to_value(r).unwrap()
        }
    };

    let issued = send(
        "scope.grant_issue",
        json!({"grantee_session_id": worker.id.to_string(),
        "target_palace_id": "palace-a", "verbs": ["read"], "ttl_secs": 600}),
    )
    .await;
    let grant_id = issued["result"]["grant_id"]
        .as_str()
        .unwrap_or_else(|| panic!("{issued}"))
        .to_owned();
    assert!(issued["result"]["expires_at"].is_string(), "{issued}");

    let check =
        json!({"session_id": worker.id.to_string(), "palace_id": "palace-a", "verb": "read"});
    let frame = send("scope.grant_check", check.clone()).await;
    assert_eq!(
        frame["result"],
        json!({"allowed": true, "grant_id": grant_id}),
        "{frame}"
    );

    let frame = send("scope.grant_list", json!({})).await;
    assert_eq!(
        frame["result"]["grants"][0]["grant_id"],
        json!(grant_id),
        "{frame}"
    );

    let frame = send(
        "scope.binding_lookup",
        json!({"chain": [{"pid": me, "start_time_us": unix_micros(me)}]}),
    )
    .await;
    assert_eq!(
        frame["result"]["session_id"],
        json!(pm.id.to_string()),
        "{frame}"
    );
    assert_eq!(frame["result"]["palace_id"], json!("palace-a"), "{frame}");
    assert_eq!(frame["result"]["session_kind"], json!("pm"), "{frame}");
    let frame = send(
        "scope.binding_lookup",
        json!({"chain": [{"pid": parent, "start_time_us": unix_micros(parent)}]}),
    )
    .await;
    assert_eq!(frame["result"]["session_kind"], json!("worker"), "{frame}");
    assert_eq!(frame["result"]["palace_id"], json!("palace-w"), "{frame}");

    let frame = send("scope.grant_revoke", json!({"grant_id": grant_id})).await;
    assert_eq!(
        frame["result"],
        json!({"revoked": true, "grant_id": grant_id}),
        "{frame}"
    );
    let frame = send("scope.grant_check", check).await;
    assert_eq!(
        frame["result"],
        json!({"allowed": false, "grant_id": null}),
        "{frame}"
    );

    let _ = stop.send(());
    server.await.expect("server");
}

/// #14699: a worker session whose root is this test process is refused
/// `not_pm_session` (-32003) over a real socket for an issue to another
/// session, an issue to itself, a revoke and a list.
#[tokio::test(flavor = "multi_thread")]
async fn a_worker_is_refused_every_grant_verb_over_the_real_socket() {
    let (state, mgr, _dir) = daemon().await;
    let me = std::process::id();
    let parent = OsProcessTable.parent(me).expect("parent");
    let worker = seed(&mgr, "tm-worker", me, ScopeSessionKind::Worker, "palace-w").await;
    let other = seed(&mgr, "tm-other", parent, ScopeSessionKind::Pm, "palace-o").await;

    let sock_dir = crate::test_support::hermetic_temp_dir();
    let socket = sock_dir.path().join("s.sock");
    let listener = trusty_common::uds::bind_hardened(&socket).expect("bind");
    let router = Arc::new(register(RpcRouter::new(), &state));
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        serve_until(&listener, router, RpcServeOptions::default(), async {
            let _ = stopped.await;
        })
        .await;
    });
    let send = |method: &'static str, params: Value| {
        let socket = socket.clone();
        async move {
            let frame = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
            let r: RpcResponse =
                trusty_common::uds::send_framed_request(&socket, &frame, Duration::from_secs(10))
                    .await
                    .expect("exchange");
            serde_json::to_value(r).unwrap()
        }
    };
    let issue = |grantee: &SessionRecord, palace: &str| {
        json!({"grantee_session_id": grantee.id.to_string(), "target_palace_id": palace,
            "verbs": ["read"], "ttl_secs": 600})
    };
    for (what, method, params) in [
        (
            "to another session",
            "scope.grant_issue",
            issue(&other, "palace-o"),
        ),
        ("to itself", "scope.grant_issue", issue(&worker, "palace-o")),
        ("revoke", "scope.grant_revoke", json!({"grant_id": "g"})),
        ("list", "scope.grant_list", json!({})),
    ] {
        let frame = send(method, params).await;
        assert_eq!(frame["error"]["code"], json!(-32003), "{what}: {frame}");
        assert_eq!(
            frame["error"]["data"]["error"],
            json!("not_pm_session"),
            "{what}: {frame}"
        );
    }
    for session in [&worker, &other] {
        let frame = send(
            "scope.grant_check",
            json!({"session_id": session.id.to_string(), "palace_id": "palace-o", "verb": "read"}),
        )
        .await;
        assert_eq!(frame["result"]["allowed"], json!(false), "{frame}");
    }

    let _ = stop.send(());
    server.await.expect("server");
}
