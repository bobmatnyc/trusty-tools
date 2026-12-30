//! Unit tests for `service::handlers`.
//!
//! Why: split from `handlers.rs` to keep that file under the 500-line cap
//! while preserving full test coverage for all route handlers.
//! What: exercises `resolve_diff_source`, `handle_health`, `handle_status`,
//! and `handle_review` by calling each directly over `&AppState` — since #6277
//! they are plain async functions with no transport in the way.
//! Test: this is the test module; each `#[test]` / `#[tokio::test]` function
//! is a self-contained unit test.

use std::sync::Arc;

use async_trait::async_trait;

use crate::{
    integrations::{
        analyze_client::{
            AnalyzeClient, AnalyzeClientError, AnalyzeHealthResponse, ComplexityHotspot, Smell,
        },
        search_client::{
            EmbedderState, HealthResponse as SearchHealth, HttpSearchClient, IndexInfo,
            SearchClient, SearchClientError, SearchResult,
        },
    },
    llm::{LlmError, LlmProvider, LlmRequest, LlmResponse},
    pipeline::DiffSource,
    service::handlers::{AppState, ReviewRequest, handle_health, handle_review, handle_status},
};

// ── Fake LLM ─────────────────────────────────────────────────────────────────

pub(super) struct FakeLlm;

#[async_trait]
impl LlmProvider for FakeLlm {
    fn name(&self) -> &str {
        "fake"
    }

    async fn complete(&self, req: LlmRequest) -> Result<LlmResponse, LlmError> {
        Ok(LlmResponse {
            text: r#"LGTM.

```json
{"verdict":"APPROVE","summary":"Looks good","findings":[]}
```"#
                .to_string(),
            model: req.model.clone(),
            input_tokens: 10,
            output_tokens: 5,
            latency_ms: 1,
            cost_usd: Some(0.0),
            finish_reason: None,
            ..Default::default()
        })
    }
}

// ── Fake search ───────────────────────────────────────────────────────────────

pub(super) struct FakeSearch;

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
            status: "ok".to_string(),
            embedder: EmbedderState::Bool(true),
            warmboot_summary: None,
        })
    }

    async fn list_indexes(&self) -> Result<Vec<IndexInfo>, SearchClientError> {
        Ok(vec![])
    }

    async fn search(
        &self,
        _index_id: &str,
        _query: &str,
        _top_k: Option<u32>,
    ) -> Result<Vec<SearchResult>, SearchClientError> {
        Ok(vec![])
    }
}

pub(super) struct FailSearch;

#[async_trait]
impl SearchClient for FailSearch {
    // #6686: the per-index probe the gate decides on. This stand-in reports a
    // fully-ready index so the fake exercises the branch under test, not this one.
    async fn index_status(
        &self,
        index_id: &str,
    ) -> Result<crate::integrations::search_client::IndexStatusResponse, SearchClientError> {
        Ok(crate::integrations::search_client::IndexStatusResponse::ready(index_id))
    }

    async fn health(&self) -> Result<SearchHealth, SearchClientError> {
        Err(SearchClientError::Unavailable("down".to_string()))
    }

    async fn list_indexes(&self) -> Result<Vec<IndexInfo>, SearchClientError> {
        Err(SearchClientError::Unavailable("down".to_string()))
    }

    async fn search(
        &self,
        _: &str,
        _: &str,
        _: Option<u32>,
    ) -> Result<Vec<SearchResult>, SearchClientError> {
        Err(SearchClientError::Unavailable("down".to_string()))
    }
}

/// A search stub whose `health()` succeeds at the transport level but reports
/// an unhealthy embedder — exercises the `Ok(Ok(v))` + `is_healthy(v) ==
/// false` branch of `bounded_probe` end-to-end through a real `SearchClient`
/// (#3658 coverage gap: a degraded-but-answering dep must report
/// `state:"unreachable"`, distinct from `state:"timeout"`).
pub(super) struct UnhealthySearch;

#[async_trait]
impl SearchClient for UnhealthySearch {
    // #6686: the per-index probe the gate decides on. This stand-in reports a
    // fully-ready index so the fake exercises the branch under test, not this one.
    async fn index_status(
        &self,
        index_id: &str,
    ) -> Result<crate::integrations::search_client::IndexStatusResponse, SearchClientError> {
        Ok(crate::integrations::search_client::IndexStatusResponse::ready(index_id))
    }

    async fn health(&self) -> Result<SearchHealth, SearchClientError> {
        // Transport succeeds (HTTP 200, valid JSON) but the embedder isn't
        // ready, so `HealthResponse::is_healthy()` is `false` — e.g. a
        // degraded/cold-starting trusty-search that answers but isn't ready.
        Ok(SearchHealth {
            status: "ok".to_string(),
            embedder: EmbedderState::Bool(false),
            warmboot_summary: None,
        })
    }

    async fn list_indexes(&self) -> Result<Vec<IndexInfo>, SearchClientError> {
        Ok(vec![])
    }

    async fn search(
        &self,
        _index_id: &str,
        _query: &str,
        _top_k: Option<u32>,
    ) -> Result<Vec<SearchResult>, SearchClientError> {
        Ok(vec![])
    }
}

/// A search stub whose `health()` reports `status: "degraded"` purely from a
/// benign, intentional watcher-disable on a network mount
/// (`warm_boot_degraded: false`) — the exact issue #3693 scenario: search is
/// fully functional, so `handle_health` must still report `reachable: true`
/// / top-level `status: "ok"`.
pub(super) struct DegradedButServingSearch;

#[async_trait]
impl SearchClient for DegradedButServingSearch {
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
            status: "degraded".to_string(),
            embedder: EmbedderState::Bool(true),
            warmboot_summary: Some(crate::integrations::health::WarmBootSummary {
                warm_boot_degraded: false,
                ..Default::default()
            }),
        })
    }

    async fn list_indexes(&self) -> Result<Vec<IndexInfo>, SearchClientError> {
        Ok(vec![])
    }

    async fn search(
        &self,
        _index_id: &str,
        _query: &str,
        _top_k: Option<u32>,
    ) -> Result<Vec<SearchResult>, SearchClientError> {
        Ok(vec![])
    }
}

/// A search stub reproducing the LIVE payload from #4086: up, embedder ready,
/// answering queries, but with a real warm-boot gap (11 indexes skipped on a
/// scan timeout, 3 with a failed corpus).
pub(super) struct WarmBootGapSearch;

#[async_trait]
impl SearchClient for WarmBootGapSearch {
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
            status: "degraded".to_string(),
            embedder: EmbedderState::Str("ready".to_string()),
            warmboot_summary: Some(crate::integrations::health::WarmBootSummary {
                indexes_loaded: 20,
                indexes_skipped_timeout: 11,
                indexes_corpus_failed: 3,
                warm_boot_degraded: true,
                ..Default::default()
            }),
        })
    }

    async fn list_indexes(&self) -> Result<Vec<IndexInfo>, SearchClientError> {
        Ok(vec![])
    }

    async fn search(
        &self,
        _index_id: &str,
        _query: &str,
        _top_k: Option<u32>,
    ) -> Result<Vec<SearchResult>, SearchClientError> {
        Ok(vec![])
    }
}

/// REGRESSION (#4086): `probe_deps` must publish a serving-but-degraded
/// trusty-search as REACHABLE, with the gap in `state`/`detail`.
///
/// Why: the type-level guard (`dep_state_degraded_is_reachable`) proves the
/// mapping; this proves the whole probe path actually produces it from a real
/// `SearchClient` response, which is where the false "unreachable" was minted.
/// What: probes `WarmBootGapSearch`; asserts `reachable`, `state == Degraded`,
/// a detail naming the corpus failures, and that `compute_status` still reports
/// `"degraded"` overall so the gap is not swallowed.
/// Test: this test itself.
#[tokio::test]
async fn probe_deps_degraded_search_is_reachable() {
    use super::{DepState, compute_status, probe_deps};
    use crate::service::inference_probe::InferenceStatus;

    let state = AppState::new(
        crate::config::ReviewConfig::load(None),
        Arc::new(FakeLlm),
        Arc::new(WarmBootGapSearch),
        None,
    );
    let deps = probe_deps(&state).await;

    assert!(
        deps.trusty_search.reachable,
        "a daemon that answered the probe must be reachable, whatever its warm boot did (#4086)"
    );
    assert_eq!(deps.trusty_search.state, DepState::Degraded);
    assert!(
        deps.trusty_search
            .detail
            .as_deref()
            .is_some_and(|d| d.contains("failed to open their corpus")),
        "the gap must be explained, not just named; got: {:?}",
        deps.trusty_search.detail
    );
    assert_eq!(
        compute_status(InferenceStatus::Ok, &deps),
        "degraded",
        "correcting the reachability lie must not hide the gap — overall status stays degraded"
    );
}

// ── Fake LLM that returns auth error ─────────────────────────────────────────

pub(super) struct AuthErrorLlm;

#[async_trait]
impl LlmProvider for AuthErrorLlm {
    fn name(&self) -> &str {
        "auth-error-fake"
    }

    async fn complete(&self, _req: LlmRequest) -> Result<LlmResponse, LlmError> {
        Err(LlmError::AccessDenied("test: invalid credentials".into()))
    }
}

// ── Fake analyze ──────────────────────────────────────────────────────────────

pub(super) struct FakeAnalyze;

#[async_trait]
impl AnalyzeClient for FakeAnalyze {
    async fn health(&self) -> Result<AnalyzeHealthResponse, AnalyzeClientError> {
        Err(AnalyzeClientError::Unavailable("not running".to_string()))
    }

    async fn has_analysis(&self, _: &str) -> bool {
        false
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

// ── Test state builder ────────────────────────────────────────────────────────

pub(super) fn test_state() -> AppState {
    AppState::new(
        crate::config::ReviewConfig::load(None),
        Arc::new(FakeLlm),
        Arc::new(FakeSearch),
        None,
    )
}

fn test_state_with_failing_search() -> AppState {
    AppState::new(
        crate::config::ReviewConfig::load(None),
        Arc::new(FakeLlm),
        Arc::new(FailSearch),
        Some(Arc::new(FakeAnalyze)),
    )
}

// ── Tests ─────────────────────────────────────────────────────────────────────

/// `ReviewRequest` deserializes from a body WITHOUT the optional context fields
/// (#1618 back-compat).
///
/// Why: existing callers send only owner/repo/pr (or local_diff_text); adding the
/// new `#[serde(default)]` Option fields must not break them — the missing keys
/// default to None.
#[test]
fn review_request_deserializes_without_optional_context() {
    let body = r#"{"owner":"acme","repo":"backend","pr":42}"#;
    let req: ReviewRequest = serde_json::from_str(body).expect("legacy body must deserialize");
    assert_eq!(req.owner.as_deref(), Some("acme"));
    assert_eq!(req.pr, Some(42));
    assert!(
        req.pr_description.is_none(),
        "pr_description defaults to None"
    );
    assert!(
        req.pr_discussion.is_none(),
        "pr_discussion defaults to None"
    );
    assert!(
        req.referenced_code.is_none(),
        "referenced_code defaults to None"
    );
}

/// `ReviewRequest` deserializes WITH the optional context fields (#1618).
///
/// Why: the new fields must round-trip from the wire so callers can supply PR
/// description, discussion, and referenced code under exactly these names.
#[test]
fn review_request_deserializes_with_optional_context() {
    let body = r#"{
        "local_diff_text": "+fn x() {}\n",
        "pr_description": "Adds a retry guard.",
        "pr_discussion": "Author: checked the source; no values exceed the cap.",
        "referenced_code": "pub const CAP: u32 = 100;",
        "author_intent": "as-is legacy migration"
    }"#;
    let req: ReviewRequest =
        serde_json::from_str(body).expect("body with context must deserialize");
    // #10758: the optional author-intent field.
    assert_eq!(req.author_intent.as_deref(), Some("as-is legacy migration"));
    assert_eq!(req.pr_description.as_deref(), Some("Adds a retry guard."));
    assert_eq!(
        req.pr_discussion.as_deref(),
        Some("Author: checked the source; no values exceed the cap.")
    );
    assert_eq!(
        req.referenced_code.as_deref(),
        Some("pub const CAP: u32 = 100;")
    );
}

#[test]
fn resolve_diff_source_requires_owner_repo_pr() {
    use super::resolve_diff_source;
    let req = ReviewRequest {
        owner: None,
        repo: None,
        pr: None,
        local_diff_text: None,
        ..Default::default()
    };
    let result = resolve_diff_source(&req);
    assert!(
        result.is_err(),
        "missing owner/repo/pr must produce an error"
    );
}

#[test]
fn resolve_diff_source_github_all_present() {
    use super::resolve_diff_source;
    let req = ReviewRequest {
        owner: Some("acme".to_string()),
        repo: Some("backend".to_string()),
        pr: Some(42),
        local_diff_text: None,
        ..Default::default()
    };
    let source = resolve_diff_source(&req).expect("should succeed");
    match source {
        DiffSource::Github {
            owner, repo, pr, ..
        } => {
            assert_eq!(owner, "acme");
            assert_eq!(repo, "backend");
            assert_eq!(pr, 42);
        }
        _ => panic!("expected DiffSource::Github"),
    }
}

#[test]
fn resolve_diff_source_local_diff_text() {
    use super::resolve_diff_source;
    let req = ReviewRequest {
        owner: None,
        repo: None,
        pr: None,
        local_diff_text: Some("+fn hello() {}\n".to_string()),
        ..Default::default()
    };
    let source = resolve_diff_source(&req).expect("local_diff_text should succeed");
    assert!(
        matches!(source, DiffSource::LocalFile { .. }),
        "expected DiffSource::LocalFile"
    );
}

#[tokio::test]
async fn health_handler_returns_a_status_word() {
    let state = test_state();
    let health = handle_health(&state).await;
    assert_eq!(health.status, "ok");
}

/// Why: an unreachable required dependency degrades the STATUS FIELD; it does
/// not turn the answer into a failure. Over HTTP that was "200 with a degraded
/// body, never a 5xx" (spec REV-706); over UDS it is "a result frame, never an
/// error frame". `tctl`'s probe reads the body either way and only a transport
/// failure may authorise a restart (#4246), so collapsing this into an error
/// would hand it grounds to kickstart a daemon that is up.
/// Test: this is the test.
#[tokio::test]
async fn health_handler_with_failing_search_reports_degraded_not_a_failure() {
    let state = test_state_with_failing_search();
    let health = handle_health(&state).await;
    assert_eq!(health.status, "degraded");
    assert!(!health.deps.trusty_search.reachable);
}

#[tokio::test]
async fn status_handler_returns_zero_in_flight() {
    let state = test_state();
    let status = handle_status(&state).await;
    assert_eq!(status.in_flight, 0);
    assert_eq!(status.last_error, None);
}

/// Why: a request naming neither a GitHub PR nor a local diff must come back as
/// a structured refusal with a reason. Over HTTP that was a 400 carrying an
/// `error` string; #6277 makes it an `invalid_params` frame carrying the same
/// message, so a caller still learns which field it left out.
/// Test: this is the test.
#[tokio::test]
async fn review_handler_bad_request_missing_fields() {
    let state = test_state();
    let req = ReviewRequest {
        owner: None,
        repo: None,
        pr: None,
        local_diff_text: None,
        ..Default::default()
    };
    let err = handle_review(&state, req)
        .await
        .expect_err("a request naming no diff source must be refused");
    assert_eq!(err.code, trusty_common::uds::server::CODE_INVALID_PARAMS);
    assert!(
        err.message.contains("owner"),
        "the refusal must name the missing field: {}",
        err.message
    );
}

// ── in_flight counter leak (#5020) ────────────────────────────────────────────

/// A search stub that signals once `health()` is entered and then never
/// answers, parking `handle_review` inside `run_review`'s required-context
/// gate.
///
/// Why: reproducing the leak needs the handler future to be dropped while it is
/// suspended mid-review — exactly what a client disconnect does. Signalling on
/// entry makes that deterministic: the test waits for the signal instead of
/// sleeping and hoping.
/// What: sends on a one-shot channel the first time `health()` runs, then awaits
/// `std::future::pending`.
/// Test: `review_handler_decrements_in_flight_when_client_disconnects`.
struct ParkingSearch {
    entered: std::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
}

#[async_trait]
impl SearchClient for ParkingSearch {
    // #6686: the per-index probe the gate decides on. This stand-in reports a
    // fully-ready index so the fake exercises the branch under test, not this one.
    async fn index_status(
        &self,
        index_id: &str,
    ) -> Result<crate::integrations::search_client::IndexStatusResponse, SearchClientError> {
        Ok(crate::integrations::search_client::IndexStatusResponse::ready(index_id))
    }

    async fn health(&self) -> Result<SearchHealth, SearchClientError> {
        if let Some(tx) = self
            .entered
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
        {
            let _ = tx.send(());
        }
        std::future::pending::<()>().await;
        unreachable!("ParkingSearch::health never resolves")
    }

    async fn list_indexes(&self) -> Result<Vec<IndexInfo>, SearchClientError> {
        Ok(vec![])
    }

    async fn search(
        &self,
        _index_id: &str,
        _query: &str,
        _top_k: Option<u32>,
    ) -> Result<Vec<SearchResult>, SearchClientError> {
        Ok(vec![])
    }
}

/// REGRESSION (#5020): dropping the `handle_review` future mid-review must
/// still release the `in_flight` slot.
///
/// Why: the counter was raised before the `await` and lowered after it, so a
/// dropped future — which a client disconnect or a consumer timeout produces
/// against a long review — skipped the decrement entirely. The counter then only
/// grew, and `GET /status` (whose sole load signal it is) reported a figure that
/// never came back down until the process restarted. A fix that only handles the
/// normal return path leaves this test red.
/// What: parks the review inside the context gate, confirms the counter reads 1
/// while it is suspended, drops the future without ever polling it to
/// completion, and asserts the counter returns to 0.
/// Test: this test. Fails pre-fix at the final assertion, which reads 1.
#[tokio::test]
async fn review_handler_decrements_in_flight_when_client_disconnects() {
    use std::sync::atomic::Ordering;

    let (tx, rx) = tokio::sync::oneshot::channel();
    let state = AppState::new(
        crate::config::ReviewConfig::load(None),
        Arc::new(FakeLlm),
        Arc::new(ParkingSearch {
            entered: std::sync::Mutex::new(Some(tx)),
        }),
        None,
    );

    let req = ReviewRequest {
        local_diff_text: Some("+fn hello() {}\n".to_string()),
        ..Default::default()
    };
    let mut fut = Box::pin(handle_review(&state, req));

    // Drive the handler only until the review is provably suspended inside the
    // pipeline — no sleep, no timeout guess.
    tokio::select! {
        _ = &mut fut => panic!("the parked review must not complete"),
        signal = rx => signal.expect("the review must reach the context gate"),
    }

    assert_eq!(
        state.in_flight.load(Ordering::Relaxed),
        1,
        "the counter must be raised while a review is running"
    );

    // The client hangs up: the connection task drops the handler future
    // mid-`await` (#6277: the accept loop, where axum used to be).
    drop(fut);

    assert_eq!(
        state.in_flight.load(Ordering::Relaxed),
        0,
        "a dropped handler future must still release the in_flight slot — leaking it \
         is what pinned /status at a load figure that never came down (#5020)"
    );
}

/// REGRESSION (#4254): `/health` reports the dry_run `handle_review` executes
/// with, never the raw config flag.
///
/// Why: the same defect the MCP pair carried — a process configured live
/// answered `dry_run: false` while every review it ran was dry and posted
/// nothing. A caller that trusts health believed reviews reached GitHub.
/// What: builds a state whose config says LIVE, calls `handle_health`, and
/// asserts the reported `dry_run` is `true` with a reason naming the gate.
/// Pre-fix this asserted `false == true` and failed.
/// Test: this test itself.
#[tokio::test]
async fn health_reports_the_dry_run_the_review_path_executes() {
    let mut config = crate::config::ReviewConfig::load(None);
    config.dry_run = false;
    let state = AppState::new(config, Arc::new(FakeLlm), Arc::new(FakeSearch), None);

    let health = handle_health(&state).await;

    assert!(
        health.dry_run,
        "handle_review forces dry-run, so /health must report dry_run: true"
    );
    let reason = health
        .dry_run_reason
        .expect("a forced dry-run names its gate");
    assert!(
        reason.contains("never posts"),
        "the reason names the gate: {reason}"
    );
}

// ── Inference-probe handler tests (#719) ──────────────────────────────────────

/// /health includes `inference: "ok"` and `status: "ok"` when the LLM succeeds.
///
/// Why: validates the happy-path response shape introduced in #719.
/// What: calls handle_health with FakeLlm (always succeeds); deserialises the
/// response body and asserts `inference == "ok"` and `status == "ok"`.
/// Test: this test itself.
#[tokio::test]
async fn health_inference_ok_when_llm_succeeds() {
    let state = test_state();
    let health = handle_health(&state).await;
    let body_bytes = serde_json::to_vec(&health).expect("serialize health");
    let body: serde_json::Value = serde_json::from_slice(&body_bytes).expect("valid JSON");

    assert_eq!(
        body["inference"], "ok",
        "inference must be 'ok' for FakeLlm"
    );
    assert_eq!(
        body["status"], "ok",
        "status must be 'ok' when inference is ok"
    );
    assert!(
        body["reviewer_model"].is_string(),
        "reviewer_model must be present"
    );
    assert!(body["dry_run"].is_boolean(), "dry_run must be present");
    assert!(body["deps"].is_object(), "deps must be present");
    // #3658: fast/healthy dep path must report the new tri-state field as
    // "ok" without disturbing the pre-existing `reachable` boolean.
    assert_eq!(
        body["deps"]["trusty_search"]["state"], "ok",
        "healthy fast dep must report state:ok (#3658)"
    );
    assert_eq!(
        body["deps"]["trusty_search"]["reachable"], true,
        "healthy fast dep must still report reachable:true (back-compat)"
    );
}

/// /health sets `status: "degraded"` and `inference: "auth_error"` on LLM auth failure.
///
/// Why: validates the degraded-path response shape introduced in #719 — callers
/// that gate on `status` alone need it to flip to `"degraded"` without also
/// parsing `inference`.
/// What: uses AuthErrorLlm (returns AccessDenied); asserts `inference == "auth_error"`
/// and `status == "degraded"`.  HTTP 200 is still returned (degraded is in the body).
/// Test: this test itself.
#[tokio::test]
async fn health_inference_auth_error_sets_degraded() {
    let state = AppState::new(
        crate::config::ReviewConfig::load(None),
        Arc::new(AuthErrorLlm),
        Arc::new(FakeSearch),
        None,
    );
    let health = handle_health(&state).await;
    let body_bytes = serde_json::to_vec(&health).expect("serialize health");
    let body: serde_json::Value = serde_json::from_slice(&body_bytes).expect("valid JSON");

    assert_eq!(
        body["inference"], "auth_error",
        "AccessDenied LLM error must map to auth_error"
    );
    assert_eq!(
        body["status"], "degraded",
        "status must be degraded when inference != ok"
    );
}

// ── Bounded dep-probe tests (#3658) ───────────────────────────────────────────
//
// Why: trusty-review's /health hung with no internal timeout when
// trusty-search was slow (not down) — the dep probe was unbounded. These
// tests prove: (1) a stalled dep is bounded and reported distinctly as
// `state:"timeout"`; (2) the fast/healthy path is unchanged; (3) a hard-down
// dep still reports `reachable:false` (covered above via
// `health_status_degraded_required_dep_down` / `health_required_dep_down_sets_degraded`
// in `handlers_status_tests.rs`, extended with a `state:"unreachable"` check).
//
// Env-var race note (code-review, #2688 postmortem class): the
// `#[serial_test::serial]` tests below mutate `TRUSTY_REVIEW_DEP_PROBE_TIMEOUT_SECS`
// for the duration of the test, but the many NON-serial `handle_health` tests
// in this file (`health_handler_returns_ok`, `health_inference_ok_when_llm_succeeds`,
// etc.) also transitively read that var via `dep_probe_timeout()` — and
// `serial_test::serial` only serialises against OTHER `#[serial]`-tagged tests,
// not against every test in the binary, so a non-serial reader CAN observe a
// transient override from one of these tests mid-run. This is benign today
// only because `dep_probe_timeout()` itself treats every value these tests
// ever set (`"0"`, `"not-a-number"`, `"1"`, `"5"`) as either a valid small
// positive timeout or a safe fallback to the 2s default — never a value that
// would hang or corrupt a concurrent reader. If a future test needs to set a
// value that is NOT safely handled by `dep_probe_timeout()`'s own fallback
// (there currently is no such value), it must serialise the readers too, not
// just itself.

/// `/health` returns within the bound, reporting `state:"timeout"`, when
/// trusty-search accepts a connection but never responds (#3658).
///
/// Why: this is the exact prod repro from #3658 — a memory-pressured
/// trusty-search that is slow, not down. Post-#722 the endpoint eventually
/// reported `reachable:false`, but the probe itself was unbounded, so the
/// whole handler could hang indefinitely. This test uses a real TCP listener
/// that accepts but never writes a response — reproducing the actual hang at
/// the transport layer, not just a mocked async delay — and asserts the
/// handler still returns promptly.
/// What: binds a listener, spawns a task that accepts the connection and then
/// awaits forever (`std::future::pending`) without responding; points an
/// `HttpSearchClient` at it; overrides `TRUSTY_REVIEW_DEP_PROBE_TIMEOUT_SECS=1`
/// so the test is fast and deterministic; calls `handle_health` and asserts
/// wall-clock elapsed stays well under the old 30 s client-level timeout,
/// and that the response reports `deps.trusty_search.state == "timeout"` with
/// `reachable == false`.
/// Test: this test itself (condition: bounded elapsed time + response shape,
/// no arbitrary sleep-as-assertion).
#[tokio::test]
#[serial_test::serial]
async fn health_stalled_dep_returns_timeout_state_within_bound() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind ephemeral port");
    let addr = listener.local_addr().expect("local_addr");
    let base_url = format!("http://{addr}");

    // Accept the connection but never read or write anything — the listener
    // simply holds it open, simulating a memory-pressured trusty-search that
    // is slow (not down): it answers the TCP handshake but never completes
    // the HTTP response.
    let _mock_handle = tokio::spawn(async move {
        let _sock = listener.accept().await.expect("accept");
        std::future::pending::<()>().await;
    });

    // SAFETY: #[serial_test::serial] ensures no other thread mutates env vars
    // concurrently in this process during this test. A short override keeps
    // the test fast without depending on the 2 s production default.
    unsafe { std::env::set_var("TRUSTY_REVIEW_DEP_PROBE_TIMEOUT_SECS", "1") };

    let search = Arc::new(HttpSearchClient::new(base_url).expect("client construction"));
    let state = AppState::new(
        crate::config::ReviewConfig::load(None),
        Arc::new(FakeLlm),
        search,
        None,
    );

    let start = std::time::Instant::now();
    let health = handle_health(&state).await;
    let elapsed = start.elapsed();

    unsafe { std::env::remove_var("TRUSTY_REVIEW_DEP_PROBE_TIMEOUT_SECS") };

    assert!(
        elapsed < std::time::Duration::from_secs(5),
        "health must return within the bound even when trusty-search stalls \
         (took {elapsed:?}); the whole point of #3658 is that it must NOT wait \
         out the client's own transport timeout"
    );

    let body: serde_json::Value = serde_json::to_value(&health).expect("serialize health");

    assert_eq!(
        body["deps"]["trusty_search"]["state"], "timeout",
        "stalled dep must report a distinct state:timeout, not collapsed into reachable:false-only (#3658)"
    );
    assert_eq!(
        body["deps"]["trusty_search"]["reachable"], false,
        "reachable must still be false for back-compat when the dep times out"
    );
}

// ── DepState serialisation + bounded_probe unit tests (#3658, #4086) ──────────

/// Minimal `classify` closure for the `bounded_probe` unit tests: `true` maps to
/// a healthy dep, `false` to one that cannot serve.
///
/// Why: `bounded_probe` now takes a `(DepState, Option<String>)` classifier
/// rather than a bool predicate (#4086); sharing one helper keeps the four probe
/// tests focused on the branch each exercises.
/// What: `true` → `(DepState::Ok, None)`; `false` → `(DepState::Unreachable, …)`.
/// Test: used by the `bounded_probe_*` tests below.
fn classify_bool(v: bool) -> (super::DepState, Option<String>) {
    if v {
        (super::DepState::Ok, None)
    } else {
        (
            super::DepState::Unreachable,
            Some("dep reported itself unable to serve".to_string()),
        )
    }
}

/// `DepState` serialises as the documented lowercase strings.
///
/// Why: `handlers.rs`'s doc comment on `DepState` promises `"ok"` /
/// `"degraded"` / `"unreachable"` / `"timeout"` via
/// `#[serde(rename_all = "snake_case")]`; this test locks that contract in so a
/// future derive-attribute change is caught immediately rather than surfacing as
/// a silent wire-format break.
/// What: serialises each variant via `serde_json::to_value` and compares
/// against the exact lowercase string.
/// Test: this test itself.
#[test]
fn dep_state_serialises_lowercase() {
    use super::DepState;

    assert_eq!(
        serde_json::to_value(DepState::Ok).unwrap(),
        serde_json::json!("ok")
    );
    assert_eq!(
        serde_json::to_value(DepState::Degraded).unwrap(),
        serde_json::json!("degraded")
    );
    assert_eq!(
        serde_json::to_value(DepState::Unreachable).unwrap(),
        serde_json::json!("unreachable")
    );
    assert_eq!(
        serde_json::to_value(DepState::Timeout).unwrap(),
        serde_json::json!("timeout")
    );
}

/// REGRESSION (#4086): `reachable` must describe the transport, never the
/// dependency's capability.
///
/// Why: reporting a live, answering daemon as `reachable: false` sent an
/// operator hunting a process that was running the whole time. `Degraded` is the
/// state that regression produced, so it is the one that must read as reachable.
/// What: asserts `is_reachable()` for every variant.
/// Test: this test itself.
#[test]
fn dep_state_degraded_is_reachable() {
    use super::DepState;

    assert!(
        DepState::Degraded.is_reachable(),
        "a dependency that answered the probe is reachable, whatever it reported (#4086)"
    );
    assert!(DepState::Ok.is_reachable());
    assert!(
        !DepState::Unreachable.is_reachable(),
        "only a failed probe is unreachable"
    );
    assert!(
        !DepState::Timeout.is_reachable(),
        "a probe that never answered is not reachable"
    );
}

/// `bounded_probe` carries a `Degraded` classification and its reason through
/// unchanged (#4086).
///
/// Why: the whole point of the middle state is the reason attached to it. A
/// `Degraded` state whose detail was dropped on the floor would be as
/// unactionable as the single word it replaced.
/// What: classifies an `Ok` response as `Degraded` with a reason; asserts both
/// the state and the exact reason survive.
/// Test: this test itself.
#[tokio::test]
async fn bounded_probe_degraded_carries_detail() {
    use super::{DepState, bounded_probe};

    let (state, detail) = bounded_probe(
        async { Ok::<bool, &str>(true) },
        std::time::Duration::from_millis(50),
        |_| {
            (
                DepState::Degraded,
                Some("3 index(es) failed to open their corpus".to_string()),
            )
        },
    )
    .await;

    assert_eq!(state, DepState::Degraded);
    assert_eq!(
        detail.as_deref(),
        Some("3 index(es) failed to open their corpus"),
        "the degradation reason must survive the probe, not be reduced to a state word"
    );
}

/// `bounded_probe` returns `DepState::Ok` when the future resolves `Ok(v)`
/// within the deadline and `is_healthy(v)` is `true`.
///
/// Why: the straightforward happy path of `bounded_probe`'s match arms —
/// locks in the mapping so a refactor can't silently invert it.
/// What: awaits `bounded_probe` on an already-resolved `Ok(true)` future with
/// a generous deadline and `is_healthy = |v| v`.
/// Test: this test itself.
#[tokio::test]
async fn bounded_probe_ok_on_healthy_response() {
    use super::{DepState, bounded_probe};

    let (result, detail) = bounded_probe(
        async { Ok::<bool, &str>(true) },
        std::time::Duration::from_millis(50),
        classify_bool,
    )
    .await;

    assert_eq!(detail, None, "a healthy dep needs no detail");
    assert_eq!(
        result,
        DepState::Ok,
        "Ok(Ok(v)) with is_healthy(v)==true must be DepState::Ok"
    );
}

/// `bounded_probe` returns `DepState::Unreachable` when the future resolves
/// `Err(_)` within the deadline.
///
/// Why: a transport-level or API-level error (dep answered with a failure,
/// or couldn't be reached at all) must map to `Unreachable`, never `Timeout`
/// — `Timeout` is reserved exclusively for "did not respond within the
/// deadline".
/// What: awaits `bounded_probe` on an already-resolved `Err(())` future.
/// Test: this test itself.
#[tokio::test]
async fn bounded_probe_unreachable_on_error() {
    use super::{DepState, bounded_probe};

    let (result, detail) = bounded_probe(
        async { Err::<bool, &str>("connection refused") },
        std::time::Duration::from_millis(50),
        classify_bool,
    )
    .await;

    assert_eq!(
        result,
        DepState::Unreachable,
        "Ok(Err(_)) must be DepState::Unreachable"
    );
    assert_eq!(
        detail.as_deref(),
        Some("connection refused"),
        "the transport error text must reach the caller, not be dropped"
    );
}

/// `bounded_probe` returns `DepState::Unreachable` — NOT `DepState::Ok` — when
/// the future resolves `Ok(v)` within the deadline but `is_healthy(v)` is
/// `false` (#3658 coverage gap).
///
/// Why: this is the previously-untested third branch of `bounded_probe`'s
/// match: the dep answered (no transport error, no timeout) but reported
/// itself unhealthy — e.g. a degraded embedder. That must NOT be silently
/// treated as `Ok`, and must NOT be confused with `Timeout` (it definitely
/// answered). See also `health_unhealthy_search_response_reports_state_unreachable`
/// below for the same branch exercised through a real `SearchClient`.
/// What: awaits `bounded_probe` on an already-resolved `Ok(false)` future with
/// `is_healthy = |v| v` (so `is_healthy(false) == false`).
/// Test: this test itself.
#[tokio::test]
async fn bounded_probe_unreachable_on_unhealthy_response() {
    use super::{DepState, bounded_probe};

    let (result, _detail) = bounded_probe(
        async { Ok::<bool, &str>(false) },
        std::time::Duration::from_millis(50),
        classify_bool,
    )
    .await;

    assert_eq!(
        result,
        DepState::Unreachable,
        "Ok(Ok(v)) with is_healthy(v)==false must be DepState::Unreachable, not DepState::Ok"
    );
}

/// `bounded_probe` returns `DepState::Timeout` when the future never resolves
/// within the deadline.
///
/// Why: the core guarantee of #3658 at the unit level (the real-socket
/// integration test `health_stalled_dep_returns_timeout_state_within_bound`
/// covers the same guarantee end-to-end through a real `SearchClient`) — a
/// future that never completes must not hang `bounded_probe` itself.
/// What: awaits `bounded_probe` on `std::future::pending()` (a future that
/// never resolves) with a short deadline; asserts `DepState::Timeout`.
/// Test: this test itself.
#[tokio::test]
async fn bounded_probe_timeout_on_stalled_future() {
    use super::{DepState, bounded_probe};

    let (result, _detail) = bounded_probe(
        std::future::pending::<Result<bool, &str>>(),
        std::time::Duration::from_millis(20),
        classify_bool,
    )
    .await;

    assert_eq!(
        result,
        DepState::Timeout,
        "a future that never resolves must be DepState::Timeout"
    );
}

/// A dep that ANSWERS successfully but reports itself unhealthy (e.g. a
/// degraded/cold-starting embedder) must be `state:"unreachable"`, not
/// collapsed into `state:"timeout"` and not silently treated as healthy
/// (#3658 coverage gap: the `Ok(Ok(v))` + `is_healthy(v) == false` branch of
/// `bounded_probe`, exercised end-to-end through `handle_health` and a real
/// `SearchClient` this time, rather than the generic unit test above).
///
/// Why: a hard transport error and a stalled probe are not the only ways a
/// dep can be "not really up" — trusty-search can answer HTTP 200 while its
/// embedder is still loading/degraded. That must still be `reachable:false`,
/// and specifically `state:"unreachable"` (it definitely answered, just
/// unhealthily), never `state:"timeout"` (it never answered at all).
/// What: builds `AppState` with `UnhealthySearch` (health() returns
/// `Ok(HealthResponse{status:"ok", embedder:false})`, so `is_healthy()` is
/// `false`); calls `handle_health`; asserts `reachable:false` and
/// `state:"unreachable"`.
/// Test: this test itself.
#[tokio::test]
async fn health_unhealthy_search_response_reports_state_unreachable() {
    let state = AppState::new(
        crate::config::ReviewConfig::load(None),
        Arc::new(FakeLlm),
        Arc::new(UnhealthySearch),
        None,
    );
    let health = handle_health(&state).await;
    let body_bytes = serde_json::to_vec(&health).expect("serialize health");
    let body: serde_json::Value = serde_json::from_slice(&body_bytes).expect("valid JSON");

    assert_eq!(
        body["deps"]["trusty_search"]["reachable"], false,
        "a dep that answers but is unhealthy must still report reachable:false"
    );
    assert_eq!(
        body["deps"]["trusty_search"]["state"], "unreachable",
        "an unhealthy-but-answering dep must be state:unreachable, not state:timeout (#3658)"
    );
}

/// The exact issue #3693 scenario, exercised end-to-end through
/// `handle_health`: trusty-search reports `status: "degraded"` solely
/// because its file watcher was auto-disabled on a network mount
/// (`warm_boot_degraded: false`) — search itself is fully functional. Before
/// this fix `probe_deps` gated on `HealthResponse::is_healthy()`
/// (`status == "ok"`), so this reported `reachable: false` /
/// `status: "degraded"` and external callers (load balancers, MPM) would
/// treat a fully-serving instance as unhealthy.
///
/// Why: `handle_health` is one of three call sites (alongside the MCP
/// `review_health` tool and `console_metrics`) that must all use
/// `is_serving()` for this fix to actually resolve #3693 for external
/// callers, not just for `context_gate`'s own reachability check.
/// What: builds `AppState` with `DegradedButServingSearch`; calls
/// `handle_health`; asserts `reachable: true` and the top-level
/// `status: "ok"`.
/// Test: this test itself.
#[tokio::test]
async fn health_degraded_but_serving_stays_ok() {
    let state = AppState::new(
        crate::config::ReviewConfig::load(None),
        Arc::new(FakeLlm),
        Arc::new(DegradedButServingSearch),
        None,
    );
    let health = handle_health(&state).await;
    let body_bytes = serde_json::to_vec(&health).expect("serialize health");
    let body: serde_json::Value = serde_json::from_slice(&body_bytes).expect("valid JSON");

    assert_eq!(
        body["deps"]["trusty_search"]["reachable"], true,
        "a degraded-but-serving trusty-search (benign watcher-disable) must report reachable:true (#3693)"
    );
    assert_eq!(
        body["status"], "ok",
        "top-level status must stay ok when the only degradation is a benign watcher-disable (#3693)"
    );
}

// ── dep_probe_timeout() unit tests (#3658) ────────────────────────────────────

/// Returns 2 s when the env var is absent.
///
/// Why: verifies the documented default (short and decoupled from the
/// search/analyze clients' own 30 s / 5 s HTTP-transport timeouts).
/// What: calls `dep_probe_timeout()` with the env var unset.
/// Test: this test (serial to prevent env-var races with sibling tests).
#[test]
#[serial_test::serial]
fn dep_probe_timeout_default() {
    use super::dep_probe_timeout;
    // SAFETY: serial_test::serial ensures no other thread mutates env vars
    // concurrently in this process during this test.
    unsafe { std::env::remove_var("TRUSTY_REVIEW_DEP_PROBE_TIMEOUT_SECS") };
    assert_eq!(
        dep_probe_timeout(),
        std::time::Duration::from_secs(2),
        "default dep-probe timeout must be 2 s (#3658)"
    );
}

/// Returns the caller-supplied value when the env var is a valid non-zero u64.
///
/// Why: operators must be able to tune the dep-probe timeout without
/// recompiling (e.g. a slower network path than the 2 s default assumes).
/// What: sets `TRUSTY_REVIEW_DEP_PROBE_TIMEOUT_SECS=5` and checks the result.
/// Test: this test.
#[test]
#[serial_test::serial]
fn dep_probe_timeout_env_override() {
    use super::dep_probe_timeout;
    // SAFETY: serial_test::serial ensures no other thread mutates env vars
    // concurrently in this process during this test.
    unsafe { std::env::set_var("TRUSTY_REVIEW_DEP_PROBE_TIMEOUT_SECS", "5") };
    let t = dep_probe_timeout();
    unsafe { std::env::remove_var("TRUSTY_REVIEW_DEP_PROBE_TIMEOUT_SECS") };
    assert_eq!(
        t,
        std::time::Duration::from_secs(5),
        "env-var override must be honoured"
    );
}

/// Falls back to 2 s when the env var contains a non-numeric value.
///
/// Why: a mis-typed env var must not panic or hang every probe; fallback to
/// the safe default is the correct behaviour.
/// What: sets an invalid value and asserts the default is used.
/// Test: this test.
#[test]
#[serial_test::serial]
fn dep_probe_timeout_env_invalid_falls_back() {
    use super::dep_probe_timeout;
    // SAFETY: serial_test::serial ensures no other thread mutates env vars
    // concurrently in this process during this test.
    unsafe { std::env::set_var("TRUSTY_REVIEW_DEP_PROBE_TIMEOUT_SECS", "not-a-number") };
    let t = dep_probe_timeout();
    unsafe { std::env::remove_var("TRUSTY_REVIEW_DEP_PROBE_TIMEOUT_SECS") };
    assert_eq!(
        t,
        std::time::Duration::from_secs(2),
        "invalid env var must fall back to 2 s default"
    );
}

/// Falls back to 2 s when the env var is zero (prevents a zero timeout from
/// making every probe instantly report `timeout`).
///
/// Why: a zero timeout would make `/health` always report every dep as
/// timed-out, which is as unhelpful as the original unbounded hang.
/// What: sets `TRUSTY_REVIEW_DEP_PROBE_TIMEOUT_SECS=0` and asserts the default.
/// Test: this test.
#[test]
#[serial_test::serial]
fn dep_probe_timeout_env_zero_falls_back() {
    use super::dep_probe_timeout;
    // SAFETY: serial_test::serial ensures no other thread mutates env vars
    // concurrently in this process during this test.
    unsafe { std::env::set_var("TRUSTY_REVIEW_DEP_PROBE_TIMEOUT_SECS", "0") };
    let t = dep_probe_timeout();
    unsafe { std::env::remove_var("TRUSTY_REVIEW_DEP_PROBE_TIMEOUT_SECS") };
    assert_eq!(
        t,
        std::time::Duration::from_secs(2),
        "zero env var must fall back to 2 s default"
    );
}

// ── Per-invocation parity (#6290) ─────────────────────────────────────────────

/// REGRESSION (#6290): `trusty-review run --json` must return exactly what the
/// retired `review.run` method did, for the same diff.
///
/// Why: #5028 measured 782 of 782 reviews going through the daemon's `/review`
/// route. Retiring the daemon moves every one of those callers onto the CLI, and
/// if the CLI's JSON differs in one field the migration is a silent data-format
/// break — it surfaces as a missing key at the consumer, weeks later, not here.
/// `service::rpc`'s router serialised the handler's return value with no
/// envelope of its own, so parity means the CLI payload IS
/// `serde_json::to_value(&ReviewResult)`.
///
/// What: drives `handle_review` — the operation the route served — over a local
/// diff fixture with the fake LLM, then asserts `run_json_payload` over the
/// returned result equals the RPC-era serialisation, and that the fields a
/// caller keys off survived the move.
/// Test: this is the test.
#[tokio::test]
async fn run_json_matches_the_shape_the_rpc_method_produced() {
    let state = test_state();
    let req = ReviewRequest {
        local_diff_text: Some(
            "diff --git a/src/lib.rs b/src/lib.rs\n\
             --- a/src/lib.rs\n\
             +++ b/src/lib.rs\n\
             @@ -1,1 +1,2 @@\n\
             fn main() {}\n\
             +// a second line\n"
                .to_string(),
        ),
        ..Default::default()
    };

    let result = handle_review(&state, req)
        .await
        .expect("a local diff is a complete request");

    // What the JSON-RPC router put in `result` — `to_value` over the same value
    // the handler returned, which is all `RpcRouter` ever did with it.
    let rpc_result = serde_json::to_value(&result).expect("ReviewResult serialises");
    let cli_json = crate::run_output::run_json_payload(&result);

    assert_eq!(
        cli_json, rpc_result,
        "the per-invocation payload must be the retired review.run result, field for field"
    );
    for field in [
        "owner",
        "repo",
        "pr_number",
        "verdict",
        "findings",
        "findings_count",
        "review_body",
        "model",
        "dry_run",
        "status",
    ] {
        assert!(
            cli_json.get(field).is_some(),
            "`{field}` was in the daemon's answer and must still be here: {cli_json}"
        );
    }
}

/// REGRESSION (#6290, fail-open check): a review the pipeline could not complete
/// must be reported as a failure by the per-invocation exit rule.
///
/// Why: `abort_dry` records a provider or transport failure as `error: Some(..)`
/// and leaves `status` at `Completed`, so the pre-#6290 rule — which tested
/// `status.is_skipped()` alone — exited 0. With the daemon gone, that exit code
/// is what a CI gate reads, and a gate that passes on an outage is worse than no
/// gate.
/// What: takes a real `ReviewResult` off the handler, marks it the way
/// `abort_dry` marks an aborted run, and asserts the rule catches it — while the
/// same result with no error recorded passes.
/// Test: this is the test.
#[tokio::test]
async fn a_failed_run_is_not_an_empty_success() {
    let state = test_state();
    let req = ReviewRequest {
        local_diff_text: Some(
            "diff --git a/src/lib.rs b/src/lib.rs\n\
             --- a/src/lib.rs\n\
             +++ b/src/lib.rs\n\
             @@ -1,1 +1,2 @@\n\
             fn main() {}\n\
             +// a second line\n"
                .to_string(),
        ),
        ..Default::default()
    };
    let mut ok = handle_review(&state, req).await.expect("complete request");
    // The fixture's own outcome is not what is under test — the exit RULE is —
    // so the clean case is stated rather than assumed.
    ok.error = None;
    ok.status = crate::models::ReviewStatus::Completed;
    assert!(
        !crate::run_output::run_is_failure(&ok),
        "a completed review with no error must exit 0"
    );

    let mut aborted = ok;
    aborted.error = Some("bedrock: connection reset by peer".to_owned());
    assert!(
        crate::run_output::run_is_failure(&aborted),
        "a recorded pipeline error must exit non-zero even on a Completed status"
    );
    assert_eq!(
        crate::run_output::run_failure_reason(&aborted),
        "bedrock: connection reset by peer",
        "the reason must reach the operator, not be swallowed by a generic message"
    );
    assert_eq!(
        crate::run_output::run_json_payload(&aborted)
            .get("error")
            .and_then(serde_json::Value::as_str),
        Some("bedrock: connection reset by peer"),
        "the error must be IN the JSON, not only on stderr"
    );
}

// ── #8651: per-request index resolution ─────────────────────────────────────

use crate::integrations::search_client::IndexIdentity;
use crate::pipeline::pr_index::tests::{Registry, startup_config, two_repo_registry};

/// A state whose startup index is `"main"`, over a registry fake (`None`
/// models an unreadable registry), on the Hosted default `require_search`.
fn scoped_state(indexes: Option<Vec<IndexIdentity>>) -> AppState {
    AppState::new(
        startup_config(None),
        Arc::new(FakeLlm),
        Arc::new(Registry::new(indexes)),
        None,
    )
}

fn scoped_deps(state: &AppState) -> crate::pipeline::ReviewDeps {
    crate::pipeline::ReviewDeps {
        llm: Arc::clone(&state.llm),
        verifier: None,
        search: Arc::clone(&state.search),
        analyze: None,
        dedup: None,
    }
}

fn pr_source(owner: &str, repo: &str) -> crate::pipeline::DiffSource {
    crate::pipeline::DiffSource::Github {
        owner: owner.into(),
        repo: repo.into(),
        pr: 7,
        token: String::new(),
    }
}

/// Two repos, neither indexed as `"main"`, each review under their own index
/// through ONE daemon state; a local diff keeps the startup config (#8651).
#[tokio::test]
async fn review_handler_resolves_each_repo_to_its_own_index() {
    let state = scoped_state(Some(two_repo_registry()));
    for (owner, repo, want) in [
        (
            "acme-labs",
            "code-intelligence",
            "code-intelligence-9f1c2e3a",
        ),
        ("bobmatnyc", "trusty-tools", "trusty-tools-4e2cf878"),
    ] {
        let (config, _) = super::review_scope(&state, &pr_source(owner, repo), scoped_deps(&state))
            .await
            .unwrap_or_else(|e| panic!("{owner}/{repo}: {}", e.message));
        assert_eq!(config.search_index, want, "{owner}/{repo}");
    }
    let local = crate::pipeline::DiffSource::Stdin;
    let (config, _) = super::review_scope(&state, &local, scoped_deps(&state))
        .await
        .unwrap_or_else(|e| panic!("local: {}", e.message));
    assert_eq!(config.search_index, "main", "a local diff names no repo");
    assert_eq!(
        state.config.search_index, "main",
        "startup config untouched"
    );
}

/// Fail-open check: `handle_review` refuses a PR whose index cannot be
/// resolved — before any GitHub call — instead of reviewing against the
/// startup index: an unreadable registry under the Hosted default is an
/// internal error, an unindexed repo an invalid-params refusal naming it.
#[tokio::test]
async fn review_handler_refuses_an_unresolvable_index() {
    let req = |repo: &str| ReviewRequest {
        owner: Some("acme".into()),
        repo: Some(repo.into()),
        pr: Some(7),
        ..Default::default()
    };
    let err = handle_review(&scoped_state(None), req("widget"))
        .await
        .expect_err("an unreadable registry must not review on Hosted");
    assert_eq!(err.code, trusty_common::uds::server::CODE_INTERNAL_ERROR);
    assert!(err.message.contains("acme/widget"), "{}", err.message);

    let err = handle_review(&scoped_state(Some(two_repo_registry())), req("unindexed"))
        .await
        .expect_err("an unindexed repo must not fall back to \"main\"");
    assert_eq!(err.code, trusty_common::uds::server::CODE_INVALID_PARAMS);
    assert!(err.message.contains("acme/unindexed"), "{}", err.message);
}
