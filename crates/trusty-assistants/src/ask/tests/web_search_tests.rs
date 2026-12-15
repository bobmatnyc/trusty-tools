//! `web_search` over a scripted trusty-websearch call (#12453). No live
//! request is made.
//!
//! Why: with no Brave key the tool must run exactly the keyless search; with
//! one it must hand trusty-websearch a Brave engine in the same single call;
//! it must map ranked results to cited hits, report a Brave failure as a
//! short note, turn every other failure into a plain error, and never show
//! the key. Brave's own HTTP handling and its first-place ranking are tested
//! in trusty-websearch (`brave.rs`).
//! What: the provider runs over a scripted search function that logs each
//! call (query, limit, Brave present) and replies with a fixed report.
//! Test: this module IS the test surface.

use std::sync::{Arc, Mutex};

use serde_json::json;
use trusty_code::mcp::McpToolSet;
use trusty_code::tools::{ToolExecutor, ToolResult};
use trusty_common::credentials::Secret;
use trusty_common::credentials::test_sandbox::CredentialSandbox;
use trusty_websearch::{Brave, EngineFailure, SearchError, SearchOptions, SearchReport};

use super::{empty_servers, instance, tool_names};
use crate::ask::tools::build_registry;
use crate::ask::web_search::{KeySource, WEB_SEARCH_TOOL_NAME, WebSearchTool, resolve_brave_key};
use crate::ask::web_search_internal::{InternalProvider, SearchFn};
use crate::channels::credentials::test_env::EnvVarGuard;

/// A key value that must never reach a result.
const KEY: &str = "test-brave-key-SENTINEL-7f3a";

/// `(query, limit, Brave passed)` per search the scripted function ran.
type Asked = Arc<Mutex<Vec<(String, Option<usize>, bool)>>>;

fn key(value: Option<&'static str>) -> KeySource {
    Arc::new(move || value.map(|v| Secret::new(v.to_string())))
}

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

fn report(
    results: Vec<trusty_websearch::SearchResult>,
    failed: Vec<EngineFailure>,
) -> Result<SearchReport, SearchError> {
    Ok(SearchReport { results, failed })
}

fn brave_failed(reason: &str) -> EngineFailure {
    EngineFailure {
        engine: "brave",
        reason: reason.to_string(),
    }
}

/// A provider with key source `source` whose every search replies `reply`
/// and logs the call.
fn provider(
    source: KeySource,
    reply: Result<SearchReport, SearchError>,
) -> (InternalProvider, Asked) {
    let asked: Asked = Arc::default();
    let log = asked.clone();
    let search: SearchFn = Arc::new(
        move |query: String, options: SearchOptions, brave: Option<Brave>| {
            log.lock()
                .unwrap()
                .push((query, options.limit, brave.is_some()));
            let reply = reply.clone();
            Box::pin(async move { reply })
        },
    );
    (InternalProvider::with(source, search), asked)
}

/// An absent key and an empty key both run the keyless search alone, with
/// the default options and the plain result text.
#[tokio::test]
async fn no_key_runs_the_keyless_search_alone() {
    for value in [None, Some("")] {
        let (search, asked) = provider(key(value), report(vec![ranked(1, "s")], vec![]));
        let out = WebSearchTool::new(search)
            .execute(json!({ "query": "rust" }))
            .await;
        let ToolResult::Success { text, .. } = out else {
            panic!("{value:?}: expected results, got {out:?}");
        };
        assert_eq!(
            text,
            "web results for `rust` (cite the URL):\n[1] Internal 1\n    https://example.org/1\n    s"
        );
        assert_eq!(
            *asked.lock().unwrap(),
            [("rust".to_string(), Some(3), false)]
        );
    }
}

/// The production key source resolves `brave` through the credential
/// authority at each call: absent in a sandbox, then the env tier's
/// `BRAVE_API_KEY`, which reaches the search as a Brave engine.
#[tokio::test]
#[serial_test::serial]
async fn the_brave_key_is_resolved_by_reference_at_call_time() {
    let _sandbox = CredentialSandbox::enter();
    let (search, asked) = provider(
        Arc::new(resolve_brave_key),
        report(vec![ranked(1, "s")], vec![]),
    );
    let tool = WebSearchTool::new(search);

    tool.execute(json!({ "query": "rust" })).await;
    let _key = EnvVarGuard::set("BRAVE_API_KEY", KEY);
    let out = tool.execute(json!({ "query": "rust", "count": 2 })).await;
    let ToolResult::Success { text, .. } = out else {
        panic!("expected results, got {out:?}");
    };
    assert!(!text.contains(KEY), "the key is not in the result");
    assert_eq!(
        *asked.lock().unwrap(),
        [
            ("rust".to_string(), Some(3), false),
            ("rust".to_string(), Some(2), true)
        ],
        "one search call each, Brave only with a key"
    );
}

/// Ranked results become cited hits in rank order: title trimmed, snippet
/// cut to 300 characters, at most `count` (capped at 5) hits.
#[tokio::test]
async fn internal_results_map_to_cited_hits() {
    let long = "a".repeat(600);
    let hits = (1..=7).map(|i| ranked(i, &long)).collect();
    let (search, asked) = provider(key(None), report(hits, vec![]));
    let out = WebSearchTool::new(search)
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
    assert_eq!(
        *asked.lock().unwrap(),
        [("rust book".to_string(), Some(5), false)]
    );
}

/// Every failure that leaves no results is a plain error result, a panic
/// included; a search with no results is the "no web results" answer.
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
        let (search, _) = provider(key(None), Err(reply));
        let out = WebSearchTool::new(search)
            .execute(json!({ "query": "rust" }))
            .await;
        let ToolResult::Error { message, .. } = out else {
            panic!("{expected}: expected an error, got {out:?}");
        };
        assert!(message.starts_with("web search failed: "), "{message}");
        assert!(message.contains(expected), "{message}");
    }

    let (search, _) = provider(key(None), Err(SearchError::NoResults { failed: vec![] }));
    let out = WebSearchTool::new(search)
        .execute(json!({ "query": "rust" }))
        .await;
    assert!(
        matches!(&out, ToolResult::Success { text, .. } if text == "no web results for `rust`"),
        "{out:?}"
    );

    let panics: SearchFn = Arc::new(
        |_query: String, options: SearchOptions, _brave: Option<Brave>| {
            Box::pin(async move {
                assert_eq!(options.limit, Some(0), "a scripted library panic");
                Ok(SearchReport {
                    results: Vec::new(),
                    failed: Vec::new(),
                })
            })
        },
    );
    let out = WebSearchTool::new(InternalProvider::with(key(None), panics))
        .execute(json!({ "query": "rust" }))
        .await;
    let ToolResult::Error { message, .. } = out else {
        panic!("expected an error, got {out:?}");
    };
    assert!(message.contains("stopped unexpectedly"), "{message}");
}

/// With a key, a Brave failure keeps the keyless results and adds one note
/// line naming the reason, the key redacted; with no results it follows the
/// "no web results" line; when every engine failed it is in the error.
/// Another engine's failure adds no note.
#[tokio::test]
async fn a_brave_failure_is_a_short_note_without_the_key() {
    let reason = format!("HTTP 401 for {KEY}");
    let note = "\n(Brave search failed: HTTP 401 for [redacted]; keyless results only)";

    let failed = vec![brave_failed(&reason)];
    let (search, _) = provider(key(Some(KEY)), report(vec![ranked(1, "s")], failed));
    let out = WebSearchTool::new(search)
        .execute(json!({ "query": "rust" }))
        .await;
    let ToolResult::Success { text, .. } = out else {
        panic!("expected results, got {out:?}");
    };
    assert!(text.contains("https://example.org/1"), "{text}");
    assert!(text.ends_with(note), "{text}");
    assert!(!text.contains(KEY), "{text}");

    let none = Err(SearchError::NoResults {
        failed: vec![brave_failed(&reason)],
    });
    let (search, _) = provider(key(Some(KEY)), none);
    let out = WebSearchTool::new(search)
        .execute(json!({ "query": "rust" }))
        .await;
    assert!(
        matches!(&out, ToolResult::Success { text, .. }
            if *text == format!("no web results for `rust`{note}")),
        "{out:?}"
    );

    let all = Err(SearchError::AllFailed(vec![brave_failed(&reason)]));
    let (search, _) = provider(key(Some(KEY)), all);
    let out = WebSearchTool::new(search)
        .execute(json!({ "query": "rust" }))
        .await;
    let ToolResult::Error { message, .. } = out else {
        panic!("expected an error, got {out:?}");
    };
    assert!(
        message.contains("brave: HTTP 401 for [redacted]"),
        "{message}"
    );
    assert!(!message.contains(KEY), "{message}");

    let yahoo = vec![EngineFailure {
        engine: "yahoo",
        reason: "HTTP 403".into(),
    }];
    let (search, _) = provider(key(Some(KEY)), report(vec![ranked(1, "s")], yahoo));
    let out = WebSearchTool::new(search)
        .execute(json!({ "query": "rust" }))
        .await;
    assert!(
        matches!(&out, ToolResult::Success { text, .. } if !text.contains("failed")),
        "{out:?}"
    );
}

/// With no credential at all the ask registry still offers `web_search`.
#[tokio::test]
#[serial_test::serial]
async fn the_tool_registers_without_a_key() {
    let _sandbox = CredentialSandbox::enter();
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let set = McpToolSet::load_at(&empty_servers(&tmp), home.path()).await;
    // #12975: an owner turn; `web_search` is not offered on a read-only one.
    let tools = build_registry(&home, &set, crate::ask::AskOrigin::Cli, "ta-ask:test");
    assert!(
        tool_names(&tools.registry).contains(&WEB_SEARCH_TOOL_NAME.to_string()),
        "{:?}",
        tool_names(&tools.registry)
    );
}
