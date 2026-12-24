//! The connector gate on a per-call `reviewer_model` (#13701).
//!
//! Why: the startup gate checks the configured roles; a `reviewer_model`
//! argument reached `build_provider` unchecked, so an OpenRouter-only server
//! could send a caller's diff to AWS Bedrock on ambient credentials.
//! What: drives `call_tool("review_diff")` and `review_pr_with` (the whole body
//! of `call_tool("review_pr")`, with the review step captured) under a
//! `CredentialSandbox` whose AWS endpoint is a loopback listener, and counts
//! every model, search and AWS call. Nothing leaves the host.
//! Test: this module IS the tests.

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

use async_trait::async_trait;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use trusty_common::credentials::test_sandbox::CredentialSandbox;

use crate::{
    config::{Provider, ReviewConfig},
    integrations::search_client::{
        EmbedderState, HealthResponse, IndexIdentity, IndexInfo, IndexStatusResponse, SearchClient,
        SearchClientError, SearchResult,
    },
    llm::{LlmError, LlmProvider, LlmRequest, LlmResponse},
    models::ReviewResult,
    pipeline::ReviewOutcome,
    service::AppState,
};

use super::{ToolError, call_tool, review_pr::review_pr_with};

const DIFF: &str = "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n\
                    @@ -1 +1 @@\n-fn a() {}\n+fn a() { println!(\"a\"); }\n";

/// Ids that run on Bedrock: by shape, by prefix, and by a contradicted prefix.
const BEDROCK_OVERRIDES: [&str; 3] = [
    "us.anthropic.claude-sonnet-4-6",
    "bedrock/us.anthropic.claude-sonnet-4-6",
    "fireworks/us.anthropic.claude-sonnet-4-6",
];

/// Calls that reached each dependency.
#[derive(Default)]
struct Calls {
    startup_llm: AtomicUsize,
    search: AtomicUsize,
    aws: AtomicUsize,
}

impl Calls {
    /// `(startup model, search, AWS)` call counts.
    fn seen(&self) -> (usize, usize, usize) {
        (
            self.startup_llm.load(Ordering::SeqCst),
            self.search.load(Ordering::SeqCst),
            self.aws.load(Ordering::SeqCst),
        )
    }
}

/// The startup provider: counts, then fails.
struct CountingLlm(Arc<Calls>);

#[async_trait]
impl LlmProvider for CountingLlm {
    fn name(&self) -> &str {
        "startup-13701"
    }

    async fn complete(&self, _req: LlmRequest) -> Result<LlmResponse, LlmError> {
        self.0.startup_llm.fetch_add(1, Ordering::SeqCst);
        Err(LlmError::Transport("startup stub".into()))
    }
}

/// A healthy search client that counts every call and lists no index.
struct CountingSearch(Arc<Calls>);

impl CountingSearch {
    fn count(&self) {
        self.0.search.fetch_add(1, Ordering::SeqCst);
    }
}

#[async_trait]
impl SearchClient for CountingSearch {
    async fn index_status(&self, id: &str) -> Result<IndexStatusResponse, SearchClientError> {
        self.count();
        Ok(IndexStatusResponse::ready(id))
    }

    async fn health(&self) -> Result<HealthResponse, SearchClientError> {
        self.count();
        Ok(HealthResponse {
            status: "ok".into(),
            embedder: EmbedderState::Bool(true),
            warmboot_summary: None,
        })
    }

    async fn list_index_identities(
        &self,
        _: Option<&str>,
    ) -> Result<Vec<IndexIdentity>, SearchClientError> {
        self.count();
        Ok(vec![])
    }

    async fn list_indexes(&self) -> Result<Vec<IndexInfo>, SearchClientError> {
        self.count();
        Ok(vec![])
    }

    async fn search(
        &self,
        _: &str,
        _: &str,
        _: Option<u32>,
    ) -> Result<Vec<SearchResult>, SearchClientError> {
        self.count();
        Ok(vec![])
    }
}

/// A sandbox with working dummy AWS credentials whose endpoint is a loopback
/// listener that counts requests and answers each with a non-retryable 400.
async fn aws_trap(calls: Arc<Calls>) -> CredentialSandbox {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            calls.aws.fetch_add(1, Ordering::SeqCst);
            let mut buf = [0u8; 4096];
            let _ = socket.read(&mut buf).await;
            let _ = socket
                .write_all(
                    b"HTTP/1.1 400 Bad Request\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}",
                )
                .await;
        }
    });
    let mut sandbox = CredentialSandbox::enter();
    for var in [
        "AWS_PROFILE",
        "AWS_ENDPOINT_URL_BEDROCK_RUNTIME",
        "AWS_IGNORE_CONFIGURED_ENDPOINT_URLS",
        "TRUSTY_AWS_REGION",
    ] {
        sandbox.remove(var);
    }
    sandbox.set("AWS_ENDPOINT_URL", format!("http://{addr}"));
    sandbox.set("AWS_ACCESS_KEY_ID", "dummy-13701");
    sandbox.set("AWS_SECRET_ACCESS_KEY", "dummy-13701");
    sandbox.set("AWS_REGION", "us-east-1");
    sandbox.set("AWS_EC2_METADATA_DISABLED", "true");
    sandbox.set("TRUSTY_REVIEW_AUTH_MODE", "cli");
    sandbox
}

/// A server state with an OpenRouter key, the given explicit provider, and a
/// reviewer role on `(provider, model)`.
fn state_with(
    calls: &Arc<Calls>,
    explicit: Option<Provider>,
    provider: Provider,
    model: &str,
) -> AppState {
    let mut config = ReviewConfig::load(None);
    config.openrouter_api_key = "dummy-openrouter-13701".into(); // pragma: allowlist secret
    config.github_token = "dummy-github-13701".into(); // pragma: allowlist secret
    config.context.require_search = Some(false);
    config.context.require_analyze = false;
    config.role_models.explicit_provider = explicit;
    config.role_models.reviewer.provider = provider;
    config.role_models.reviewer.model = model.into();
    AppState::new(
        config,
        Arc::new(CountingLlm(Arc::clone(calls))),
        Arc::new(CountingSearch(Arc::clone(calls))),
        None,
    )
}

/// The #13701 host: only an OpenRouter key, every default on OpenRouter.
fn openrouter_only(calls: &Arc<Calls>) -> AppState {
    state_with(
        calls,
        None,
        Provider::OpenRouter,
        "anthropic/claude-opus-4.8",
    )
}

/// `review_pr` through its real body, returning the provider name and model
/// the review step received, or `None` when no review was reached.
async fn review_pr(
    state: &AppState,
    reviewer_model: Option<&str>,
) -> (Option<(String, String)>, Result<(), ToolError>) {
    let mut args = json!({ "owner": "acme", "repo": "widget", "pr": 7 });
    if let Some(model) = reviewer_model {
        args["reviewer_model"] = json!(model);
    }
    let built = Arc::new(Mutex::new(None));
    let sink = Arc::clone(&built);
    let result = review_pr_with(
        &args,
        state,
        move |_config, input, deps, _options| async move {
            if let Ok(mut slot) = sink.lock() {
                *slot = Some((deps.llm.name().to_string(), input.reviewer_model));
            }
            ReviewOutcome {
                result: ReviewResult::new("acme", "widget", 7, "PR #7", ""),
                context_sources: Vec::new(),
            }
        },
    )
    .await;
    let built = built.lock().ok().and_then(|b| b.clone());
    (built, result.map(|_| ()))
}

/// The refusal names the model, the connector and both ways to proceed.
fn assert_refusal(err: &ToolError, model: &str) {
    let ToolError::InvalidParams(msg) = err else {
        panic!("{model}: expected InvalidParams, got {err:?}");
    };
    for part in [
        model,
        "OpenRouter (OPENROUTER_API_KEY)",
        "pass a reviewer_model that connector serves",
        "TRUSTY_REVIEW_PROVIDER=bedrock",
    ] {
        assert!(msg.contains(part), "{model}: missing {part:?} in: {msg}");
    }
}

/// #13701: `review_diff` refuses a Bedrock-routed override under OpenRouter
/// with no model, search or AWS call.
#[tokio::test]
#[serial_test::serial]
async fn review_diff_refuses_a_bedrock_override_under_another_connector() {
    let calls = Arc::new(Calls::default());
    let _sandbox = aws_trap(Arc::clone(&calls)).await;
    let state = openrouter_only(&calls);
    for model in BEDROCK_OVERRIDES {
        let args = json!({ "diff": DIFF, "reviewer_model": model });
        let result = call_tool("review_diff", &args, &state).await;
        assert_eq!(
            calls.seen(),
            (0, 0, 0),
            "{model}: (startup model, search, AWS) calls were made"
        );
        assert_refusal(&result.expect_err("the override must be refused"), model);
    }
}

/// #13701: `review_pr` refuses a Bedrock-routed override under OpenRouter
/// before it builds a provider or lists a search index.
#[tokio::test]
#[serial_test::serial]
async fn review_pr_refuses_a_bedrock_override_under_another_connector() {
    let calls = Arc::new(Calls::default());
    let _sandbox = aws_trap(Arc::clone(&calls)).await;
    let state = openrouter_only(&calls);
    for model in BEDROCK_OVERRIDES {
        let (built, result) = review_pr(&state, Some(model)).await;
        assert_eq!(built, None, "{model}: a provider was built for the review");
        assert_eq!(
            calls.seen(),
            (0, 0, 0),
            "{model}: (startup model, search, AWS) calls were made"
        );
        assert_refusal(&result.expect_err("the override must be refused"), model);
    }
}

/// #13701: the gate leaves permitted calls alone: an override the connector
/// serves, any override under Bedrock, a reviewer role that names `bedrock`
/// itself, and a call with no override.
#[tokio::test]
#[serial_test::serial]
async fn review_pr_still_runs_every_permitted_reviewer_model() {
    let calls = Arc::new(Calls::default());
    let _sandbox = aws_trap(Arc::clone(&calls)).await;
    let bedrock_id = "us.anthropic.claude-sonnet-4-6";
    let slug = "openrouter/openai/gpt-5.4-mini-20260317";

    let openrouter = openrouter_only(&calls);
    let bedrock = state_with(
        &calls,
        Some(Provider::Bedrock),
        Provider::Bedrock,
        bedrock_id,
    );
    let bedrock_role = state_with(
        &calls,
        Some(Provider::OpenRouter),
        Provider::Bedrock,
        bedrock_id,
    );
    let startup = "startup-13701";
    for (case, state, model, provider, runs) in [
        (
            "served",
            &openrouter,
            Some("openai/gpt-5.4"),
            startup,
            "openai/gpt-5.4",
        ),
        (
            "none",
            &openrouter,
            None,
            startup,
            "anthropic/claude-opus-4.8",
        ),
        ("bedrock", &bedrock, Some(bedrock_id), startup, bedrock_id),
        (
            "bedrock to openrouter",
            &bedrock,
            Some(slug),
            "openrouter",
            slug,
        ),
        (
            "bedrock role",
            &bedrock_role,
            Some(bedrock_id),
            startup,
            bedrock_id,
        ),
        (
            "bedrock role, none",
            &bedrock_role,
            None,
            startup,
            bedrock_id,
        ),
    ] {
        let (built, result) = review_pr(state, model).await;
        assert!(result.is_ok(), "{case}: {result:?}");
        assert_eq!(
            built,
            Some((provider.to_string(), runs.to_string())),
            "{case}"
        );
    }
}
