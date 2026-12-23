//! Unit tests for the digest scope parser, fallback templater, and prompt
//! builder (WI-3, #2580).
//!
//! Why: these pure helpers must be provable without a live model — scope parsing,
//! the clearly-marked deterministic fallback, and the snapshot-grounded prompt.
//! What: covers [`super::parse_scope`], [`super::deterministic_narrative`], and
//! [`super::build_digest_messages`] against an empty deterministic snapshot,
//! plus the #13490 stalled-provider bound, socket hang-up cancellation, and the
//! thinking-model empty narrative (budget, warn, fallback), the #13624 prompt
//! cap, and the #13738 token estimate and context clamp.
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
    DIGEST_CHAT_TIMEOUT, DIGEST_MAX_TOKENS, DigestOutcome, DigestQuery, DigestScope,
    build_digest_messages, deterministic_narrative, digest_op, parse_scope,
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
    let messages = build_digest_messages("portfolio", &status, 32_000);
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0].role, "system");
    assert_eq!(messages[1].role, "user");
    let user = messages[1].content.as_deref().unwrap_or_default();
    assert!(user.contains("Scope: portfolio"));
    assert!(
        user.contains("\"project_count\":0"),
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

// ── #13624: digest prompt budget ─────────────────────────────────────────

use super::super::digest_budget::{effective_budget, estimate_tokens};
use super::super::status::rollup_of;
use crate::daemon::managed_routes::{
    DeliverableStatusCounts, MilestoneStatusCounts, ProjectConfigFlags, ProjectStatusResponse,
    SessionStateCounts,
};

/// A project fixture: `active` sessions, last activity `age_secs` before a fixed epoch.
fn project(name: &str, active: usize, age_secs: Option<i64>) -> ProjectStatusResponse {
    let base = chrono::DateTime::from_timestamp(1_800_000_000, 0).expect("valid ts");
    ProjectStatusResponse {
        project_name: name.to_string(),
        repo_url: format!("https://github.com/example/{name}"),
        sessions: SessionStateCounts {
            provisioning: 0,
            active,
            stopped: 1,
            errored: 0,
            decommissioned: 0,
            total: active + 1,
        },
        last_activity_at: age_secs.map(|a| base - chrono::Duration::seconds(a)),
        config: ProjectConfigFlags {
            gh_user_set: true,
            github_binding_set: true,
            gh_account_set: true,
        },
        deliverables: DeliverableStatusCounts {
            proposed: 0,
            in_progress: 1,
            blocked: 0,
            complete: 0,
            delivered: 0,
            shipped: 0,
            total: 1,
        },
        milestones: MilestoneStatusCounts {
            proposed: 0,
            in_progress: 0,
            complete: 0,
            shipped: 0,
            total: 0,
            dangling_deliverable_refs: 0,
        },
    }
}

/// Estimated tokens of a built prompt (system + user), via [`estimate_tokens`].
fn prompt_tokens(messages: &[trusty_common::inference::ChatMessage]) -> usize {
    estimate_tokens(
        messages
            .iter()
            .map(|m| m.content.as_deref().unwrap_or_default().len())
            .sum(),
    )
}

/// Why: #13624 — a large portfolio overflowed the model context; the prompt must
/// fit the budget and say how many projects it dropped. Pre-fix code serialized
/// every project as pretty JSON (~600 bytes each, ~1.2 MB for 2,000) with no
/// note line, so both assertions fail there.
/// Test: itself.
#[test]
fn an_oversize_portfolio_fits_the_budget_with_a_dropped_line_13624() {
    let projects = (0..2000)
        .map(|i| project(&format!("p{i:04}"), 1, Some(i)))
        .collect();
    let status = rollup_of(projects);
    let messages = build_digest_messages("portfolio", &status, 32_000);
    assert!(prompt_tokens(&messages) <= 32_000, "over budget");
    let user = messages[1].content.as_deref().unwrap_or_default();
    assert!(
        user.contains("active project(s) dropped"),
        "must state the dropped count"
    );
    assert!(user.contains("\"project_count\":2000"), "totals cover all");
}

/// Why: #13624 ruling — idle projects shrink to a count before any active
/// project is dropped, and the oldest active project is dropped first.
/// Test: itself.
#[test]
fn idle_projects_collapse_before_the_oldest_active_is_dropped_13624() {
    let mut projects: Vec<_> = (0..40)
        .map(|i| project(&format!("idle{i:02}"), 0, Some(10_000)))
        .collect();
    projects.push(project("newest", 2, Some(1)));
    projects.push(project("middle", 2, Some(100)));
    projects.push(project("oldest", 2, Some(1000)));
    let status = rollup_of(projects);
    // A long scope label makes the per-project sizes small next to the base.
    let scope = "x".repeat(4000);
    let full_tokens = prompt_tokens(&build_digest_messages(&scope, &status, 1_000_000));
    let base = prompt_tokens(&build_digest_messages(
        &scope,
        &rollup_of(vec![]),
        1_000_000,
    ));
    let p_bytes = serde_json::to_string(&project("oldest", 2, Some(1000)))
        .expect("serializes")
        .len();
    assert!(
        p_bytes > 340,
        "fixture must outweigh the note line: {p_bytes}"
    );

    // Room for the three active projects but not for 40 idle ones.
    let budget = base + estimate_tokens(3 * p_bytes + 200);
    assert!(budget < full_tokens);
    let messages = build_digest_messages(&scope, &status, budget);
    assert!(prompt_tokens(&messages) <= budget);
    let user = messages[1].content.as_deref().unwrap_or_default();
    assert!(user.contains("\"idle_projects\":{\"count\":40}"), "{user}");
    assert!(!user.contains("idle00"), "idle projects are counts only");
    assert!(
        user.contains("\"oldest\"") && !user.contains("dropped"),
        "{user}"
    );

    // Room for two: exactly the oldest active project goes.
    let tighter_budget = base + estimate_tokens(2 * p_bytes + 400);
    let tighter = build_digest_messages(&scope, &status, tighter_budget);
    assert!(prompt_tokens(&tighter) <= tighter_budget);
    let user = tighter[1].content.as_deref().unwrap_or_default();
    assert!(user.contains("Note: 1 active project(s) dropped"), "{user}");
    assert!(!user.contains("\"oldest\""), "oldest dropped first: {user}");
    assert!(user.contains("\"newest\"") && user.contains("\"middle\""));
}

/// Why: #13624 — an in-budget snapshot is the compact status JSON, unchanged.
/// Test: itself.
#[test]
fn an_in_budget_snapshot_is_the_compact_status_13624() {
    let status = rollup_of(vec![project("alpha", 0, None), project("beta", 1, Some(5))]);
    let messages = build_digest_messages("portfolio", &status, 32_000);
    let user = messages[1].content.as_deref().unwrap_or_default();
    let compact = serde_json::to_string(&status).expect("serializes");
    assert!(user.ends_with(&compact), "{user}");
    assert!(!user.contains("idle_projects"));
}

/// Why: #13624 — a non-default `[manager] digest_prompt_budget_tokens` in the
/// daemon config is read by the manager state that the digest uses.
/// Test: itself.
#[test]
fn a_configured_digest_budget_is_honoured_13624() {
    let dir = tempfile::TempDir::new().expect("tempdir");
    std::fs::write(
        dir.path().join("config.toml"),
        "[manager]\ndigest_prompt_budget_tokens = 2000\n",
    )
    .expect("write config");
    let state = super::super::state::ManagerState::provision(
        dir.path(),
        crate::daemon::state::PalaceAccess::Writer,
    );
    assert_eq!(state.digest_prompt_budget_tokens(), 2000);
    let projects = (0..200)
        .map(|i| project(&format!("p{i:03}"), 1, Some(i)))
        .collect();
    let messages = build_digest_messages(
        "portfolio",
        &rollup_of(projects),
        state.digest_prompt_budget_tokens(),
    );
    assert!(prompt_tokens(&messages) <= 2000);
}

/// Why: #13624 critic round — a budget below the fixed-text size is used
/// exactly, never raised to a floor; the snapshot is cut to fit, and a warn
/// names the budget (#13738 review: the warn was unasserted).
/// Test: itself.
#[test]
#[serial_test::serial]
fn a_sub_floor_budget_is_used_exactly_with_a_warning_13624() {
    use tracing_subscriber::layer::SubscriberExt;

    let projects = (0..50)
        .map(|i| project(&format!("p{i:02}"), 1, Some(i)))
        .collect();
    let status = rollup_of(projects);
    let system_only = build_digest_messages("portfolio", &rollup_of(vec![]), 1_000_000)[0]
        .content
        .as_deref()
        .unwrap_or_default()
        .len();
    // Above the system prompt, below system + totals: the exact budget holds.
    let budget = estimate_tokens(system_only) + 20;
    crate::test_support::enable_event_capture();
    let buffer = trusty_common::log_buffer::LogBuffer::new(64);
    let subscriber = tracing_subscriber::registry().with(
        trusty_common::log_buffer::LogBufferLayer::new(buffer.clone()),
    );
    let messages = tracing::subscriber::with_default(subscriber, || {
        build_digest_messages("portfolio", &status, budget)
    });
    assert!(
        prompt_tokens(&messages) <= budget,
        "budget {budget} not met"
    );
    let lines = buffer.tail(64);
    let warn = lines
        .iter()
        .find(|l| l.contains("WARN") && l.contains("below the fixed-text size"))
        .unwrap_or_else(|| panic!("no sub-floor warn: {lines:#?}"));
    assert!(warn.contains(&format!("budget_tokens={budget}")), "{warn}");
    // Below the system prompt alone: the user message is empty.
    let messages = build_digest_messages("portfolio", &status, 10);
    assert_eq!(messages[1].content.as_deref().unwrap_or_default(), "");
}

/// One prompt a [`ScriptedAdapter`] received.
#[derive(Clone)]
struct SeenPrompt {
    /// Estimated tokens of system + user.
    tokens: usize,
    /// The user message, so a test can see the cap's markers.
    user: String,
}

/// The prompts a [`ScriptedAdapter`] received, in order.
type SeenPrompts = Arc<std::sync::Mutex<Vec<SeenPrompt>>>;

/// The context window the OpenAI-shaped stubs report by default.
const ROOMY_CONTEXT: usize = 128_000;

/// A stub adapter that records each prompt, then answers or fails.
///
/// Why: #13624 AC3/AC4 need the whole `digest_op` path with a provider that
/// either writes a narrative or refuses the call; #13738 needs one whose
/// model has a small context window.
/// What: `fail: false` answers a fixed narrative; `fail: true` returns
/// [`InferenceError::Transport`], as an overflowing context would surface.
/// `context` is what [`InferenceAdapter::context_window`] reports.
/// Test: `a_200_project_portfolio_gets_an_llm_digest_13624`,
/// `a_failed_digest_call_logs_the_prompt_size_13624`,
/// `a_32k_context_clamps_the_budget_and_trims_the_prompt_13738`.
struct ScriptedAdapter {
    fail: bool,
    context: usize,
    seen: SeenPrompts,
}

#[async_trait]
impl InferenceAdapter for ScriptedAdapter {
    fn name(&self) -> &str {
        "scripted"
    }

    fn capabilities(&self) -> &ProviderCapabilities {
        capabilities(ProviderId::OpenAI)
    }

    fn context_window(&self, _model: &str) -> usize {
        self.context
    }

    async fn chat(&self, request: &ChatRequest) -> Result<ChatResponse, InferenceError> {
        let user = request
            .messages
            .get(1)
            .and_then(|m| m.content.clone())
            .unwrap_or_default();
        self.seen
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(SeenPrompt {
                tokens: prompt_tokens(&request.messages),
                user,
            });
        if self.fail {
            return Err(InferenceError::Transport("context overflow".to_string()));
        }
        let body = serde_json::json!({
            "id": "gen-synthetic",
            "model": "test/scripted",
            "choices": [{
                "message": { "role": "assistant", "content": "synthetic digest" },
                "finish_reason": "stop"
            }],
            "usage": {}
        });
        Ok(serde_json::from_value(body).expect("synthetic response parses"))
    }
}

/// A hermetic state with `count` registered projects and a [`ScriptedAdapter`]
/// reporting `context`; `budget` writes `[manager] digest_prompt_budget_tokens`.
async fn portfolio_state(
    count: usize,
    fail: bool,
    context: usize,
    budget: Option<usize>,
) -> (Arc<DaemonState>, tempfile::TempDir, SeenPrompts) {
    let dir = tempfile::tempdir().expect("temp dir for hermetic DaemonState");
    if let Some(budget) = budget {
        let root = FrameworkPaths::under(dir.path()).root;
        std::fs::create_dir_all(&root).expect("framework root");
        std::fs::write(
            root.join("config.toml"),
            format!("[manager]\ndigest_prompt_budget_tokens = {budget}\n"),
        )
        .expect("write config");
    }
    let state = Arc::new(DaemonState::with_paths(&FrameworkPaths::under(dir.path())));
    let registry = state.project_registry().await;
    for i in 0..count {
        let name = format!("tm-example-{i:03}");
        let project = serde_json::from_value(serde_json::json!({
            "name": name,
            "repo_url": format!("https://github.com/example/{name}"),
            "default_branch": "main",
        }))
        .expect("project fixture parses");
        registry.register(project).await.expect("register");
    }
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let adapter: Arc<dyn InferenceAdapter> = Arc::new(ScriptedAdapter {
        fail,
        context,
        seen: Arc::clone(&seen),
    });
    state
        .manager_state()
        .inference()
        .set_adapter(adapter, "test/scripted");
    (state, dir, seen)
}

/// #13624 AC3: a 200-project portfolio stays in budget and gets an LLM digest.
/// Why: the budget tests only measure the prompt; this one drives `digest_op`
/// end to end, so a cap that broke the call would show as a fallback. The
/// snapshot must exceed the default budget, so the cap path really runs
/// (#13738 review: at bytes / 4 it never did).
/// Test: itself.
#[tokio::test]
async fn a_200_project_portfolio_gets_an_llm_digest_13624() {
    let (state, _dir, seen) = portfolio_state(200, false, ROOMY_CONTEXT, None).await;
    let budget = state.manager_state().digest_prompt_budget_tokens();

    let outcome = digest_op(&state, DigestQuery { scope: None })
        .await
        .expect("digest");

    assert!(
        matches!(outcome, DigestOutcome::Generated(_)),
        "{outcome:?}"
    );
    let body = outcome.into_body();
    assert_eq!(body.generated_by, "llm");
    assert_eq!(body.narrative, "synthetic digest");
    assert_eq!(body.status.projects.len(), 200, "snapshot covers all 200");
    let full = serde_json::to_string(&body.status).expect("serializes");
    assert!(
        estimate_tokens(full.len()) > budget,
        "premise: the full snapshot ({} bytes) exceeds the budget {budget}",
        full.len()
    );
    let seen = seen.lock().unwrap_or_else(|p| p.into_inner()).clone();
    assert_eq!(seen.len(), 1, "exactly one call");
    let sent = &seen[0];
    assert!(
        sent.tokens <= budget,
        "prompt {} > budget {budget}",
        sent.tokens
    );
    // Registered projects have no sessions, so the cap collapses all as idle.
    assert!(
        sent.user.contains("\"idle_projects\":{\"count\":200}"),
        "the cap path must run: {}",
        sent.user
    );
}

/// #13738 AC2: a 32k-context model clamps the budget and trims the prompt.
/// Why: the configured budget was never compared with the model's context.
/// Pre-fix, the 1,000,000-token budget is honoured, so the snapshot goes out
/// whole, with no idle-collapse marker and no clamp warn.
/// What: drives `digest_op` against a stub reporting a 32,768-token context;
/// the prompt plus the reply's `max_tokens` must fit, and the warn names the
/// configured and the clamped budget (the fail-open arm: state advances).
/// Test: itself.
#[tokio::test]
#[serial_test::serial]
async fn a_32k_context_clamps_the_budget_and_trims_the_prompt_13738() {
    use tracing::instrument::WithSubscriber;
    use tracing_subscriber::layer::SubscriberExt;

    const CONTEXT: usize = 32_768;
    crate::test_support::enable_event_capture();
    let (state, _dir, seen) = portfolio_state(200, false, CONTEXT, Some(1_000_000)).await;
    assert_eq!(
        state.manager_state().digest_prompt_budget_tokens(),
        1_000_000,
        "premise: the configured budget is read"
    );
    let buffer = trusty_common::log_buffer::LogBuffer::new(64);
    let subscriber = tracing_subscriber::registry().with(
        trusty_common::log_buffer::LogBufferLayer::new(buffer.clone()),
    );

    let outcome = digest_op(&state, DigestQuery { scope: None })
        .with_subscriber(subscriber)
        .await
        .expect("digest");

    assert!(
        matches!(outcome, DigestOutcome::Generated(_)),
        "a clamp is a warning, never a failure: {outcome:?}"
    );
    let ceiling = CONTEXT - DIGEST_MAX_TOKENS as usize;
    let seen = seen.lock().unwrap_or_else(|p| p.into_inner()).clone();
    assert_eq!(seen.len(), 1, "exactly one call");
    assert!(
        seen[0].tokens <= ceiling,
        "prompt {} + reply {DIGEST_MAX_TOKENS} > context {CONTEXT}",
        seen[0].tokens
    );
    assert!(
        seen[0].user.contains("\"idle_projects\":{\"count\":200}"),
        "the prompt must be trimmed: {}",
        seen[0].user
    );
    let lines = buffer.tail(64);
    let warn = lines
        .iter()
        .find(|l| l.contains("WARN") && l.contains("clamping"))
        .unwrap_or_else(|| panic!("no clamp warn: {lines:#?}"));
    assert!(warn.contains("configured_budget_tokens=1000000"), "{warn}");
    assert!(
        warn.contains(&format!("clamped_budget_tokens={ceiling}")),
        "{warn}"
    );
}

/// #13738: the budget ceiling is the context minus the reply, inclusive.
/// Test: itself.
#[test]
fn the_budget_clamps_to_the_context_minus_the_reply_13738() {
    assert_eq!(effective_budget(32_000, 128_000, 4096), 32_000, "fits");
    assert_eq!(effective_budget(28_672, 32_768, 4096), 28_672, "boundary");
    assert_eq!(effective_budget(32_000, 32_768, 4096), 28_672, "clamped");
    assert_eq!(effective_budget(32_000, 2_000, 4096), 0, "reply > context");
}

/// #13738 AC1: the estimate never under-counts compact-JSON digest input.
/// Why: #13624 measured 86,035 bytes as 30,117 tokens (2.86 bytes/token);
/// pre-fix bytes / 4 gives 21,509 for it, so both assertions fail there.
/// Test: itself.
#[test]
fn the_token_estimate_covers_the_measured_ratio_13738() {
    assert!(
        estimate_tokens(86_035) >= 30_117,
        "measured count: {}",
        estimate_tokens(86_035)
    );
    let projects = (0..200)
        .map(|i| project(&format!("p{i:03}"), 1, Some(i)))
        .collect();
    let json = serde_json::to_string(&rollup_of(projects)).expect("serializes");
    let implied = (json.len() * 100).div_ceil(286);
    assert!(
        estimate_tokens(json.len()) >= implied,
        "{} bytes: estimate {} < implied {implied}",
        json.len(),
        estimate_tokens(json.len())
    );
}

/// #13624 AC4: a failed call logs the prompt size and budget it sent.
/// Why: pre-fix the warn carried only the error text, so a context overflow
/// read the same as any other provider failure.
/// What: captures events with the `LogBufferLayer` pattern used above.
/// Test: itself.
#[tokio::test]
#[serial_test::serial]
async fn a_failed_digest_call_logs_the_prompt_size_13624() {
    use tracing::instrument::WithSubscriber;
    use tracing_subscriber::layer::SubscriberExt;

    crate::test_support::enable_event_capture();
    let (state, _dir, seen) = portfolio_state(3, true, ROOMY_CONTEXT, None).await;
    let budget = state.manager_state().digest_prompt_budget_tokens();
    let buffer = trusty_common::log_buffer::LogBuffer::new(64);
    let subscriber = tracing_subscriber::registry().with(
        trusty_common::log_buffer::LogBufferLayer::new(buffer.clone()),
    );

    let outcome = digest_op(&state, DigestQuery { scope: None })
        .with_subscriber(subscriber)
        .await
        .expect("a failed call is a degrade, never an error");

    assert!(matches!(outcome, DigestOutcome::Failed(_)), "{outcome:?}");
    let sent = seen.lock().unwrap_or_else(|p| p.into_inner())[0].tokens;
    let lines = buffer.tail(64);
    let line = lines
        .iter()
        .find(|l| l.contains("WARN") && l.contains("inference call failed"))
        .unwrap_or_else(|| panic!("no failure warn: {lines:#?}"));
    assert!(line.contains("context overflow"), "{line}");
    assert!(
        line.contains(&format!("prompt_tokens_est={sent}")),
        "{line}"
    );
    assert!(line.contains(&format!("budget_tokens={budget}")), "{line}");
    assert!(line.contains("prompt_bytes="), "{line}");
}
