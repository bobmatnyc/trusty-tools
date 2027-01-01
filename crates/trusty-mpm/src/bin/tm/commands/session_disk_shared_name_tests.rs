//! Old-code form of the shared-name rule for `tm sessions disk` (#14104).
//!
//! Why: `a_shared_name_attributes_to_the_live_session_14104` builds rows with
//! fields the code before the fix does not have, so it cannot show a failure
//! there. This file reads the rows from a stub daemon instead.
//! Test: this file IS the test module.

use std::future::IntoFuture as _;

use super::{resolve_session_id, session_directory};

/// The tombstone is listed first; the name still leads to the live session.
#[tokio::test]
async fn disk_by_shared_name_reads_the_live_session_14104() {
    let managed = serde_json::json!({"sessions": [
        {"id": "dead", "name": "api", "state": "decommissioned",
         "persisted_state": "decommissioned"},
        {"id": "live", "name": "api", "state": "active", "persisted_state": "active"},
    ]})
    .to_string();
    let app = axum::Router::new().fallback(move |uri: axum::http::Uri| {
        let body = if uri.path() == "/api/v1/sessions/managed" {
            managed.clone()
        } else {
            r#"{"sessions": []}"#.to_string()
        };
        std::future::ready(body)
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(axum::serve(listener, app).into_future());

    let directory = session_directory(&reqwest::Client::new(), &url).await;
    assert_eq!(directory.len(), 2, "{directory:?}");
    assert_eq!(resolve_session_id(&directory, "api").expect("live"), "live");
    assert_eq!(resolve_session_id(&directory, "dead").expect("id"), "dead");
}
