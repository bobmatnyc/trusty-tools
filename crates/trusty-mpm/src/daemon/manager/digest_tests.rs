//! Unit tests for the digest scope parser, fallback templater, and prompt
//! builder (WI-3, #2580).
//!
//! Why: these pure helpers must be provable without a live model — scope parsing,
//! the clearly-marked deterministic fallback, and the snapshot-grounded prompt.
//! What: covers [`super::parse_scope`], [`super::deterministic_narrative`], and
//! [`super::build_digest_messages`] against an empty deterministic snapshot,
//! plus the #13490 stalled-provider bound, socket hang-up cancellation, and the
//! thinking-model empty narrative (budget, warn, fallback).
//! Test: this file IS the test module.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use axum::http::StatusCode;
use trusty_common::inference::registry::{ProviderCapabilities, ProviderId, capabilities};
use trusty_common::inference::{ChatRequest, ChatResponse, InferenceAdapter, InferenceError};

use super::super::status::aggregate_portfolio_status;
use super::{
    DIGEST_CHAT_TIMEOUT, DigestOutcome, DigestQuery, DigestScope, build_digest_messages,
    deterministic_narrative, digest_op, parse_scope,
};
use crate::core::paths::FrameworkPaths;
use crate::daemon::state::DaemonState;

/// Why: the endpoint accepts exactly portfolio (or absent) and project:<name>;
/// anything else is a client error.
/// Test: itself.
#[test]
fn parse_scope_variants() {
    assert_eq!(parse_scope(None).unwrap(), DigestScope::Portfolio);
    assert_eq!(parse_scope(Some("")).unwrap(), DigestScope::Portfolio);
    assert_eq!(
        parse_scope(Some("portfolio")).unwrap(),
        DigestScope::Portfolio
    );
    assert_eq!(
        parse_scope(Some("project:alpha")).unwrap(),
        DigestScope::Project("alpha".to_string())
    );
    assert!(parse_scope(Some("project:")).is_err());
    assert!(parse_scope(Some("nonsense")).is_err());
}

/// Why: the fallback narrative must be self-evidently deterministic (marked) and
/// carry the headline numbers from the snapshot.
/// Test: itself.
#[test]
fn deterministic_narrative_marks_fallback() {
    let status = aggregate_portfolio_status(&[], &[], &[], &[]);
    let text = deterministic_narrative("portfolio", &status);
    assert!(
        text.contains("deterministic fallback"),
        "must be clearly marked: {text}"
    );
    assert!(text.contains("Projects: 0"), "must carry counts: {text}");
    assert!(text.contains("Most recent activity: none"));
}

/// Why: the LLM prompt must pin the read-only persona and embed the snapshot JSON
/// so the narrative is grounded, not invented.
/// Test: itself.
#[test]
fn build_digest_messages_grounds_on_snapshot() {
    let status = aggregate_portfolio_status(&[], &[], &[], &[]);
    let messages = build_digest_messages("portfolio", &status);
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0].role, "system");
    assert_eq!(messages[1].role, "user");
    let user = messages[1].content.as_deref().unwrap_or_default();
    assert!(user.contains("Scope: portfolio"));
    assert!(
        user.contains("\"project_count\": 0"),
        "user message must embed the deterministic snapshot: {user}"
    );
}

/// Sets its flag when dropped, so a test can see a cancelled chat future.
struct SetOnDrop(Arc<AtomicBool>);

impl Drop for SetOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// A provider that accepts the call and never answers (#13490).
///
/// Why: models the stalled local model the digest used to wait on forever.
/// What: records that `chat` started, then pends; its future flags `dropped`
/// when cancelled.
/// Test: `a_stalled_provider_degrades_to_the_failed_fallback_13490`,
/// `a_socket_hangup_cancels_the_digest_chat_call_13490`.
struct StalledAdapter {
    started: Arc<AtomicBool>,
    dropped: Arc<AtomicBool>,
}

#[async_trait]
impl InferenceAdapter for StalledAdapter {
    fn name(&self) -> &str {
        "stalled"
    }

    fn capabilities(&self) -> &ProviderCapabilities {
        capabilities(ProviderId::OpenAI)
    }

    async fn chat(&self, _request: &ChatRequest) -> Result<ChatResponse, InferenceError> {
        self.started.store(true, Ordering::SeqCst);
        let _cancelled = SetOnDrop(Arc::clone(&self.dropped));
        std::future::pending().await
    }
}

/// A hermetic daemon state whose manager seam serves a [`StalledAdapter`].
fn stalled_state() -> (
    Arc<DaemonState>,
    tempfile::TempDir,
    Arc<AtomicBool>,
    Arc<AtomicBool>,
) {
    let dir = tempfile::tempdir().expect("temp dir for hermetic DaemonState");
    let state = Arc::new(DaemonState::with_paths(&FrameworkPaths::under(dir.path())));
    let started = Arc::new(AtomicBool::new(false));
    let dropped = Arc::new(AtomicBool::new(false));
    let adapter: Arc<dyn InferenceAdapter> = Arc::new(StalledAdapter {
        started: Arc::clone(&started),
        dropped: Arc::clone(&dropped),
    });
    state
        .manager_state()
        .inference()
        .set_adapter(adapter, "test/stalled");
    (state, dir, started, dropped)
}

/// #13490 AC2: a provider that never answers ends the digest at
/// [`DIGEST_CHAT_TIMEOUT`] with the existing 502 deterministic fallback.
/// Why: the fail-open arm — pre-fix the call has no bound, so the outer guard
/// (3x the bound, paused clock) fires and the test fails.
/// Test: this function IS the test.
#[tokio::test(start_paused = true)]
async fn a_stalled_provider_degrades_to_the_failed_fallback_13490() {
    let (state, _dir, started, _dropped) = stalled_state();
    let begin = tokio::time::Instant::now();

    let outcome = tokio::time::timeout(
        DIGEST_CHAT_TIMEOUT * 3,
        digest_op(&state, DigestQuery { scope: None }),
    )
    .await
    .expect("the digest must answer within its own bound, not hang on the provider")
    .expect("a stalled provider is a degrade, never an error");

    assert!(started.load(Ordering::SeqCst), "premise: the chat call ran");
    assert!(
        begin.elapsed() >= DIGEST_CHAT_TIMEOUT,
        "the bound, not something earlier, ended the call: {:?}",
        begin.elapsed()
    );
    assert!(matches!(outcome, DigestOutcome::Failed(_)), "{outcome:?}");
    assert_eq!(outcome.http_status(), StatusCode::BAD_GATEWAY);
    let body = outcome.into_body();
    assert_eq!(body.generated_by, "deterministic_fallback");
    assert_eq!(body.error.as_deref(), Some("inference_failed"));
    assert!(body.model.is_none());
    assert_eq!(
        body.narrative,
        deterministic_narrative(&body.scope, &body.status)
    );
}

/// #13490 AC3: a socket client that hangs up mid-digest drops the chat call.
/// Why: pre-fix `mpm.manager.digest` is unmarked, so the handler runs on and
/// the stalled call is never dropped within the deadline.
/// Test: this function IS the test.
#[tokio::test]
async fn a_socket_hangup_cancels_the_digest_chat_call_13490() {
    use tokio::io::AsyncWriteExt as _;
    use trusty_common::uds::server::{
        RpcRouter, RpcServeOptions, RpcServerError, handle_connection,
    };

    let (state, _dir, started, dropped) = stalled_state();
    let router = Arc::new(crate::daemon::rpc::registry::manager::register(
        RpcRouter::new(),
        &state,
    ));
    let (server, mut client) = tokio::net::UnixStream::pair().expect("socket pair");
    let served = tokio::spawn(handle_connection(
        server,
        router,
        RpcServeOptions::default(),
    ));
    let mut frame = serde_json::to_vec(&serde_json::json!({
        "jsonrpc": "2.0", "id": 1, "method": "mpm.manager.digest", "params": null
    }))
    .expect("serialize frame");
    frame.push(b'\n');
    client.write_all(&frame).await.expect("write frame");
    client.shutdown().await.expect("half-close");

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !started.load(Ordering::SeqCst) {
        assert!(tokio::time::Instant::now() < deadline, "chat never started");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    drop(client);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !dropped.load(Ordering::SeqCst) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "a hang-up left the digest's chat call running"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let result = tokio::time::timeout(Duration::from_secs(5), served)
        .await
        .expect("the connection task ends after the hang-up")
        .expect("the connection task must not panic");
    assert!(
        matches!(result, Err(RpcServerError::ClientGone { .. })),
        "a hang-up must end as ClientGone"
    );
}

/// Synthetic reasoning text a thinking model returns in place of a narrative.
const SYNTHETIC_REASONING: &str = "synthetic-reasoning-marker: weighing the snapshot";

/// The `max_tokens` value of every request a [`ThinkingAdapter`] received.
type SeenMaxTokens = Arc<std::sync::Mutex<Vec<Option<u32>>>>;

/// A thinking model that spends its whole budget on reasoning (#13490 AC4).
///
/// Why: a local thinking model ran out of `max_tokens` while still thinking, so
/// `content` came back empty, `finish_reason` read `length`, and the text sat
/// in `reasoning_content`. The digest fell back without a word in the log.
/// What: records the `max_tokens` each request carries, then answers that
/// response shape, parsed from synthetic wire JSON.
/// Test: `the_digest_requests_the_thinking_budget_13490`,
/// `an_empty_narrative_from_a_thinking_model_warns_and_falls_back_13490`.
struct ThinkingAdapter {
    max_tokens_seen: SeenMaxTokens,
}

#[async_trait]
impl InferenceAdapter for ThinkingAdapter {
    fn name(&self) -> &str {
        "thinking"
    }

    fn capabilities(&self) -> &ProviderCapabilities {
        capabilities(ProviderId::OpenAI)
    }

    async fn chat(&self, request: &ChatRequest) -> Result<ChatResponse, InferenceError> {
        self.max_tokens_seen
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(request.max_tokens);
        let body = serde_json::json!({
            "id": "gen-synthetic",
            "model": "test/thinking",
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "",
                    "reasoning_content": SYNTHETIC_REASONING
                },
                "finish_reason": "length"
            }],
            "usage": {}
        });
        Ok(serde_json::from_value(body).expect("synthetic response parses"))
    }
}

/// A hermetic daemon state whose manager seam serves a [`ThinkingAdapter`].
fn thinking_state() -> (Arc<DaemonState>, tempfile::TempDir, SeenMaxTokens) {
    let dir = tempfile::tempdir().expect("temp dir for hermetic DaemonState");
    let state = Arc::new(DaemonState::with_paths(&FrameworkPaths::under(dir.path())));
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let adapter: Arc<dyn InferenceAdapter> = Arc::new(ThinkingAdapter {
        max_tokens_seen: Arc::clone(&seen),
    });
    state
        .manager_state()
        .inference()
        .set_adapter(adapter, "test/thinking");
    (state, dir, seen)
}

/// #13490 AC4: the digest asks for a budget a thinking model can finish in.
/// Why: at 900 tokens a local thinking model spent every token reasoning on a
/// 13k-token snapshot and wrote no narrative. Pre-fix the request carries 900.
/// Test: this function IS the test.
#[tokio::test]
async fn the_digest_requests_the_thinking_budget_13490() {
    let (state, _dir, seen) = thinking_state();

    digest_op(&state, DigestQuery { scope: None })
        .await
        .expect("an empty narrative is a degrade, never an error");

    let seen = seen.lock().unwrap_or_else(|p| p.into_inner()).clone();
    assert_eq!(seen, [Some(4096)], "exactly one call, at 4096 max_tokens");
}

/// #13490 AC4: empty content from a thinking model warns, then falls back.
/// Why: pre-fix the empty-narrative branch logs nothing, so an operator sees a
/// 502 fallback with no cause. The warn names `finish_reason`, never the
/// reasoning text, and the outcome stays a failure: the reasoning is never
/// promoted to the narrative (fail-open check).
/// What: captures the digest call's events through the crate's
/// [`trusty_common::log_buffer::LogBufferLayer`] with `with_subscriber`, the
/// `reconcile_warns_that_a_terminal_record_has_a_live_tmux_session` pattern.
/// Test: this function IS the test.
#[tokio::test]
#[serial_test::serial]
async fn an_empty_narrative_from_a_thinking_model_warns_and_falls_back_13490() {
    use tracing::instrument::WithSubscriber;
    use tracing_subscriber::layer::SubscriberExt;

    crate::test_support::enable_event_capture();
    let (state, _dir, _seen) = thinking_state();
    let buffer = trusty_common::log_buffer::LogBuffer::new(64);
    let subscriber = tracing_subscriber::registry().with(
        trusty_common::log_buffer::LogBufferLayer::new(buffer.clone()),
    );

    let outcome = digest_op(&state, DigestQuery { scope: None })
        .with_subscriber(subscriber)
        .await
        .expect("an empty narrative is a degrade, never an error");

    assert!(matches!(outcome, DigestOutcome::Failed(_)), "{outcome:?}");
    assert_eq!(outcome.http_status(), StatusCode::BAD_GATEWAY);
    let body = outcome.into_body();
    assert_eq!(body.generated_by, "deterministic_fallback");
    assert_eq!(body.error.as_deref(), Some("inference_failed"));
    assert!(body.model.is_none());
    assert_eq!(
        body.narrative,
        deterministic_narrative(&body.scope, &body.status)
    );
    assert!(
        !body.narrative.contains(SYNTHETIC_REASONING),
        "reasoning text must never become the narrative"
    );

    let lines = buffer.tail(64);
    let warns: Vec<&String> = lines
        .iter()
        .filter(|l| l.contains("WARN") && l.contains("empty narrative"))
        .collect();
    assert_eq!(
        warns.len(),
        1,
        "exactly one empty-narrative warn: {lines:#?}"
    );
    let line = warns[0];
    assert!(line.contains("finish_reason=length"), "{line}");
    assert!(
        lines
            .iter()
            .all(|l| !l.contains("synthetic-reasoning-marker")),
        "the reasoning text must never be logged: {lines:#?}"
    );
}
