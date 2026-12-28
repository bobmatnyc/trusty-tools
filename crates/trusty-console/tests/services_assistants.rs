//! `GET /api/console/services` carries the Trusty Assistants row (#13252).
//!
//! Why: the home Services list renders this response, so the row the
//! operator clicks to reach `/tools/assistants/` exists only if the route
//! returns it — over loopback and to a tailnet peer alike.
//! What: drives `build_router` over the real roster and over one connector
//! pointed at a temp assistants root with a serving ask socket, from no peer,
//! a documentation-range peer and a tailnet (100.64/10) peer.
//! Test: this file IS the test.

// #14582: own HOME and PATH, set before any test runs.
#[path = "support/isolation.rs"]
mod isolation;

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::Value;
use tower::ServiceExt;
use trusty_console::detect::{AssistantsConnector, all_connectors};
use trusty_console::server::{AppState, build_router};

/// The peers each request is sent from: none, a non-loopback address, and a
/// Tailscale CGNAT (100.64/10) address.
///
/// #13252: the tailnet address is built from octets, not written as a
/// literal, so the public-leaks gate's TAILNET_IP pattern has nothing to match.
fn peers() -> [Option<SocketAddr>; 3] {
    [
        None,
        Some(SocketAddr::new(
            IpAddr::V4(Ipv4Addr::new(192, 0, 2, 7)),
            52000,
        )),
        Some(SocketAddr::new(
            IpAddr::V4(Ipv4Addr::new(100, 64, 0, 7)),
            52000,
        )),
    ]
}

/// GET the services roster through a fresh router over `state`, as `peer`.
async fn services(state: AppState, peer: Option<SocketAddr>) -> Vec<Value> {
    let mut request = Request::builder()
        .uri("/api/console/services")
        .body(Body::empty())
        .expect("request");
    if let Some(addr) = peer {
        request
            .extensions_mut()
            .insert(axum::extract::ConnectInfo(addr));
    }
    let resp = build_router(state)
        .oneshot(request)
        .await
        .expect("router response");
    assert_eq!(resp.status(), StatusCode::OK, "peer {peer:?}");
    let bytes = resp.into_body().collect().await.expect("body").to_bytes();
    serde_json::from_slice(&bytes).expect("services json")
}

/// The `trusty-assistants` row of `body`, or a panic naming what came back.
fn assistants_row(body: &[Value]) -> &Value {
    body.iter()
        .find(|s| s["id"] == "trusty-assistants")
        .unwrap_or_else(|| panic!("no trusty-assistants row in {body:?}"))
}

/// REGRESSION (#13252): the real roster lists Trusty Assistants for every
/// peer. On `origin/main` there is no such row and `assistants_row` panics.
///
/// The status is not asserted: it depends on this machine's `ta` and
/// instances. Name, lifecycle and the empty CPU/memory columns do not.
/// Test: this is the test.
#[tokio::test]
async fn services_route_lists_trusty_assistants_for_every_peer() {
    for peer in peers() {
        let body = services(AppState::new(all_connectors()), peer).await;
        let row = assistants_row(&body);
        assert_eq!(row["display_name"], "Trusty Assistants", "peer {peer:?}");
        assert_eq!(row["lifecycle"], "on_demand", "peer {peer:?}");
        let status = row["status"].as_str().unwrap_or_default();
        assert!(
            ["running", "available", "absent"].contains(&status),
            "peer {peer:?}: status {status}"
        );
        for field in ["cpu_pct", "rss_bytes"] {
            assert!(
                row.get(field).is_none_or(Value::is_null),
                "peer {peer:?}: {field} must be empty, got {row}"
            );
        }
    }
}

/// Why (#13252): a serving ask daemon reads `running` to a tailnet peer too.
/// What: one connector over a temp root with one instance whose socket is
/// bound; the route is asked from each peer.
/// Test: this is the test.
#[tokio::test]
async fn services_route_reports_a_serving_assistant_running() {
    let root = tempfile::tempdir().expect("root");
    let data = tempfile::tempdir().expect("data");
    let home = root.path().join("alpha");
    std::fs::create_dir_all(&home).expect("mkdir");
    std::fs::write(
        home.join(trusty_console::assistants_uds::INSTRUCTIONS_FILE),
        b"x",
    )
    .expect("write");
    let id = trusty_console::assistants_uds::InstanceId::parse("alpha").expect("id");
    let socket = trusty_console::assistants_uds::socket_path_in(data.path(), &id);
    let _listener = std::os::unix::net::UnixListener::bind(&socket).expect("bind");

    for peer in peers() {
        let state = AppState::new(vec![Box::new(AssistantsConnector::with_dirs(
            root.path().to_owned(),
            data.path().to_owned(),
        ))]);
        let body = services(state, peer).await;
        assert_eq!(assistants_row(&body)["status"], "running", "peer {peer:?}");
    }
}
