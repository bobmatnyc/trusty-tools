//! `web_search` against a loopback stub (#12453). No live request is made.
//!
//! Why: Brave used alone must answer exactly "no search key is set" without a
//! request when no key exists; the registered pick must use the internal
//! provider without a Brave key and Brave with one; every provider must map
//! its reply to cited results, turn every failure into a plain error, and
//! never show the key.
//! What: an axum stub records each request's token header and query string
//! and replies with a fixed status and body; the internal provider runs over
//! a scripted search function instead of trusty-websearch's live engines.
//! Test: this module IS the test surface.

use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use trusty_code::mcp::McpToolSet;
use trusty_code::tools::{ToolExecutor, ToolResult};
use trusty_common::credentials::Secret;
use trusty_common::credentials::test_sandbox::CredentialSandbox;
use trusty_websearch::{EngineFailure, SearchError};

use super::{empty_servers, instance, tool_names};
use crate::ask::tools::build_registry;
use crate::ask::web_search::{
    BraveSearch, KeySource, MAX_BODY_BYTES, NO_SEARCH_KEY, PickedSearch, WEB_SEARCH_TOOL_NAME,
    WebSearchTool, resolve_brave_key,
};
use crate::ask::web_search_internal::{InternalProvider, SearchFn};
use crate::channels::credentials::test_env::EnvVarGuard;

/// A key value that must never reach a result.
const KEY: &str = "test-brave-key-SENTINEL-7f3a";

/// `(token header, query string)` per request the stub served.
type Calls = Arc<Mutex<Vec<(Option<String>, String)>>>;

/// How the stub sends its body.
#[derive(Clone, Copy, Debug)]
enum Delivery {
    /// One body with a `Content-Length`.
    Whole,
    /// 16 KiB chunks, no `Content-Length`.
    Chunked,
}

/// Serve `body` with `status` on loopback; returns the URL and the call log.
/// A 3xx carries `Location: /landing`, which would serve results.
async fn stub(status: u16, body: String, send: Delivery) -> (String, Calls) {
    use axum::body::Body;
    use axum::extract::RawQuery;
    use axum::http::{HeaderMap, StatusCode, header};
    use axum::response::{IntoResponse, Response};
    use axum::{Router, routing::any};
    let calls: Calls = Arc::default();
    let log = calls.clone();
    let landing_log = calls.clone();
    let app = Router::new()
        .route(
            "/search",
            any(move |headers: HeaderMap, RawQuery(query): RawQuery| {
                let log = log.clone();
                let body = body.clone();
                async move {
                    let token = headers
                        .get("x-subscription-token")
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_string);
                    log.lock().unwrap().push((token, query.unwrap_or_default()));
                    let status = StatusCode::from_u16(status).unwrap();
                    let mut resp: Response = match send {
                        Delivery::Whole => (status, body).into_response(),
                        Delivery::Chunked => {
                            let chunks: Vec<Result<Vec<u8>, std::io::Error>> = body
                                .into_bytes()
                                .chunks(16 * 1024)
                                .map(|c| Ok(c.to_vec()))
                                .collect();
                            let stream = Body::from_stream(futures::stream::iter(chunks));
                            (status, stream).into_response()
                        }
                    };
                    if status.is_redirection() {
                        resp.headers_mut()
                            .insert(header::LOCATION, "/landing".parse().unwrap());
                    }
                    resp
                }
            }),
        )
        .route(
            "/landing",
            any(move |headers: HeaderMap| {
                let log = landing_log.clone();
                async move {
                    let token = headers
                        .get("x-subscription-token")
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_string);
                    log.lock().unwrap().push((token, "landing".to_string()));
                    brave_body(1)
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}/search"), calls)
}

fn key(value: Option<&'static str>) -> KeySource {
    Arc::new(move || value.map(|v| Secret::new(v.to_string())))
}

fn tool(url: &str, source: KeySource) -> WebSearchTool {
    WebSearchTool::new(Arc::new(BraveSearch::with(url, source)))
}

/// `n` Brave-shaped hits with HTML in the title and snippet.
fn brave_body(n: usize) -> String {
    let results: Vec<Value> = (1..=n)
        .map(|i| {
            json!({
                "title": format!("<strong>Rust</strong> &amp; Cargo {i}"),
                "url": format!("https://example.com/{i}"),
                "description": format!("The <strong>Rust</strong> book, part {i}."),
            })
        })
        .collect();
    json!({ "web": { "results": results } }).to_string()
}

/// An absent key and an empty key both answer exactly the text.
#[tokio::test]
async fn no_key_answers_the_exact_text_and_makes_no_request() {
    for value in [None, Some("")] {
        let (url, calls) = stub(200, brave_body(1), Delivery::Whole).await;
        let out = tool(&url, key(value))
            .execute(json!({ "query": "rust" }))
            .await;
        assert!(
            matches!(&out, ToolResult::Success { text, .. } if text == NO_SEARCH_KEY),
            "{value:?}: {out:?}"
        );
        assert!(calls.lock().unwrap().is_empty(), "{value:?}: no request");
    }
}

/// The production key source resolves `brave` through the credential
/// authority: absent in a sandbox, then the env tier's `BRAVE_API_KEY`.
#[tokio::test]
#[serial_test::serial]
async fn the_brave_key_is_resolved_by_reference_at_call_time() {
    let _sandbox = CredentialSandbox::enter();
    let (url, calls) = stub(200, brave_body(1), Delivery::Whole).await;
    let search = tool(&url, Arc::new(resolve_brave_key));

    let out = search.execute(json!({ "query": "rust" })).await;
    assert!(
        matches!(&out, ToolResult::Success { text, .. } if text == NO_SEARCH_KEY),
        "{out:?}"
    );
    assert!(calls.lock().unwrap().is_empty(), "no request without a key");

    let _key = EnvVarGuard::set("BRAVE_API_KEY", KEY);
    let out = search.execute(json!({ "query": "rust" })).await;
    let ToolResult::Success { text, .. } = out else {
        panic!("expected results");
    };
    assert!(text.contains("https://example.com/1"), "{text}");
    assert!(!text.contains(KEY), "the key is not in the result");
    assert_eq!(calls.lock().unwrap()[0].0.as_deref(), Some(KEY));
}

#[tokio::test]
async fn a_200_response_maps_to_cited_results() {
    let (url, calls) = stub(200, brave_body(7), Delivery::Whole).await;
    let out = tool(&url, key(Some(KEY)))
        .execute(json!({ "query": "rust book", "count": 9 }))
        .await;
    let ToolResult::Success { text, .. } = out else {
        panic!("expected results, got {out:?}");
    };
    assert!(text.contains("[1] Rust & Cargo 1"), "{text}");
    assert!(text.contains("https://example.com/1"), "{text}");
    assert!(text.contains("The Rust book, part 1."), "{text}");
    assert!(text.contains("[5] "), "{text}");
    assert!(!text.contains("[6] "), "count is capped at 5: {text}");
    assert!(!text.contains('<'), "tags are stripped: {text}");
    assert!(!text.contains(KEY), "the key is not in the result");

    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].0.as_deref(),
        Some(KEY),
        "the key is sent as the header"
    );
    assert!(calls[0].1.contains("count=5"), "{}", calls[0].1);
    assert!(calls[0].1.contains("q=rust+book") || calls[0].1.contains("q=rust%20book"));
}

#[tokio::test]
async fn a_failed_or_malformed_response_is_an_error_without_the_key() {
    let oversize = format!("{{\"pad\":\"{}\"}}", "x".repeat(MAX_BODY_BYTES));
    let cases = [
        (
            500,
            format!("server error, token {KEY}"),
            Delivery::Whole,
            "HTTP 500",
        ),
        // No redirect is followed, so the token never reaches `/landing`.
        (302, String::new(), Delivery::Whole, "HTTP 302"),
        (
            200,
            "not json".to_string(),
            Delivery::Whole,
            "not the expected JSON",
        ),
        (200, oversize.clone(), Delivery::Whole, "over"),
        // No `Content-Length`: only the per-chunk check stops it.
        (200, oversize, Delivery::Chunked, "over"),
    ];
    for (status, body, send, expected) in cases {
        let (url, calls) = stub(status, body, send).await;
        let out = tool(&url, key(Some(KEY)))
            .execute(json!({ "query": "rust" }))
            .await;
        let ToolResult::Error { message, .. } = out else {
            panic!("HTTP {status} {send:?}: expected an error, got {out:?}");
        };
        assert!(message.contains(expected), "{message}");
        assert!(!message.contains(KEY), "the key is not in the error");
        assert_eq!(calls.lock().unwrap().len(), 1);
    }

    // Nothing listening: a network error, not a panic.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    let out = tool(&format!("http://{addr}/search"), key(Some(KEY)))
        .execute(json!({ "query": "rust" }))
        .await;
    let ToolResult::Error { message, .. } = out else {
        panic!("expected a network error, got {out:?}");
    };
    assert!(message.contains("request failed"), "{message}");
    assert!(!message.contains(KEY), "the key is not in the error");
}

/// `(query, n)` per search the scripted internal provider ran.
type Asked = Arc<Mutex<Vec<(String, usize)>>>;

/// One trusty-websearch result at `rank`, title padded with spaces.
fn ranked(rank: usize, snippet: &str) -> trusty_websearch::SearchResult {
    trusty_websearch::SearchResult {
        rank,
        title: format!("  Internal {rank} "),
        url: format!("https://example.org/{rank}"),
        snippet: snippet.to_string(),
        date: None,
        engines: vec!["duckduckgo"],
    }
}

/// An internal provider whose every search replies `reply` and logs the call.
fn internal(
    reply: Result<Vec<trusty_websearch::SearchResult>, SearchError>,
) -> (InternalProvider, Asked) {
    let asked: Asked = Arc::default();
    let log = asked.clone();
    let search: SearchFn = Arc::new(move |query: String, n: usize| {
        log.lock().unwrap().push((query, n));
        let reply = reply.clone();
        Box::pin(async move { reply })
    });
    (InternalProvider::with(search), asked)
}

/// Ranked results become cited hits: title trimmed, snippet cut to 300
/// characters, at most `count` (capped at 5) hits.
#[tokio::test]
async fn internal_results_map_to_cited_hits() {
    let long = "a".repeat(600);
    let hits = (1..=7).map(|i| ranked(i, &long)).collect();
    let (provider, asked) = internal(Ok(hits));
    let out = WebSearchTool::new(Arc::new(provider))
        .execute(json!({ "query": "rust book", "count": 9 }))
        .await;
    let ToolResult::Success { text, .. } = out else {
        panic!("expected results, got {out:?}");
    };
    assert!(text.contains("[1] Internal 1\n"), "{text}");
    assert!(text.contains("https://example.org/1"), "{text}");
    assert!(text.contains(&"a".repeat(300)), "{text}");
    assert!(
        !text.contains(&"a".repeat(301)),
        "snippet cut to 300: {text}"
    );
    assert!(text.contains("[5] "), "{text}");
    assert!(!text.contains("[6] "), "count is capped at 5: {text}");
    assert_eq!(*asked.lock().unwrap(), [("rust book".to_string(), 5)]);
}

/// Every internal failure is a plain error result, a panic included; a
/// search with no results is the "no web results" answer.
#[tokio::test]
async fn internal_errors_are_plain_tool_errors() {
    let all_failed = SearchError::AllFailed(vec![EngineFailure {
        engine: "yahoo",
        reason: "HTTP 403".into(),
    }]);
    for (reply, expected) in [
        (all_failed, "yahoo: HTTP 403"),
        (SearchError::EmptyQuery, "The query is empty"),
    ] {
        let (provider, _) = internal(Err(reply));
        let out = WebSearchTool::new(Arc::new(provider))
            .execute(json!({ "query": "rust" }))
            .await;
        let ToolResult::Error { message, .. } = out else {
            panic!("{expected}: expected an error, got {out:?}");
        };
        assert!(message.starts_with("web search failed: "), "{message}");
        assert!(message.contains(expected), "{message}");
    }

    let (provider, _) = internal(Err(SearchError::NoResults { failed: vec![] }));
    let out = WebSearchTool::new(Arc::new(provider))
        .execute(json!({ "query": "rust" }))
        .await;
    assert!(
        matches!(&out, ToolResult::Success { text, .. } if text == "no web results for `rust`"),
        "{out:?}"
    );

    let panics: SearchFn = Arc::new(|_query: String, n: usize| {
        Box::pin(async move {
            assert_eq!(n, 0, "a scripted library panic");
            Ok(Vec::new())
        })
    });
    let out = WebSearchTool::new(Arc::new(InternalProvider::with(panics)))
        .execute(json!({ "query": "rust" }))
        .await;
    let ToolResult::Error { message, .. } = out else {
        panic!("expected an error, got {out:?}");
    };
    assert!(message.contains("stopped unexpectedly"), "{message}");
}

/// The registered pick resolves `brave` at each call: absent in a sandbox, so
/// the internal provider answers and Brave gets no request; then the env
/// tier's `BRAVE_API_KEY`, so Brave answers and the internal one is not asked.
#[tokio::test]
#[serial_test::serial]
async fn the_pick_is_internal_without_a_brave_key_and_brave_with_one() {
    let _sandbox = CredentialSandbox::enter();
    let (url, calls) = stub(200, brave_body(1), Delivery::Whole).await;
    let (provider, asked) = internal(Ok(vec![ranked(1, "from the internal search")]));
    let picked = PickedSearch::with(
        BraveSearch::with(&url, Arc::new(resolve_brave_key)),
        Arc::new(provider),
    );
    let search = WebSearchTool::new(Arc::new(picked));

    let out = search.execute(json!({ "query": "rust" })).await;
    let ToolResult::Success { text, .. } = out else {
        panic!("expected internal results, got {out:?}");
    };
    assert!(text.contains("https://example.org/1"), "{text}");
    assert_ne!(text, NO_SEARCH_KEY);
    assert!(calls.lock().unwrap().is_empty(), "no Brave request");
    assert_eq!(asked.lock().unwrap().len(), 1);

    let _key = EnvVarGuard::set("BRAVE_API_KEY", KEY);
    let out = search.execute(json!({ "query": "rust" })).await;
    let ToolResult::Success { text, .. } = out else {
        panic!("expected Brave results, got {out:?}");
    };
    assert!(text.contains("https://example.com/1"), "{text}");
    assert!(!text.contains(KEY), "the key is not in the result");
    assert_eq!(calls.lock().unwrap()[0].0.as_deref(), Some(KEY));
    assert_eq!(asked.lock().unwrap().len(), 1, "internal not asked");
}

/// With no credential at all the ask registry still offers `web_search`.
#[tokio::test]
#[serial_test::serial]
async fn the_tool_registers_without_a_key() {
    let _sandbox = CredentialSandbox::enter();
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let set = McpToolSet::load_at(&empty_servers(&tmp), home.path()).await;
    let tools = build_registry(&home, &set);
    assert!(
        tool_names(&tools.registry).contains(&WEB_SEARCH_TOOL_NAME.to_string()),
        "{:?}",
        tool_names(&tools.registry)
    );
}
