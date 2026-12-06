//! Tests for [`super`]: `append_to_document` against a `wiremock` server
//! through [`BaseClient::with_loopback_root`] (#12453).

use serde_json::json;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;

const DOC_ID: &str = "doc-synthetic-01";
const DOC_PATH: &str = "/docs.googleapis.com/v1/documents/doc-synthetic-01";

/// A server whose metadata read answers `status` with `body`, and whose
/// `batchUpdate` accepts any write; the client routed to it.
async fn docs_server(status: u16, body: Value) -> (MockServer, BaseClient) {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(DOC_PATH))
        .respond_with(ResponseTemplate::new(status).set_body_json(body))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"replies": [{}]})))
        .mount(&server)
        .await;
    let client = BaseClient::for_test_with_token("a")
        .with_loopback_root(&server.uri())
        .expect("loopback root");
    (server, client)
}

/// The bodies of the POST requests `server` received.
async fn posts(server: &MockServer) -> Vec<Value> {
    server
        .received_requests()
        .await
        .expect("request recording is on")
        .iter()
        .filter(|r| r.method.to_string() == "POST")
        .map(|r| serde_json::from_slice(&r.body).unwrap_or(Value::Null))
        .collect()
}

/// Why: #12453 — after a refused metadata read, `append_to_document` used to
/// insert at index 1 (the top of the document) and write anyway.
/// What: a 403 read and a read with no end index each return an `Err` naming
/// the cause, and the server receives no write; a readable document gets one
/// write at its end, so the recorder is shown to see writes.
/// Test: self-contained.
#[tokio::test(flavor = "current_thread")]
async fn a_refused_metadata_read_fails_and_sends_no_write() {
    let args = json!({"account": "a", "document_id": DOC_ID, "text": "Synthetic line.\n"});
    let refusals = [
        (403, json!({"error": {"code": 403}}), "refused (HTTP 403)"),
        (
            200,
            json!({"title": "Synthetic", "body": {}}),
            "no end index",
        ),
    ];
    for (status, body, cause) in refusals {
        let (server, client) = docs_server(status, body).await;
        let result = append_to_document(&client, args.clone()).await;
        let err = result.expect_err("a refused metadata read is an error");
        assert!(err.to_string().contains(cause), "{status}: {err}");
        assert!(
            posts(&server).await.is_empty(),
            "{status}: a write was sent"
        );
    }
    let doc = json!({"body": {"content": [{"endIndex": 1}, {"endIndex": 12}]}});
    let (server, client) = docs_server(200, doc).await;
    append_to_document(&client, args)
        .await
        .expect("a readable document is appended to");
    let sent = posts(&server).await;
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(
        sent[0]["requests"][0]["insertText"]["location"]["index"],
        11
    );
}
