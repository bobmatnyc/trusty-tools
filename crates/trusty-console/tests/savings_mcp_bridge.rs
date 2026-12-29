//! `/api/console/savings` reaches trusty-mpm's `savings_trend` tool (#11038).
//!
//! Why: the page trusts this route to pass the tool's JSON on unchanged and to
//! tell "no answer" and "older tm" from a zero.
//! What: ONE test, because the stub `trusty-mpm` is found by a process-wide
//! `PATH` change, as in `disk_mcp_bridge.rs`. The real router runs against a
//! stdio MCP stub whose tool list and reply come from files.
//! Test: this file IS the test.

// #14582: own HOME and PATH, set before any test runs.
#[path = "support/isolation.rs"]
mod isolation;

use std::fs;
use std::path::Path;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use trusty_console::server::{AppState, build_router};

const STUB: &str = r#"#!/bin/sh
# Stub trusty-mpm stdio MCP server (#11038 test double).
here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$here/requests.log"
  case "$line" in
    *'"method":"notifications/'*) continue ;;
  esac
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  [ -n "$id" ] || continue
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2024-11-05","serverInfo":{"name":"trusty-mpm-stub","version":"0.0.0"}}}\n' "$id"
      ;;
    *'"method":"tools/list"'*)
      printf '{"jsonrpc":"2.0","id":%s,' "$id"
      cat "$here/tools.json"
      ;;
    *'"method":"tools/call"'*)
      printf '{"jsonrpc":"2.0","id":%s,' "$id"
      cat "$here/reply.json"
      ;;
    *)
      printf '{"jsonrpc":"2.0","id":%s,"result":{}}\n' "$id"
      ;;
  esac
done
"#;

fn trend() -> Value {
    json!({
        "days": [{
            "day": "2026-11-20",
            "surfaces": { "tm": {
                "compress_rows": 2, "tokens_compressed": 100,
                "tokens_saved": null, "unknown_saved_rows": 2
            }},
            "opportunity_partial": true
        }],
        "totals": { "tm": {
            "compress_rows": 2, "tokens_compressed": 100,
            "tokens_saved": null, "unknown_saved_rows": 2
        }},
        "rewrite": { "state": "off", "as_of": "2026-11-20" }
    })
}

/// Write the rest of a JSON-RPC frame: `{"key": value}` without its first brace.
fn write_frame(path: &Path, key: &str, value: &Value) {
    fs::write(path, format!("\"{key}\":{value}}}\n")).expect("write frame");
}

fn list_tools(dir: &Path, names: &[&str]) {
    let tools: Vec<Value> = names
        .iter()
        .map(|name| json!({ "name": name, "description": "stub", "inputSchema": {} }))
        .collect();
    write_frame(
        &dir.join("tools.json"),
        "result",
        &json!({ "tools": tools }),
    );
}

/// One GET against the real router: its status and JSON body.
async fn get(state: &AppState, uri: &str) -> (StatusCode, Value) {
    let request = Request::builder()
        .uri(uri)
        .body(Body::empty())
        .expect("request");
    let resp = build_router(state.clone())
        .oneshot(request)
        .await
        .expect("response");
    let status = resp.status();
    let bytes = resp.into_body().collect().await.expect("body").to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// The `days` of every tool call the stub has seen.
fn days_sent(dir: &Path) -> Vec<Value> {
    fs::read_to_string(dir.join("requests.log"))
        .unwrap_or_default()
        .lines()
        .filter(|l| l.contains("\"tools/call\""))
        .map(|l| serde_json::from_str::<Value>(l).expect("frame"))
        .inspect(|call| assert_eq!(call["params"]["name"], "savings_trend"))
        .map(|call| call["params"]["arguments"]["days"].clone())
        .collect()
}

#[tokio::test]
async fn the_savings_route_passes_the_tool_answer_on_and_names_each_failure() {
    let dir = tempfile::tempdir().expect("tempdir");
    let dir = dir.path();
    trusty_common::exec_stub::write_executable(&dir.join("trusty-mpm"), STUB).expect("write stub");
    let path = std::env::var("PATH").unwrap_or_default();
    // SAFETY: this integration binary holds exactly one test, so no other
    // thread is reading the environment while it is written.
    unsafe {
        std::env::set_var("PATH", format!("{}:{path}", dir.display()));
    }
    list_tools(dir, &["console_metrics", "savings_trend"]);
    let text = trend().to_string();
    write_frame(
        &dir.join("reply.json"),
        "result",
        &json!({ "content": [{ "type": "text", "text": text }] }),
    );
    let state = AppState::new(Vec::new());

    // The answer is the tool's JSON: null stays null.
    let (status, body) = get(&state, "/api/console/savings?days=7").await;
    assert_eq!((status, &body), (StatusCode::OK, &trend()));
    let (status, _) = get(&state, "/api/console/savings").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(days_sent(dir), [7, 14]);

    // A `days` the tool would refuse is a 400 in words, and is not sent.
    for bad in ["0", "15", "-1", "abc", "99999999999999999999"] {
        let (status, body) = get(&state, &format!("/api/console/savings?days={bad}")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "days={bad}");
        assert!(
            body["hint"].as_str().is_some_and(|h| h.contains("1 to 14")),
            "days={bad}: {body}"
        );
    }
    assert_eq!(days_sent(dir).len(), 2);

    // No daemon behind the bridge: unavailable, and its error text stays here.
    write_frame(
        &dir.join("reply.json"),
        "error",
        &json!({ "code": -32000, "message": "no daemon at /Users/x/private.sock" }),
    );
    let (status, body) = get(&state, "/api/console/savings").await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    assert_eq!(body["status"], "unavailable", "{body}");
    assert!(!body.to_string().contains("private"), "{body}");

    // A tool error arrives as text in a normal reply: never a 200.
    write_frame(
        &dir.join("reply.json"),
        "result",
        &json!({ "content": [{ "type": "text", "text": "private words" }], "isError": true }),
    );
    let (status, body) = get(&AppState::new(Vec::new()), "/api/console/savings").await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    assert_eq!(body["status"], "unavailable", "{body}");
    assert!(!body.to_string().contains("private"), "{body}");

    // An older tm without the tool: unavailable, with what to do.
    list_tools(dir, &["console_metrics"]);
    let (status, body) = get(&AppState::new(Vec::new()), "/api/console/savings").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert!(body["hint"].as_str().is_some(), "{body}");
}
