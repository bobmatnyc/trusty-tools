//! MCP `call_tool` dispatch tests for `review_diff` and `review_pr` (#949).
//!
//! Why: split from `tools_tests.rs` to keep that file under the 500-line cap
//! while adding full dispatch-path coverage for the two primary review tools.
//! What: exercises `call_tool("review_diff", ...)` with a stub LLM (fully
//! offline, no credentials) and `call_tool("review_pr", ...)` with no
//! GITHUB_TOKEN (exercises the token-resolution failure path).
//! Test: each `#[tokio::test]` is a self-contained unit test; no network.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};

use crate::{
    config::ReviewConfig,
    integrations::{
        analyze_client::{
            AnalyzeClient, AnalyzeClientError, AnalyzeHealthResponse, ComplexityHotspot, Smell,
        },
        search_client::{
            EmbedderState, HealthResponse as SearchHealth, IndexInfo, SearchClient,
            SearchClientError, SearchResult,
        },
    },
    llm::{LlmError, LlmProvider, LlmRequest, LlmResponse},
    service::AppState,
};

use super::{ToolError, call_tool};

// ── Stubs ─────────────────────────────────────────────────────────────────────

/// LLM stub that emits a minimal APPROVE JSON block so the pipeline runs
/// fully offline without a real model.
///
/// Why: `call_tool("review_diff", ...)` invokes the full pipeline; this stub
/// provides a parseable APPROVE verdict without any network call.
/// What: always returns the APPROVE JSON wrapped in markdown code fences.
/// Test: `call_tool_review_diff_returns_non_empty_verdict`.
struct ApproveLlm;

#[async_trait]
impl LlmProvider for ApproveLlm {
    fn name(&self) -> &str {
        "approve-dispatch-stub"
    }

    async fn complete(&self, req: LlmRequest) -> Result<LlmResponse, LlmError> {
        Ok(LlmResponse {
            text: r#"Looks good.

```json
{"verdict":"APPROVE","summary":"LGTM","findings":[]}
```"#
                .into(),
            model: req.model.clone(),
            input_tokens: 5,
            output_tokens: 5,
            latency_ms: 0,
            cost_usd: Some(0.0),
            finish_reason: None,
            ..Default::default()
        })
    }
}

/// Search stub that reports itself healthy; satisfies the required-context gate
/// when `require_search = false`.
///
/// Why: the pipeline probes the search client; a healthy stub keeps tests fast.
/// What: health returns ok; search returns empty results.
/// Test: `call_tool_review_diff_returns_non_empty_verdict`.
struct FakeSearchDispatch;

#[async_trait]
impl SearchClient for FakeSearchDispatch {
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

    // #8649: no `list_index_identities` override on purpose. The default fails,
    // so `review_pr` meets an unreadable registry and, with search not required,
    // must degrade and reach auth — the no-token test exercises that path.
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

/// Analyze client stub that reports healthy and ready.
///
/// Why: `AppState::new` takes `Option<Arc<dyn AnalyzeClient>>`; a ready stub
/// ensures the pipeline proceeds even when `require_analyze = false`.
/// What: health returns ok + search_reachable=true; `has_analysis` returns true.
/// Test: `call_tool_review_diff_returns_non_empty_verdict`.
struct ReadyAnalyzeDispatch;

#[async_trait]
impl AnalyzeClient for ReadyAnalyzeDispatch {
    async fn health(&self) -> Result<AnalyzeHealthResponse, AnalyzeClientError> {
        Ok(AnalyzeHealthResponse {
            status: "ok".into(),
            search_reachable: true,
        })
    }

    async fn has_analysis(&self, _path: &str) -> bool {
        true
    }

    async fn complexity_hotspots(
        &self,
        _: &str,
        _: Option<u32>,
    ) -> Result<Vec<ComplexityHotspot>, AnalyzeClientError> {
        Ok(vec![])
    }

    async fn smells(&self, _: &str) -> Result<Vec<Smell>, AnalyzeClientError> {
        Ok(vec![])
    }
}

/// Search stub whose `health()` always fails — simulates trusty-search being
/// unreachable (search-unreachable semantics fix scenarios).
///
/// Why: exercises the required-context gate's search-down branch through the
/// real MCP `call_tool` dispatch path.
/// What: `health()` returns `SearchClientError::Unavailable`; other methods are
/// unused by the gate and return empty results.
/// Test: `call_tool_review_diff_search_down_interactive_default_degrades`.
struct FailingSearchDispatch;

#[async_trait]
impl SearchClient for FailingSearchDispatch {
    // #6686: the per-index probe the gate decides on. This stand-in reports a
    // fully-ready index so the fake exercises the branch under test, not this one.
    async fn index_status(
        &self,
        index_id: &str,
    ) -> Result<crate::integrations::search_client::IndexStatusResponse, SearchClientError> {
        Ok(crate::integrations::search_client::IndexStatusResponse::ready(index_id))
    }

    async fn health(&self) -> Result<SearchHealth, SearchClientError> {
        Err(SearchClientError::Unavailable("down".into()))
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

/// Build an `AppState` with the required-context gate bypassed and healthy
/// stubs, suitable for fully offline `review_diff` pipeline tests.
///
/// Why: `call_tool("review_diff", ...)` runs the full pipeline including the
/// preflight gate (#590); setting `require_search = false` and
/// `require_analyze = false` lets the pipeline proceed with stub deps.
/// What: constructs `AppState` with `ApproveLlm` + `FakeSearchDispatch` +
/// `ReadyAnalyzeDispatch`, gate flags both false.
/// Test: `call_tool_review_diff_returns_non_empty_verdict`.
fn offline_state() -> AppState {
    let mut config = ReviewConfig::load(None);
    config.context.require_search = Some(false);
    config.context.require_analyze = false;
    AppState::new(
        config,
        Arc::new(ApproveLlm),
        Arc::new(FakeSearchDispatch),
        Some(Arc::new(ReadyAnalyzeDispatch)),
    )
}

/// Build an `AppState` with search UNREACHABLE and NO explicit
/// `require_search` override — the MCP tool surface's `InvocationSurface::
/// Interactive` default then applies (search-unreachable semantics fix).
///
/// Why: `require_analyze` still needs an explicit opt-out (it has no
/// per-surface default, out of scope for this fix) so only the search branch
/// of the gate is under test.
/// What: constructs `AppState` with `ApproveLlm` + `FailingSearchDispatch`,
/// `require_search` left at its default `None`, `require_analyze = false`.
/// Test: `call_tool_review_diff_search_down_interactive_default_degrades`.
fn offline_state_search_down_unconfigured() -> AppState {
    let mut config = ReviewConfig::load(None);
    config.context.require_analyze = false;
    AppState::new(
        config,
        Arc::new(ApproveLlm),
        Arc::new(FailingSearchDispatch),
        None,
    )
}

// ── Tests ─────────────────────────────────────────────────────────────────────

/// `call_tool("review_diff", ...)` with a small inline diff and stub LLM
/// returns `isError: false` and content JSON carrying a non-empty `verdict`.
///
/// Why: exercises the full `review_diff` dispatch path — temp-file creation,
/// `DiffSource::LocalFile`, pipeline run with fake LLM — fully offline, no
/// GitHub token required (closes #949).
/// What: builds an offline `AppState`; calls `call_tool("review_diff", ...)`
/// with a small unified diff; deserialises the MCP content text and asserts
/// `verdict` is non-empty and `isError` is false.
/// Test: this test itself; no network, no credentials needed.
#[tokio::test]
async fn call_tool_review_diff_returns_non_empty_verdict() {
    let state = offline_state();
    let args = json!({
        "diff": "+fn hello() { println!(\"hi\"); }\n",
        "context": "test: trivial add"
    });
    let result = call_tool("review_diff", &args, &state)
        .await
        .expect("call_tool must not return ToolError for a valid review_diff call");

    assert_eq!(
        result["isError"],
        json!(false),
        "review_diff must return isError:false for a valid diff"
    );

    let text = result["content"][0]["text"]
        .as_str()
        .expect("content[0].text must be a string");
    let review: Value = serde_json::from_str(text).expect("content text must be valid JSON");
    let verdict = review["verdict"]
        .as_str()
        .expect("verdict field must be a string");
    assert!(
        !verdict.is_empty(),
        "verdict must be non-empty, got: {verdict:?}"
    );
}

/// `call_tool("review_diff", ...)` with search UNREACHABLE and no explicit
/// `require_search` override DEGRADES to a diff-only review — the LLM is
/// still called and a real verdict comes back — rather than hard-Skipping
/// (search-unreachable semantics fix, problem B).
///
/// Why: the MCP tool path is `InvocationSurface::Interactive` (set in
/// `call_review_diff`), which can never post to a real PR
/// (`allow_posting: false`), so a diff-only DEGRADED review is safe and useful
/// instead of wasting the developer's time with a hard-Skip.
/// What: builds `offline_state_search_down_unconfigured()` (search down,
/// `require_search` unconfigured); calls `call_tool("review_diff", ...)`;
/// asserts `isError: false`, the DEGRADED (not infra) sentinel, `status ==
/// "degraded"` (NOT `"skipped"`), and a real non-Unknown verdict — proving the
/// LLM actually ran.
/// Test: this test itself; no network, no credentials needed.
#[tokio::test]
async fn call_tool_review_diff_search_down_interactive_default_degrades() {
    let state = offline_state_search_down_unconfigured();
    let args = json!({
        "diff": "+fn hello() { println!(\"hi\"); }\n",
        "context": "test: search down, interactive surface"
    });
    let result = call_tool("review_diff", &args, &state)
        .await
        .expect("call_tool must not return ToolError");

    assert_eq!(
        result["isError"],
        json!(false),
        "a Degraded (not Skipped) outcome must NOT set isError:true"
    );
    assert_eq!(
        result["mcp_status"],
        json!("degraded_context"),
        "a Degraded outcome must carry the degraded sentinel (#4086), never the \
         infra-unavailable one — the review ran, it was just incomplete"
    );

    let text = result["content"][0]["text"]
        .as_str()
        .expect("content[0].text must be a string");
    let review: Value = serde_json::from_str(text).expect("content text must be valid JSON");
    assert_eq!(
        review["status"], "degraded",
        "interactive surface + search down + unconfigured must DEGRADE, not Skip"
    );
    let verdict = review["verdict"]
        .as_str()
        .expect("verdict field must be a string");
    assert_ne!(
        verdict, "UNKNOWN",
        "the LLM must actually have run and produced a real verdict on the diff, \
         got: {verdict:?}"
    );
}

/// `call_tool("review_diff", ...)` with search UNREACHABLE and an EXPLICIT
/// `require_search = true` override (winning even on the MCP tool's
/// `Interactive` surface) returns the LOUD infra-unavailable envelope —
/// `isError: true` + `mcp_status: "infrastructure_unavailable"` — never a
/// normal-looking `isError: false` result (search-unreachable semantics fix,
/// problem A: the core bug).
///
/// Why: proves the fix end-to-end through the REAL MCP dispatch path (not just
/// the `wrap_result` unit tests in `tools_tests.rs`): an operator who
/// explicitly requires search even for interactive use gets an unmistakable
/// signal when it is down, rather than a payload whose `status: "skipped"`
/// field a naive caller could miss.
/// What: builds an `AppState` with `require_search = Some(true)` and a failing
/// search client; calls `call_tool("review_diff", ...)`; asserts `isError:
/// true`, the `mcp_status` sentinel, and that the payload's own `status` field
/// reads `"skipped"` (both signals agree).
/// Test: this test itself; no network, no credentials needed.
#[tokio::test]
async fn call_tool_review_diff_infra_unavailable_is_loud_even_via_mcp() {
    let mut config = ReviewConfig::load(None);
    config.context.require_search = Some(true); // explicit override wins
    config.context.require_analyze = false;
    let state = AppState::new(
        config,
        Arc::new(ApproveLlm),
        Arc::new(FailingSearchDispatch),
        None,
    );

    let args = json!({
        "diff": "+fn hello() { println!(\"hi\"); }\n",
        "context": "test: explicit require_search=true, search down"
    });
    let result = call_tool("review_diff", &args, &state)
        .await
        .expect("call_tool must not return ToolError");

    assert_eq!(
        result["isError"],
        json!(true),
        "an infra-unavailable Skip must never look like a successful tool call"
    );
    assert_eq!(
        result["mcp_status"], "infrastructure_unavailable",
        "the envelope must carry the loud machine-readable sentinel"
    );

    let text = result["content"][0]["text"]
        .as_str()
        .expect("content[0].text must be a string");
    let review: Value = serde_json::from_str(text).expect("content text must be valid JSON");
    assert_eq!(
        review["status"], "skipped",
        "the payload's own status field must also read skipped (both signals agree)"
    );
}

/// `call_tool("review_pr", ...)` with no resolvable token returns an error
/// indicating auth / token failure.
///
/// Why: exercises the token-resolution failure path in `call_review_pr` —
/// the tool must not panic and must surface the auth failure clearly
/// (closes #949).  Since #1993 the MCP default is local-first (CLI auth), so a
/// bare "no App creds" config now falls back to the developer's `gh` login
/// rather than failing deterministically.  To keep this test network-free and
/// independent of the host's `gh` state, we force App auth via the
/// `TRUSTY_REVIEW_AUTH_MODE=app` override (which the local-first default does
/// NOT bypass) so token resolution fails fast before any HTTP call.
/// What: sets the auth override to `app` and blanks all App/PAT creds so there
/// is no token to resolve; calls `call_tool("review_pr", ...)`; asserts the
/// response is `isError: true` or `ToolError::InvalidParams` mentioning auth.
/// #8649: `FakeSearchDispatch` reports no repo identities, so this also proves
/// an unreadable registry degrades rather than stopping the review.
/// Serialised (`#[serial]`) because it mutates the `TRUSTY_REVIEW_AUTH_MODE`
/// env var shared with other auth-selection tests.
/// Test: this test itself; failure is fast (token resolution fails before
/// any HTTP call, so no network).
#[tokio::test]
#[serial_test::serial]
async fn call_tool_review_pr_no_token_returns_error() {
    // SAFETY: test-only env mutation, serialised via #[serial].
    unsafe { std::env::set_var("TRUSTY_REVIEW_AUTH_MODE", "app") };

    let mut config = ReviewConfig::load(None);
    config.github_token = String::new();
    config.github_app_id = None;
    config.github_app_private_key = None;
    config.context.require_search = Some(false);
    config.context.require_analyze = false;

    let state = AppState::new(
        config,
        Arc::new(ApproveLlm),
        Arc::new(FakeSearchDispatch),
        None,
    );

    let args = json!({
        "owner": "test-owner",
        "repo":  "test-repo",
        "pr":    1
    });

    let result = call_tool("review_pr", &args, &state).await;

    // SAFETY: restore env before any assertion can unwind the test.
    unsafe { std::env::remove_var("TRUSTY_REVIEW_AUTH_MODE") };

    match result {
        Ok(envelope) => {
            // Auth failure delivered as MCP in-band error: isError: true.
            assert_eq!(
                envelope["isError"],
                json!(true),
                "review_pr with no token must return isError:true, got: {envelope}"
            );
            let text = envelope["content"][0]["text"]
                .as_str()
                .expect("content[0].text must be a string");
            let lower = text.to_lowercase();
            assert!(
                lower.contains("auth") || lower.contains("token") || lower.contains("github"),
                "error text must mention auth/token: {text:?}"
            );
        }
        // Err(ToolError::InvalidParams) is also acceptable for auth failure.
        Err(ToolError::InvalidParams(msg)) => {
            let lower = msg.to_lowercase();
            assert!(
                lower.contains("auth") || lower.contains("token") || lower.contains("github"),
                "InvalidParams must mention auth/token: {msg:?}"
            );
        }
        Err(ToolError::UnknownTool) => {
            panic!("review_pr must be a known tool");
        }
    }
}

/// Search fake for #8649: a daemon that answers health but whose index list
/// cannot be read (`connection refused`), with no identity support.
struct UnreadableRegistry;

#[async_trait]
impl SearchClient for UnreadableRegistry {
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
        Err(SearchClientError::Transport("connection refused".into()))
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

/// #8649: with the index registry unreadable and `require_search = false`,
/// `review_pr` gets past index resolution — a DEGRADED diff-only review — and
/// stops at GitHub auth (forced App mode, no credentials) instead of
/// returning the listing error.
///
/// Why: the interactive surface promises that a search outage degrades; the
/// first #8649 cut turned it into a hard error.
/// What: `UnreadableRegistry` fails every listing; the assertion requires the
/// auth failure, which only a run past index resolution can produce.
/// Serialised because it mutates `TRUSTY_REVIEW_AUTH_MODE`.
/// Test: this test itself; no network.
#[tokio::test]
#[serial_test::serial]
async fn call_tool_review_pr_degrades_past_an_unreadable_registry() {
    // SAFETY: test-only env mutation, serialised via #[serial].
    unsafe { std::env::set_var("TRUSTY_REVIEW_AUTH_MODE", "app") };

    let mut config = ReviewConfig::load(None);
    config.github_token = String::new();
    config.github_app_id = None;
    config.github_app_private_key = None;
    config.context.require_search = Some(false);
    let state = AppState::new(
        config,
        Arc::new(ApproveLlm),
        Arc::new(UnreadableRegistry),
        None,
    );

    let args = json!({ "owner": "acme", "repo": "widget", "pr": 1 });
    let result = call_tool("review_pr", &args, &state).await;

    // SAFETY: restore env before any assertion can unwind the test.
    unsafe { std::env::remove_var("TRUSTY_REVIEW_AUTH_MODE") };

    match result {
        Err(ToolError::InvalidParams(msg)) => {
            assert!(msg.contains("GitHub auth failed"), "{msg}");
        }
        Ok(envelope) => panic!("expected the auth error past index resolution, got {envelope}"),
        Err(ToolError::UnknownTool) => panic!("review_pr must be a known tool"),
    }
}

// ── reviewer_model provider override (#1233) ───────────────────────────────────

/// Build an offline `AppState` whose STARTUP provider is Bedrock, with a non-empty
/// OpenRouter API key so an `openrouter/...` override can actually build.
///
/// Why: the #1233 regression is that an `openrouter/...` override against a
/// Bedrock-startup state was silently routed to Bedrock.  The test needs a state
/// whose startup provider is unambiguously Bedrock and whose config carries an
/// OpenRouter key so `build_provider` succeeds for the override.
/// What: loads config, forces `role_models.reviewer.provider = Bedrock`, sets a
/// dummy `openrouter_api_key`, and wires the offline stubs.
/// Test: used by `deps_from_state_*` tests below.
fn bedrock_startup_state() -> AppState {
    use crate::config::Provider;
    let mut config = ReviewConfig::load(None);
    config.context.require_search = Some(false);
    config.context.require_analyze = false;
    config.role_models.reviewer.provider = Provider::Bedrock;
    // Non-empty dummy keys so build_provider's empty-key guards pass; not real
    // credentials.
    config.openrouter_api_key = "dummy-openrouter-key-for-tests".to_string(); // pragma: allowlist secret
    config.fireworks_api_key = "dummy-fireworks-key-for-tests".to_string(); // pragma: allowlist secret
    AppState::new(
        config,
        Arc::new(ApproveLlm), // startup provider stub (name() == "approve-stub")
        Arc::new(FakeSearchDispatch),
        Some(Arc::new(ReadyAnalyzeDispatch)),
    )
}

#[tokio::test]
async fn deps_from_state_openrouter_override_switches_provider() {
    // #1233: an `openrouter/...` reviewer_model override against a Bedrock-startup
    // state must build a fresh OpenRouter provider, NOT silently reuse the startup
    // (Bedrock) provider.
    let state = bedrock_startup_state();
    let deps = super::deps_from_state(&state, "openrouter/openai/gpt-5.4-mini-20260317")
        .await
        .expect("a valid override must resolve and build");
    assert_eq!(
        deps.llm.name(),
        "openrouter",
        "an openrouter/ override must route to the OpenRouter backend (#1233)"
    );
}

#[tokio::test]
async fn deps_from_state_fireworks_override_switches_provider() {
    // A `fireworks/...` reviewer_model override against a Bedrock-startup state
    // must build a fresh Fireworks provider (same #1233 contract as OpenRouter).
    let state = bedrock_startup_state();
    let deps = super::deps_from_state(
        &state,
        "fireworks/accounts/fireworks/models/llama-v3p1-70b-instruct",
    )
    .await
    .expect("a valid override must resolve and build");
    assert_eq!(
        deps.llm.name(),
        "fireworks",
        "a fireworks/ override must route to the Fireworks backend"
    );
}

#[tokio::test]
async fn deps_from_state_no_override_reuses_startup_provider() {
    // Control: a bare id whose shape matches the startup provider keeps it —
    // the stub `ApproveLlm`, whose name() is NOT "openrouter".
    let state = bedrock_startup_state();
    let deps = super::deps_from_state(&state, "us.anthropic.claude-sonnet-4-6")
        .await
        .expect("a bedrock id on a bedrock-startup state must resolve");
    assert_ne!(
        deps.llm.name(),
        "openrouter",
        "a bare Bedrock id must reuse the startup (Bedrock) provider, not switch"
    );
}

/// #6114: an override whose provider cannot be built fails the tool call.
///
/// Why: until #6114 this path `warn!`d, reused the startup provider, and reported
/// a `reviewer_model_fallback` string — a review of the caller's diff by a model
/// they did not ask for. Detectability was never the fix; not doing it is.
/// What: an `openrouter/...` override against a Bedrock-startup state whose config
/// has an EMPTY OpenRouter key makes `build_provider` fail its empty-key guard.
/// The result must be an error naming the requested model.
/// Test: this test itself.
#[tokio::test]
async fn deps_from_state_build_failure_is_an_error() {
    let mut state = bedrock_startup_state();
    // Empty the key so OpenRouterProvider::new() fails its empty-key guard.
    state.config.openrouter_api_key = String::new();

    // `ReviewDeps` is not `Debug` (it holds trait objects), so `expect_err` is
    // unavailable here — match instead.
    let msg = match super::deps_from_state(&state, "openrouter/openai/gpt-5.4-mini-20260317").await
    {
        Ok(_) => panic!("a failed override build must not fall back to the startup model"),
        Err(e) => format!("{e:?}"),
    };
    assert!(
        msg.contains("openai/gpt-5.4-mini-20260317"),
        "the error must name the requested model: {msg}"
    );
}

/// #6114: an unprefixed OpenRouter slug against a Bedrock-startup state must not
/// be reviewed by Bedrock's model — the exact #6093 pairing, at the MCP surface.
///
/// Why: `anthropic/claude-opus-4.8` carries no routing prefix, so it used to
/// resolve to the startup (Bedrock) provider and be reviewed by whatever model
/// that provider was holding.
/// What: asserts the override routes to OpenRouter on its shape alone.
/// Test: this test itself.
#[tokio::test]
async fn deps_from_state_routes_a_bare_openrouter_slug_to_openrouter() {
    let state = bedrock_startup_state();
    let deps = super::deps_from_state(&state, "anthropic/claude-opus-4.8")
        .await
        .expect("an OpenRouter slug must resolve to OpenRouter, whose key is set here");
    assert_eq!(
        deps.llm.name(),
        "openrouter",
        "an unprefixed OpenRouter slug must not be reviewed by the Bedrock startup provider"
    );
}

/// #6135: a prefix the id contradicts resolves to the catalogue the id belongs
/// to, and the review runs there.
///
/// Why: #6114 stopped this call. The owner ruling of 2026-08-21 replaced the
/// refusal with a resolution — the caller still never gets a verdict from a
/// model they did not name, because the model itself is preserved; only the
/// provider that runs it is corrected.
/// What: pins a Bedrock inference-profile id to Fireworks by prefix against a
/// Bedrock-startup state, and asserts the review runs on Bedrock.
/// Test: this test itself.
#[tokio::test]
async fn deps_from_state_resolves_a_prefix_the_id_contradicts() {
    let state = bedrock_startup_state();
    let deps = super::deps_from_state(&state, "fireworks/us.anthropic.claude-sonnet-4-6")
        .await
        .expect("a contradicting prefix resolves rather than stopping the call");
    assert_eq!(
        deps.llm.name(),
        "approve-dispatch-stub",
        "the id belongs to Bedrock's catalogue, which is the startup provider — so the \
         already-built one is reused rather than a second being constructed"
    );
}

// ── #8654: `review_diff` context reaches the prompt ─────────────────────────

/// APPROVE stub that records every prompt it is sent (system + messages).
struct PromptCapture(std::sync::Mutex<Vec<String>>);

#[async_trait]
impl LlmProvider for PromptCapture {
    fn name(&self) -> &str {
        "prompt-capture-8654"
    }

    async fn complete(&self, req: LlmRequest) -> Result<LlmResponse, LlmError> {
        let mut text = req.system.clone();
        for m in &req.messages {
            text.push('\n');
            text.push_str(&m.content);
        }
        if let Ok(mut seen) = self.0.lock() {
            seen.push(text);
        }
        ApproveLlm.complete(req).await
    }
}

/// The `context` argument reaches the reviewer prompt as the PR description,
/// for a real `diff --git` diff. Before #8654 it was written as a `# Context:`
/// diff preamble, which the parser discarded as an unattributable section —
/// the canary from acme-labs/code-intelligence#5906 never reached the
/// model.
#[tokio::test]
async fn review_diff_context_reaches_the_reviewer_prompt() {
    let llm = Arc::new(PromptCapture(std::sync::Mutex::new(Vec::new())));
    let mut config = ReviewConfig::load(None);
    config.context.require_search = Some(false);
    config.context.require_analyze = false;
    let state = AppState::new(
        config,
        llm.clone(),
        Arc::new(FakeSearchDispatch),
        Some(Arc::new(ReadyAnalyzeDispatch)),
    );
    let args = json!({
        "diff": "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n\
                 @@ -1 +1 @@\n-fn a() {}\n+fn a() { println!(\"a\"); }\n",
        "context": "PR description CANARY-8654-review-diff"
    });
    let result = call_tool("review_diff", &args, &state)
        .await
        .expect("a valid review_diff call is not a protocol error");
    assert_eq!(result["isError"], json!(false), "{result}");

    let prompts = llm.0.lock().map(|p| p.clone()).unwrap_or_default();
    let reviewer = prompts.first().expect("the reviewer must be called");
    assert!(
        reviewer.contains("CANARY-8654-review-diff"),
        "the context must reach the reviewer prompt: {reviewer}"
    );
    assert!(
        !reviewer.contains("# Context:"),
        "the context must not ride the diff as a preamble"
    );
}

// ── #9197: `review_diff` takes `issue_docs` ─────────────────────────────────

const ISSUE_DIFF: &str = "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n\
                          @@ -1 +1 @@\n-fn a() {}\n+fn a() { println!(\"a\"); }\n";

/// An offline state whose reviewer records its prompts, and an env guard
/// pinning `TRUSTY_SEARCH_SOCKET` to a missing path for the test (#9214).
fn capturing_state() -> (
    AppState,
    Arc<PromptCapture>,
    crate::integrations::search_transport::fixture::EnvGuard,
) {
    let missing = std::env::temp_dir().join(format!(
        "trusty-review-9197-mcp-no-search-{}.sock",
        std::process::id()
    ));
    let pin = crate::integrations::search_transport::fixture::EnvGuard::set(
        trusty_common::search_rpc::TRUSTY_SEARCH_SOCKET_ENV,
        &missing.to_string_lossy(),
    );
    let llm = Arc::new(PromptCapture(std::sync::Mutex::new(Vec::new())));
    let mut config = ReviewConfig::load(None);
    config.context.require_search = Some(false);
    config.context.require_analyze = false;
    let state = AppState::new(
        config,
        llm.clone(),
        Arc::new(FakeSearchDispatch),
        Some(Arc::new(ReadyAnalyzeDispatch)),
    );
    (state, llm, pin)
}

/// #9197: on a local diff, `issue_docs` reach the reviewer prompt and the
/// envelope names the `issues` source.
#[serial_test::serial]
#[tokio::test]
async fn review_diff_issue_docs_reach_the_reviewer_prompt() {
    let (state, llm, _pin) = capturing_state();
    let args = json!({
        "diff": ISSUE_DIFF,
        "issue_docs": [{"id": "77", "title": "Totals", "body": "ISSUE_CANARY_9197"}],
    });
    let result = call_tool("review_diff", &args, &state)
        .await
        .expect("a valid review_diff call is not a protocol error");
    assert_eq!(result["isError"], json!(false), "{result}");
    let prompts = llm.0.lock().map(|p| p.clone()).unwrap_or_default();
    let reviewer = prompts.first().expect("the reviewer must be called");
    assert!(reviewer.contains("### Issue #77 — Totals"), "{reviewer}");
    assert!(reviewer.contains("ISSUE_CANARY_9197"), "{reviewer}");
    // The caller row (no `context`), then the issues row; #9194: after the
    // `pr_body` row, which reads `not_requested`.
    assert_eq!(
        result["context_sources"][0]["state"], "not_requested",
        "{result}"
    );
    assert_eq!(
        result["context_sources"][1]["source"], "caller_context",
        "{result}"
    );
    assert_eq!(result["context_sources"][2]["source"], "issues", "{result}");
    assert_eq!(result["context_sources"][2]["state"], "used", "{result}");
}

/// #9197 (Architect ruling Q2): `review_diff` runs through `run_review_with`;
/// with no `issue_docs` its envelope carries no `context_sources` key.
#[serial_test::serial]
#[tokio::test]
async fn review_diff_without_issue_docs_reports_no_context_sources() {
    let (state, _llm, _pin) = capturing_state();
    let result = call_tool("review_diff", &json!({"diff": ISSUE_DIFF}), &state)
        .await
        .expect("a valid review_diff call is not a protocol error");
    assert_eq!(result["isError"], json!(false), "{result}");
    assert!(result.get("context_sources").is_none(), "{result}");
}

/// #9197: a malformed `issue_docs` is `InvalidParams`, raised before any
/// review runs.
#[serial_test::serial]
#[tokio::test]
async fn review_diff_rejects_malformed_issue_docs_before_reviewing() {
    let (state, llm, _pin) = capturing_state();
    let args = json!({"diff": ISSUE_DIFF, "issue_docs": [{"id": "PROJ-1", "body": "b"}]});
    let err = call_tool("review_diff", &args, &state)
        .await
        .expect_err("a JIRA-shaped id is refused");
    assert!(
        matches!(&err, ToolError::InvalidParams(m) if m.contains("'id'")),
        "{err:?}"
    );
    assert!(
        llm.0.lock().map(|p| p.is_empty()).unwrap_or(false),
        "no review ran"
    );
}

/// #9193 (Architect ruling Q3): `review_diff` accepts `spec_docs` and
/// `claude_md`, reads nothing (a raw diff has no head SHA), reports both
/// sources `unavailable`, and the review runs.
#[serial_test::serial]
#[tokio::test]
async fn review_diff_spec_docs_reports_unavailable_no_head_sha() {
    let (state, llm, _pin) = capturing_state();
    let args = json!({"diff": ISSUE_DIFF, "spec_docs": true, "claude_md": true});
    let result = call_tool("review_diff", &args, &state)
        .await
        .expect("a valid review_diff call is not a protocol error");
    assert_eq!(result["isError"], json!(false), "{result}");
    let prompts = llm.0.lock().map(|p| p.clone()).unwrap_or_default();
    assert!(!prompts.is_empty(), "the reviewer must be called");
    let rows = result["context_sources"].as_array().expect("ledger");
    for source in ["spec_docs", "claude_md"] {
        let row = rows.iter().find(|r| r["source"] == source).expect(source);
        assert_eq!(row["state"], "unavailable", "{result}");
        assert!(
            row["detail"]
                .as_str()
                .is_some_and(|d| d.contains("no PR head SHA")),
            "{row}"
        );
    }
}

/// #9193: a non-boolean `spec_docs` or `claude_md` is `InvalidParams`,
/// raised before any review runs.
#[serial_test::serial]
#[tokio::test]
async fn mistyped_spec_docs_is_invalid_params() {
    let (state, llm, _pin) = capturing_state();
    for args in [
        json!({"diff": ISSUE_DIFF, "spec_docs": "yes"}),
        json!({"diff": ISSUE_DIFF, "claude_md": 1}),
    ] {
        let err = call_tool("review_diff", &args, &state)
            .await
            .expect_err("a mistyped flag is refused");
        assert!(
            matches!(err, ToolError::InvalidParams(ref m) if m.contains("must be a boolean")),
            "{err:?}"
        );
    }
    assert!(llm.0.lock().map(|p| p.is_empty()).unwrap_or(false));
}

// #9194: `report_context`, the tool schemas and the envelope.
#[path = "tools_report_context_tests.rs"]
mod report_context;

// #9195: `changed_files` and `changed_files_budget` on both review tools.
#[path = "tools_changed_files_tests.rs"]
mod changed_files;

// #9196: `symbol_context` on both review tools.
#[path = "tools_symbol_context_tests.rs"]
mod symbol_context;

// #9197 B2b: `fetch_linked_issues` on `review_pr` only.
#[path = "tools_linked_issues_tests.rs"]
mod linked_issues;
