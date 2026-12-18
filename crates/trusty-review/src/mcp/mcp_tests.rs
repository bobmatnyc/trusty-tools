//! Unit and integration tests for `mcp::dispatch` and `mcp::dispatch_deferred`.
//!
//! Why: split from `mcp/mod.rs` to keep that file under the 500-line cap while
//! preserving full test coverage for the MCP dispatcher, deferred-startup path
//! (issue #1739), tools/list handler, and the binary stdio smoke test (#950).
//! What: exercises `dispatch` with synthetic `Request` values for initialize,
//! tools/list, tools/call, notification suppression, and error paths; also
//! covers `dispatch_deferred` for the three deferred-state outcomes (not-yet-
//! ready/dropped-sender, build-failed, and ready); includes the in-process
//! tools/list name-verification test and the #[ignore]-gated binary stdio
//! spawn test (closes #950).
//! Test: this is the test module; each `#[test]` / `#[tokio::test]` is a
//! self-contained unit or integration test.

use super::*;
use serde_json::json;
use std::collections::HashSet;
use std::sync::Arc;
use trusty_mcp::error_codes;

use crate::{
    config::ReviewConfig,
    integrations::search_client::{
        EmbedderState, HealthResponse as SearchHealth, IndexInfo, SearchClient, SearchClientError,
        SearchResult,
    },
    llm::{LlmError, LlmProvider, LlmRequest, LlmResponse},
    service::AppState,
};
use async_trait::async_trait;

// ── Fake LLM ──────────────────────────────────────────────────────────────

struct FakeLlm;

#[async_trait]
impl LlmProvider for FakeLlm {
    fn name(&self) -> &str {
        "fake-mcp-test"
    }

    async fn complete(&self, req: LlmRequest) -> Result<LlmResponse, LlmError> {
        Ok(LlmResponse {
            text: r#"{"verdict":"APPROVE","summary":"ok","findings":[]}"#.into(),
            model: req.model.clone(),
            input_tokens: 1,
            output_tokens: 1,
            latency_ms: 0,
            cost_usd: 0.0,
            finish_reason: None,
        })
    }
}

// ── Fake search ───────────────────────────────────────────────────────────

struct FakeSearch;

#[async_trait]
impl SearchClient for FakeSearch {
    // #6686: the per-index probe the gate decides on. This stand-in reports a
    // fully-ready index so the fake exercises the branch under test, not this one.
    async fn index_status(
        &self,
        index_id: &str,
    ) -> Result<crate::integrations::search_client::IndexStatusResponse, SearchClientError> {
        Ok(crate::integrations::search_client::IndexStatusResponse::ready(index_id))
    }

    async fn health(&self) -> Result<SearchHealth, SearchClientError> {
        Ok(SearchHealth {
            status: "ok".into(),
            embedder: EmbedderState::Bool(true),
            warmboot_summary: None,
        })
    }

    async fn list_indexes(&self) -> Result<Vec<IndexInfo>, SearchClientError> {
        Ok(vec![])
    }

    async fn search(
        &self,
        _: &str,
        _: &str,
        _: Option<u32>,
    ) -> Result<Vec<SearchResult>, SearchClientError> {
        Ok(vec![])
    }
}

/// Build a minimal `AppState` suitable for unit tests.  Only `review_health`
/// and protocol-level dispatch are exercised here; the FakeLlm is present to
/// satisfy the constructor but is never called.
fn test_state() -> AppState {
    let config = ReviewConfig::load(None);
    AppState::new(config, Arc::new(FakeLlm), Arc::new(FakeSearch), None)
}

fn make_req(method: &str, params: Value) -> Request {
    Request {
        jsonrpc: Some("2.0".into()),
        id: Some(json!(1)),
        method: method.into(),
        params: Some(params),
    }
}

#[tokio::test]
async fn dispatch_initialize_returns_server_info() {
    let state = test_state();
    let req = make_req("initialize", json!({}));
    let resp = dispatch(req, &state).await;
    let result = resp.result.expect("expected result");
    assert_eq!(result["serverInfo"]["name"], "trusty-review");
    assert!(result["serverInfo"]["version"].is_string());
    assert_eq!(result["protocolVersion"], "2024-11-05");
}

#[tokio::test]
async fn dispatch_unknown_tool_returns_method_not_found() {
    let state = test_state();
    let req = make_req("not_a_tool", json!({}));
    let resp = dispatch(req, &state).await;
    let err = resp.error.expect("expected error");
    assert_eq!(err.code, error_codes::METHOD_NOT_FOUND);
}

#[tokio::test]
async fn dispatch_notification_is_suppressed() {
    let state = test_state();
    let req = Request {
        jsonrpc: Some("2.0".into()),
        id: None, // notification — no id
        method: "notifications/initialized".into(),
        params: None,
    };
    let resp = dispatch(req, &state).await;
    assert!(resp.suppress, "notification must be suppressed");
}

#[tokio::test]
async fn dispatch_review_health_via_bare_method() {
    let state = test_state();
    let req = make_req("review_health", json!({}));
    let resp = dispatch(req, &state).await;
    let result = resp.result.expect("expected result");
    // review_health wraps the payload in {content:[{type:text,text:...}]}
    let text = result["content"][0]["text"].as_str().expect("text field");
    let health: Value = serde_json::from_str(text).expect("valid JSON in text");
    assert_eq!(health["status"], "ok");
    assert!(health["version"].is_string());
}

#[tokio::test]
async fn dispatch_review_health_via_tools_call() {
    let state = test_state();
    let req = make_req(
        "tools/call",
        json!({ "name": "review_health", "arguments": {} }),
    );
    let resp = dispatch(req, &state).await;
    let result = resp.result.expect("expected result");
    let text = result["content"][0]["text"].as_str().expect("text field");
    let health: Value = serde_json::from_str(text).expect("valid JSON in text");
    assert_eq!(health["status"], "ok");
}

#[tokio::test]
async fn dispatch_rejects_wrong_jsonrpc_version() {
    let state = test_state();
    let req = Request {
        jsonrpc: Some("1.0".into()),
        id: Some(json!(7)),
        method: "review_health".into(),
        params: None,
    };
    let resp = dispatch(req, &state).await;
    let err = resp.error.expect("expected error");
    assert_eq!(err.code, error_codes::INVALID_REQUEST);
}

#[tokio::test]
async fn dispatch_tools_call_missing_name_returns_invalid_params() {
    let state = test_state();
    let req = make_req("tools/call", json!({ "arguments": {} }));
    let resp = dispatch(req, &state).await;
    let err = resp.error.expect("expected error");
    assert_eq!(err.code, error_codes::INVALID_PARAMS);
}

/// In-process smoke test: `tools/list` response lists exactly 3 tools.
///
/// Why: guarantees the tools/list handler is wired correctly and the tool
/// count matches the documented surface (review_pr, review_diff,
/// review_health, console_metrics) without spawning a subprocess or needing
/// credentials (closes #950 in-process requirement; #1163 adds console_metrics).
/// What: dispatches a `tools/list` request through the in-process
/// `dispatch` function and asserts exactly 4 tools with the expected names.
/// Test: this test itself; always runs in CI (not gated with `#[ignore]`).
#[tokio::test]
async fn dispatch_tools_list_three_tools_names_verified() {
    let state = test_state();
    let req = make_req("tools/list", json!({}));
    let resp = dispatch(req, &state).await;
    let result = resp.result.expect("expected result");
    let tools = result["tools"].as_array().expect("tools must be array");
    let names: HashSet<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
    // #1163 adds console_metrics — four tools in total.
    let expected: HashSet<&str> = [
        "review_pr",
        "review_diff",
        "review_health",
        "console_metrics",
    ]
    .into_iter()
    .collect();
    assert_eq!(
        names, expected,
        "tools/list returned unexpected set: {:?}",
        names
    );
}

// ── dispatch_deferred tests (issue #1739) ──────────────────────────────────
//
// These tests verify the deferred-startup invariant: `initialize` and
// `tools/list` must be answered without waiting for AppState, while tool
// calls gracefully handle all three channel states (not ready / failed / ok).

/// `initialize` must respond immediately without consulting `state_rx`.
///
/// Why: validates the core #1739 invariant — the handshake response is
/// produced before ANY background build completes, even when the watch
/// channel was never sent a value.
/// What: creates a watch channel that never receives a value (simulating an
/// in-progress background build) and asserts `initialize` still returns the
/// expected `serverInfo` immediately.
/// Test: self-contained; no real providers.
#[tokio::test]
async fn deferred_dispatch_initialize_needs_no_state() {
    // Sender is kept alive (never sends a value) — simulates AppState still building.
    let (_tx, rx) = tokio::sync::watch::channel::<DeferredStateValue>(None);
    let req = make_req("initialize", json!({}));
    let resp = dispatch_deferred(req, rx).await;
    let result = resp.result.expect("initialize must return a result");
    assert_eq!(result["serverInfo"]["name"], "trusty-review");
    assert!(result["serverInfo"]["version"].is_string());
    assert_eq!(result["protocolVersion"], "2024-11-05");
}

/// `notifications/initialized` must be suppressed without consulting `state_rx`.
///
/// Why: notification suppression is a protocol requirement; it must work before
/// AppState is ready so Claude Code's post-initialize notification is handled
/// correctly in the deferred path.
/// What: watch channel never receives a value; asserts the notification response
/// has `suppress = true`.
/// Test: self-contained; no real providers.
#[tokio::test]
async fn deferred_dispatch_notification_suppressed_without_state() {
    let (_tx, rx) = tokio::sync::watch::channel::<DeferredStateValue>(None);
    let req = Request {
        jsonrpc: Some("2.0".into()),
        id: None,
        method: "notifications/initialized".into(),
        params: None,
    };
    let resp = dispatch_deferred(req, rx).await;
    assert!(
        resp.suppress,
        "notification must be suppressed without AppState"
    );
}

/// `tools/list` must respond immediately without consulting `state_rx`.
///
/// Why: Claude Code requests tools/list right after initialize; answering it
/// instantly lets the operator see tool metadata even before credentials are
/// validated.
/// What: watch channel never receives a value; asserts a non-empty tools array
/// is returned.
/// Test: self-contained; no real providers.
#[tokio::test]
async fn deferred_dispatch_tools_list_needs_no_state() {
    let (_tx, rx) = tokio::sync::watch::channel::<DeferredStateValue>(None);
    let req = make_req("tools/list", json!({}));
    let resp = dispatch_deferred(req, rx).await;
    let result = resp.result.expect("tools/list must return a result");
    assert!(
        result["tools"].as_array().is_some_and(|t| !t.is_empty()),
        "tools/list must return a non-empty array"
    );
}

/// A tool call when the background build failed returns a graceful JSON-RPC error.
///
/// Why: broken credentials should not crash the process or return a confusing
/// error; the operator needs a clear actionable message.
/// What: sends `Some(Err("bad creds"))` on the channel, then dispatches a
/// `review_health` call and asserts `INTERNAL_ERROR` with the failure reason.
/// Test: self-contained; no real providers.
#[tokio::test]
async fn deferred_dispatch_tool_call_when_build_failed() {
    let (tx, rx) = tokio::sync::watch::channel::<DeferredStateValue>(None);
    tx.send(Some(Err("bad creds: profile not found".to_string())))
        .unwrap();
    let req = make_req("review_health", json!({}));
    let resp = dispatch_deferred(req, rx).await;
    let err = resp.error.expect("expected JSON-RPC error");
    assert_eq!(
        err.code,
        error_codes::INTERNAL_ERROR,
        "failed build must return INTERNAL_ERROR"
    );
    assert!(
        err.message.contains("initialization failed"),
        "error message must mention initialization failure, got: {}",
        err.message
    );
}

/// A tool call when the watch sender is dropped (no value ever sent) returns a
/// graceful JSON-RPC error.
///
/// Why: if the background task panics before sending any value the sender is
/// dropped; `wait_for` then returns `RecvError`. The dispatcher must handle
/// this cleanly rather than panicking.
/// What: drops the sender immediately (no value sent) and asserts `INTERNAL_ERROR`.
/// Test: self-contained; no real providers.
#[tokio::test]
async fn deferred_dispatch_tool_call_when_sender_dropped() {
    let (tx, rx) = tokio::sync::watch::channel::<DeferredStateValue>(None);
    // Drop the sender without ever sending a ready value.
    drop(tx);
    let req = make_req("review_health", json!({}));
    let resp = dispatch_deferred(req, rx).await;
    let err = resp.error.expect("expected JSON-RPC error");
    assert_eq!(err.code, error_codes::INTERNAL_ERROR);
    assert!(
        err.message.contains("initialization failed"),
        "dropped-sender must report initialization failure, got: {}",
        err.message
    );
}

/// A tool call when AppState is ready dispatches normally to the review pipeline.
///
/// Why: the happy path must work correctly after the deferred build completes.
/// What: sends `Some(Ok(Arc::new(test_state())))` on the channel (matching the
/// `Arc<AppState>` in `DeferredStateValue`), then dispatches `review_health`
/// and asserts the health response is well-formed.
/// Test: self-contained; uses the same `FakeLlm` / `FakeSearch` stubs as other
/// dispatch tests.
#[tokio::test]
async fn deferred_dispatch_tool_call_when_ready() {
    let state = test_state();
    let (tx, rx) = tokio::sync::watch::channel::<DeferredStateValue>(None);
    tx.send(Some(Ok(Arc::new(state)))).unwrap();
    let req = make_req("review_health", json!({}));
    let resp = dispatch_deferred(req, rx).await;
    let result = resp.result.expect("expected result from deferred dispatch");
    let text = result["content"][0]["text"].as_str().expect("text field");
    let health: Value = serde_json::from_str(text).expect("valid health JSON");
    assert_eq!(health["status"], "ok");
    assert!(health["version"].is_string());
}

/// The 30-second warmup timeout branch returns INTERNAL_ERROR with the warming-up message.
///
/// Why: validates that tool calls arriving before AppState is ready receive a
/// clear, actionable error rather than hanging indefinitely — the key safety
/// net for the `dispatch_deferred` timeout path.
/// What: uses Tokio's paused clock (`start_paused = true`) so `advance(31 s)`
/// fires the internal 30-second `tokio::time::timeout` instantly without any
/// real wall-clock wait.  The watch channel never receives a value, simulating
/// an in-progress (or stalled) background build.
/// Runs by default: the paused clock belongs to this test's own runtime, so
/// parallel load cannot move it (#8787).
#[tokio::test(start_paused = true)]
async fn deferred_dispatch_tool_call_times_out_warming_up() {
    use std::time::Duration;

    // Channel with no value ever sent — background build is still "in progress".
    let (_tx, rx) = tokio::sync::watch::channel::<DeferredStateValue>(None);
    let req = make_req("review_health", json!({}));

    // tokio::join! polls both futures concurrently.  With the clock paused,
    // dispatch_deferred parks on wait_for.  advance(31 s) fires the 30-second
    // timeout, waking dispatch_deferred which then returns the graceful error.
    let (resp, _) = tokio::join!(
        dispatch_deferred(req, rx),
        tokio::time::advance(Duration::from_secs(31)),
    );

    let err = resp
        .error
        .expect("warmup timeout must produce a JSON-RPC error");
    assert_eq!(
        err.code,
        error_codes::INTERNAL_ERROR,
        "warmup timeout must return INTERNAL_ERROR"
    );
    assert!(
        err.message.contains("warming up"),
        "error must mention 'warming up', got: {}",
        err.message
    );
}

/// Binary stdio smoke test: spawn `trusty-review serve --stdio`, send MCP
/// `initialize` + `tools/list`, assert exactly 4 tools are listed (#1163
/// adds console_metrics).
///
/// Why: validates the end-to-end `serve --stdio` path as an integration
/// test — subprocess spawn, JSON-RPC framing, and tool registration —
/// without needing credentials or a running daemon (closes #950
/// binary-level requirement).
/// What: locates the `trusty-review` binary via `CARGO_BIN_EXE_trusty-review`
/// (set by Cargo when running `cargo test --test`), spawns it in stdio MCP
/// mode, writes two JSON-RPC requests on stdin, reads two responses on
/// stdout, and asserts `tools/list` returns 3 tools.
/// Test: gated `#[ignore]` because it requires a compiled binary; run
/// explicitly with `cargo test -p trusty-review -- --include-ignored
/// stdio_serve_tools_list_returns_three_tools`.
#[tokio::test]
#[ignore = "requires compiled binary (run with --include-ignored)"]
async fn stdio_serve_tools_list_returns_three_tools() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt as _, BufReader};
    use tokio::process::Command;

    // CARGO_BIN_EXE_trusty-review is set by Cargo when running `cargo test`.
    // Fall back to searching $PATH so developers can run this manually too.
    let bin = option_env!("CARGO_BIN_EXE_trusty-review")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from("trusty-review"));

    let mut child = Command::new(&bin)
        .arg("serve")
        .arg("--stdio")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("failed to spawn trusty-review binary");

    let mut stdin = child.stdin.take().expect("piped stdin");
    let stdout = child.stdout.take().expect("piped stdout");
    let mut reader = BufReader::new(stdout).lines();

    // Send initialize request.
    let init = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {}
    });
    stdin
        .write_all(format!("{}\n", init).as_bytes())
        .await
        .expect("write initialize");
    // Skip initialize response line.
    let _init_resp = reader.next_line().await.expect("read init response");

    // Send tools/list request.
    let list_req = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/list",
        "params": {}
    });
    stdin
        .write_all(format!("{}\n", list_req).as_bytes())
        .await
        .expect("write tools/list");

    let list_line = reader
        .next_line()
        .await
        .expect("read tools/list response")
        .expect("non-EOF tools/list line");

    // Parse and collect results before killing the child so an assertion
    // panic cannot orphan the subprocess.
    let resp: Value =
        serde_json::from_str(&list_line).expect("tools/list response must be valid JSON");
    let tool_count = resp["result"]["tools"]
        .as_array()
        .map(|a| a.len())
        .unwrap_or(0);

    // Unconditional kill — runs before any assertion can panic.
    child.kill().await.ok();

    assert_eq!(
        tool_count, 4,
        "serve --stdio tools/list must return 4 tools (review_pr, review_diff, review_health, console_metrics)"
    );
}

/// AC3 (#13701): a registered but unconfigured server makes zero provider
/// requests, still answers `initialize`, and every review tool returns the
/// same not-configured error.
///
/// Why: with no model connector the background build — the provider factory
/// and the verifier liveness call inside it — must never run.
/// What: strips every connector from a loaded config, hands
/// `build_if_configured` a factory that counts its calls, feeds the outcome to
/// the deferred dispatcher, and calls `initialize` plus the three tools.
/// Test: this test; no network.
#[tokio::test]
async fn unconfigured_server_makes_zero_provider_requests() {
    use crate::config::connector::{NOT_CONFIGURED_MESSAGE, build_if_configured};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let mut config = ReviewConfig::load(None);
    config.openrouter_api_key.clear();
    config.role_models.explicit_provider = None;

    let calls = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&calls);
    let built = build_if_configured(config, move |_config, _connector| {
        counter.fetch_add(1, Ordering::SeqCst);
        async move { Err::<AppState, anyhow::Error>(anyhow::anyhow!("factory reached")) }
    })
    .await;
    let reason = built.err().expect("no connector must refuse the build");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "provider factory was reached"
    );
    assert_eq!(reason, NOT_CONFIGURED_MESSAGE);

    let (tx, rx) = tokio::sync::watch::channel::<DeferredStateValue>(None);
    tx.send(Some(Err(reason))).unwrap();

    let init = dispatch_deferred(make_req("initialize", json!({})), rx.clone()).await;
    assert!(
        init.result.is_some(),
        "initialize must answer with no connector"
    );

    for tool in ["review_pr", "review_diff", "review_health"] {
        let params = json!({ "name": tool, "arguments": {} });
        let resp = dispatch_deferred(make_req("tools/call", params), rx.clone()).await;
        let err = resp.error.expect("an unconfigured tool call must error");
        assert!(
            err.message.contains(NOT_CONFIGURED_MESSAGE),
            "{tool} must return the not-configured status, got: {}",
            err.message
        );
    }
}

/// F1 (#13701): a Fireworks connector whose roles name no model is refused
/// before the provider factory runs, so no Bedrock provider is built.
///
/// Why: the built-in role ids route to Bedrock by shape, and running them
/// there on ambient AWS credentials is the fallback #13701 forbids.
/// What: loads a `--config` file with `[models.reviewer] provider =
/// "fireworks"` and `FIREWORKS_API_KEY` set, hands `build_if_configured` a
/// factory that records any role it would build on Bedrock, then asserts the
/// factory never ran and the refusal names the roles.
/// Test: this test; unkeyed serial plus `CredentialSandbox`; no network.
#[tokio::test]
#[serial_test::serial]
async fn fireworks_connector_with_default_roles_builds_no_provider() {
    use crate::config::connector::build_if_configured;
    use std::sync::Mutex;

    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "[models.reviewer]\nprovider = \"fireworks\"\n").expect("config");
    let mut sandbox = trusty_common::credentials::test_sandbox::CredentialSandbox::enter();
    sandbox.set("FIREWORKS_API_KEY", "fw-13701");
    for var in [
        "OPENROUTER_API_KEY",
        "TRUSTY_REVIEW_PROVIDER",
        "TRUSTY_REVIEW_REVIEWER_MODEL",
        "TRUSTY_REVIEW_VERIFIER_MODEL",
        "TRUSTY_REVIEW_SUMMARIZER_MODEL",
    ] {
        sandbox.remove(var);
    }
    let config = ReviewConfig::from_env_and_file(Some(&path), None);
    drop(sandbox);

    let built_on_bedrock = Arc::new(Mutex::new(Vec::<String>::new()));
    let record = Arc::clone(&built_on_bedrock);
    let built = build_if_configured(config, move |config, _connector| {
        let roles = &config.role_models;
        for (name, role) in [
            ("reviewer", &roles.reviewer),
            ("verifier", &roles.verifier),
            ("summarizer", &roles.summarizer),
        ] {
            let (provider, model) =
                crate::llm::resolve_provider_and_model(&role.model, &role.provider)
                    .unwrap_or_else(|e| panic!("{name}: resolution failed: {e}"));
            if provider == crate::config::Provider::Bedrock
                && let Ok(mut seen) = record.lock()
            {
                seen.push(format!("{name}={model}"));
            }
        }
        async move { Err::<AppState, anyhow::Error>(anyhow::anyhow!("factory reached")) }
    })
    .await;
    let bedrock = built_on_bedrock
        .lock()
        .map(|s| s.clone())
        .unwrap_or_default();
    assert!(
        bedrock.is_empty(),
        "a Bedrock provider was built under the Fireworks connector: {bedrock:?}"
    );
    let reason = built
        .err()
        .expect("a Bedrock-routed role must refuse the build");
    assert!(reason.contains("would run on AWS Bedrock"), "{reason}");
    for role in ["reviewer", "verifier", "summarizer"] {
        assert!(
            reason.contains(&format!("  - {role}: us.")),
            "{role}: {reason}"
        );
    }
}
