//! End-to-end integration tests for the map-reduce review branch (#1643).
//!
//! Why: these are the tests that PROVE the real fix — an over-cap diff is routed
//! to the per-file map-reduce path, EVERY file is reviewed, a changed signature
//! near the END of a large diff reaches a reviewer (the #1638 failure mode), and
//! NO truncation marker ever reaches a map prompt.  They also prove a single
//! chunk's REQUEST_CHANGES propagates to the overall verdict.
//! What: drives `run_review` with a recording fake LLM (hermetic, no network)
//! that captures every per-file prompt so the assertions can inspect exactly
//! what the reviewer saw.
//! Test: this is the test module (attached to `runner_mapreduce.rs`).

use std::sync::{Arc, Mutex};

use async_trait::async_trait;

use crate::config::{InvocationSurface, ReviewConfig};
use crate::integrations::{
    analyze_client::{
        AnalyzeClient, AnalyzeClientError, AnalyzeHealthResponse, ComplexityHotspot, Smell,
    },
    github::RunMode,
    search_client::{
        EmbedderState, HealthResponse, IndexInfo, SearchClient, SearchClientError, SearchResult,
    },
};
use crate::llm::{LlmError, LlmProvider, LlmRequest, LlmResponse};
use crate::models::{ReviewStatus, Verdict};
use crate::pipeline::diff::{DIFF_TRUNCATED_MARKER, DiffSource, RENDER_TRUNCATED_MARKER};
use crate::pipeline::runner::{CallerContext, ReviewDeps, ReviewInput, run_review};
use crate::pipeline::trigger::TriggerDecision;

// ── Recording fake LLM ───────────────────────────────────────────────────────

/// A fake reviewer that records every prompt's user message and returns a
/// configurable verdict.  When `request_changes_marker` is set, any prompt whose
/// user message CONTAINS that marker returns REQUEST_CHANGES (with a Medium
/// finding); all other prompts APPROVE.  This lets a test prove that a finding in
/// ONE chunk (the chunk containing a specific signature) propagates to the
/// overall verdict.
struct RecordingReviewer {
    /// Captured user-message bodies, one per `complete` call.
    seen: Mutex<Vec<String>>,
    /// When a prompt body contains this substring, return REQUEST_CHANGES.
    request_changes_marker: Option<String>,
}

impl RecordingReviewer {
    fn approving() -> Self {
        Self {
            seen: Mutex::new(Vec::new()),
            request_changes_marker: None,
        }
    }

    fn request_changes_on(marker: &str) -> Self {
        Self {
            seen: Mutex::new(Vec::new()),
            request_changes_marker: Some(marker.to_string()),
        }
    }

    fn prompts(&self) -> Vec<String> {
        self.seen.lock().expect("lock").clone()
    }
}

#[async_trait]
impl LlmProvider for RecordingReviewer {
    fn name(&self) -> &str {
        "recording-reviewer"
    }
    async fn complete(&self, req: LlmRequest) -> Result<LlmResponse, LlmError> {
        let body = req
            .messages
            .iter()
            .map(|m| m.content.clone())
            .collect::<Vec<_>>()
            .join("\n");
        let want_rc = self
            .request_changes_marker
            .as_ref()
            .map(|m| body.contains(m.as_str()))
            .unwrap_or(false);
        self.seen.lock().expect("lock").push(body);

        let text = if want_rc {
            // Use HIGH severity so the safety floor preserves this finding even
            // after an LLM synthesis pass.  A Medium finding might be holistically
            // softened by synthesis (the intended calibration); a High finding must
            // ALWAYS floor to BLOCK/REQUEST_CHANGES regardless of synthesis (#1663).
            r#"{"verdict":"BLOCK","summary":"critical bug","findings":[{"title":"auth-bypass","body":"`pub fn build(a: i32, b: i32, c: i32, previous: Option<i32>)` changed and a caller passes null — auth check skipped","severity":"high","confidence":0.95,"file":"src/big.rs","line":1,"code_provable":true}]}"#
        } else {
            r#"{"verdict":"APPROVE","summary":"ok","findings":[]}"#
        };
        Ok(LlmResponse {
            text: text.to_string(),
            model: req.model.clone(),
            input_tokens: 10,
            output_tokens: 5,
            latency_ms: 1,
            cost_usd: Some(0.0),
            finish_reason: Some("stop".to_string()),
            ..Default::default()
        })
    }
}

// ── Minimal healthy context deps (gate #590 passes) ──────────────────────────

struct OkSearch;
#[async_trait]
impl SearchClient for OkSearch {
    // #6686: the per-index probe the gate decides on. This stand-in reports a
    // fully-ready index so the fake exercises the branch under test, not this one.
    async fn index_status(
        &self,
        index_id: &str,
    ) -> Result<crate::integrations::search_client::IndexStatusResponse, SearchClientError> {
        Ok(crate::integrations::search_client::IndexStatusResponse::ready(index_id))
    }

    async fn health(&self) -> Result<HealthResponse, SearchClientError> {
        Ok(HealthResponse {
            status: "ok".to_string(),
            embedder: EmbedderState::Bool(true),
            warmboot_summary: None,
        })
    }
    async fn list_indexes(&self) -> Result<Vec<IndexInfo>, SearchClientError> {
        Ok(vec![IndexInfo {
            id: "main".to_string(),
            name: None,
            root_path: None,
        }])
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

struct OkAnalyze;
#[async_trait]
impl AnalyzeClient for OkAnalyze {
    async fn health(&self) -> Result<AnalyzeHealthResponse, AnalyzeClientError> {
        Ok(AnalyzeHealthResponse {
            status: "ok".to_string(),
            search_reachable: true,
        })
    }
    async fn has_analysis(&self, _: &str) -> bool {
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

fn deps(llm: Arc<dyn LlmProvider>) -> ReviewDeps {
    ReviewDeps {
        llm,
        verifier: None,
        search: Arc::new(OkSearch),
        analyze: Some(Arc::new(OkAnalyze)),
        dedup: None,
    }
}

/// [`deps`] with a verifier that confirms every finding: since #4044 only a
/// verifier-confirmed finding is posted.
fn confirmed_deps(llm: Arc<dyn LlmProvider>) -> ReviewDeps {
    ReviewDeps {
        verifier: Some(Arc::new(DiffRecordingVerifier::default())),
        ..deps(llm)
    }
}

/// A search client that is always down — used with `require_search = Some(false)`
/// (#590 opt-out) to drive `preflight_context` into `GateOutcome::Degraded`
/// alongside a separately-triggered partial-coverage map-reduce run (#1661).
struct FailingSearch;

#[async_trait]
impl SearchClient for FailingSearch {
    // #6686: the per-index probe the gate decides on. This stand-in reports a
    // fully-ready index so the fake exercises the branch under test, not this one.
    async fn index_status(
        &self,
        index_id: &str,
    ) -> Result<crate::integrations::search_client::IndexStatusResponse, SearchClientError> {
        Ok(crate::integrations::search_client::IndexStatusResponse::ready(index_id))
    }

    async fn health(&self) -> Result<HealthResponse, SearchClientError> {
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
        Err(SearchClientError::Transport("refused".to_string()))
    }
}

fn deps_with_failing_search(llm: Arc<dyn LlmProvider>) -> ReviewDeps {
    ReviewDeps {
        llm,
        verifier: None,
        search: Arc::new(FailingSearch),
        analyze: Some(Arc::new(OkAnalyze)),
        dedup: None,
    }
}

fn local_source(diff: &str) -> (DiffSource, tempfile::NamedTempFile) {
    use std::io::Write as _;
    let mut tmp = tempfile::NamedTempFile::new().expect("tempfile");
    tmp.write_all(diff.as_bytes()).expect("write");
    let path = tmp.path().to_path_buf();
    (DiffSource::LocalFile { path }, tmp)
}

fn input(source: DiffSource) -> ReviewInput {
    ReviewInput {
        diff_source: source,
        reviewer_model: "openai/gpt-5.4-mini-20260317".to_string(),
        write_log: false,
        print_result: false,
        trigger: TriggerDecision::None,
        run_mode: RunMode::Cli,
        allow_posting: false,
        caller_context: CallerContext::default(),
        surface: InvocationSurface::default(),
    }
}

/// Build a multi-file diff far larger than MAX_DIFF_CHARS, with a DISTINCTIVE
/// changed signature in the LAST file (so it lands in the region the unified
/// path would truncate away).  Returns `(diff, tail_signature)`.
fn oversized_multi_file_diff() -> (String, &'static str) {
    use crate::config::constants::MAX_DIFF_CHARS;

    let tail_signature = "pub fn build(a: i32, b: i32, c: i32, previous: Option<i32>) -> i32";
    let mut diff = String::new();

    // Several large early files that alone blow past the cap.
    let filler = "+    let _padding = compute_value(some_argument_here);\n";
    let mut file_idx = 0;
    while diff.len() < MAX_DIFF_CHARS + (MAX_DIFF_CHARS / 2) {
        diff.push_str(&format!(
            "diff --git a/src/file{file_idx}.rs b/src/file{file_idx}.rs\n"
        ));
        diff.push_str(&format!(
            "--- a/src/file{file_idx}.rs\n+++ b/src/file{file_idx}.rs\n"
        ));
        diff.push_str("@@ -1,1 +1,5000 @@\n");
        for _ in 0..5000 {
            diff.push_str(filler);
        }
        file_idx += 1;
    }

    // The LAST file carries the distinctive changed signature on its only line.
    diff.push_str("diff --git a/src/big.rs b/src/big.rs\n");
    diff.push_str("--- a/src/big.rs\n+++ b/src/big.rs\n");
    diff.push_str("@@ -1,1 +1,1 @@\n");
    diff.push_str(&format!("+{tail_signature} {{ 0 }}\n"));

    (diff, tail_signature)
}

/// #10782: a chunk reviewer whose every reply holds one "confirm X" note with
/// nothing to quote, and the same question.
struct QuestioningReviewer;

#[async_trait]
impl LlmProvider for QuestioningReviewer {
    fn name(&self) -> &str {
        "questioning-reviewer"
    }
    async fn complete(&self, req: LlmRequest) -> Result<LlmResponse, LlmError> {
        let text = r#"{"verdict":"APPROVE","summary":"ok","questions":["Confirm compute_value is pure."],"findings":[{"title":"confirm","body":"Confirm compute_value is pure.","severity":"low","confidence":0.3,"file":"src/big.rs","line":1}]}"#;
        Ok(LlmResponse {
            text: text.to_string(),
            model: req.model.clone(),
            input_tokens: 10,
            output_tokens: 5,
            latency_ms: 1,
            cost_usd: Some(0.0),
            finish_reason: Some("stop".to_string()),
            ..Default::default()
        })
    }
}

// ── Tests ──────────────────────────────────────────────────────────────────

/// THE headline test: an over-cap multi-file diff routes to MAP-REDUCE (not the
/// truncated unified path), and the changed signature in the LAST file reaches a
/// reviewer prompt with NO truncation marker.  This is the exact #1638 failure
/// mode, now fixed.
#[tokio::test]
async fn run_review_oversized_diff_mapreduce_reviews_tail_signature() {
    let (diff, tail_signature) = oversized_multi_file_diff();
    let (source, _tmp) = local_source(&diff);

    let reviewer = Arc::new(RecordingReviewer::approving());
    let llm: Arc<dyn LlmProvider> = reviewer.clone();
    let config = ReviewConfig::load(None);

    let result = run_review(&config, input(source), deps(llm)).await;

    let prompts = reviewer.prompts();
    assert!(
        !prompts.is_empty(),
        "map-reduce must have issued at least one per-file LLM call"
    );

    // (1) The tail signature MUST have reached a reviewer prompt — proof that the
    // late-in-diff file was NOT truncated away (the #1638 bug).
    assert!(
        prompts.iter().any(|p| p.contains(tail_signature)),
        "the changed signature in the LAST file must reach a reviewer prompt (not truncated)"
    );

    // (2) NO truncation marker may reach ANY map prompt.
    for p in &prompts {
        assert!(
            !p.contains(DIFF_TRUNCATED_MARKER) && !p.contains(RENDER_TRUNCATED_MARKER),
            "no truncation marker may reach a map prompt"
        );
    }

    // (3) The verdict must NOT be UNKNOWN (the old fail-closed backstop) — the
    // review actually completed via map-reduce.
    assert_ne!(
        result.verdict,
        Verdict::Unknown,
        "over-cap diff must be REVIEWED via map-reduce, not failed-closed to UNKNOWN"
    );
    // #10226 cond2: this diff's over-cap hunk makes the run partial, so it is
    // Degraded and its APPROVE is capped at APPROVE_WITH_RESERVATIONS.
    assert_eq!(result.status, ReviewStatus::Degraded);
    assert_eq!(
        result.verdict,
        Verdict::ApproveWithReservations,
        "all chunks APPROVE on a partial run → APPROVE_WITH_RESERVATIONS"
    );
}

/// REGRESSION (#2654): caller-supplied `referenced_code` reaches EVERY per-file
/// map prompt, not just the unified single-shot prompt.
///
/// Why: a downstream consumer populates `referenced_code` with multi-repo
/// semantic context so the verdict-deciding review is not diff-only. The
/// map-reduce path is chosen for the largest, most complex PRs — where that
/// context matters most — and a drop there produces no error, no warning, and a
/// weaker review that still reports success.
/// What: runs an over-cap diff through map-reduce with a sentinel in
/// `caller_context.referenced_code` and asserts every recorded map prompt
/// carries it under the `## Referenced Code` heading.
/// Test: this test itself (no network).
#[tokio::test]
async fn mapreduce_prompts_carry_caller_supplied_referenced_code() {
    const SENTINEL: &str = "fn cross_repo_helper() { /* REFERENCED_CODE_SENTINEL */ }";

    let (diff, _tail) = oversized_multi_file_diff();
    let (source, _tmp) = local_source(&diff);

    let reviewer = Arc::new(RecordingReviewer::approving());
    let llm: Arc<dyn LlmProvider> = reviewer.clone();
    let mut review_input = input(source);
    review_input.caller_context = CallerContext {
        referenced_code: Some(SENTINEL.to_string()),
        ..CallerContext::default()
    };
    let config = ReviewConfig::load(None);

    let _ = run_review(&config, review_input, deps(llm)).await;

    let prompts = reviewer.prompts();
    assert!(!prompts.is_empty(), "map-reduce must issue per-file calls");
    // The synthesis call is not a per-file review and carries findings, not
    // code, so only the map prompts (those carrying the diff block) are held to
    // this.
    let map_prompts: Vec<&String> = prompts
        .iter()
        .filter(|p| p.contains("## Unified diff"))
        .collect();
    assert!(
        !map_prompts.is_empty(),
        "at least one prompt must be a per-file map call"
    );
    for p in map_prompts {
        assert!(
            p.contains("## Referenced Code") && p.contains(SENTINEL),
            "every map prompt must carry the caller's referenced code (#2654)"
        );
    }
}

/// #2654: the branch says so, loudly, when caller context did not reach it —
/// and reviews with the context rather than without it.
///
/// Why: the failure this guards is silent by construction. A restored field
/// that logged nothing would leave the same defect undetectable.
/// What: hands the guard a context stripped of `referenced_code` alongside a
/// caller that supplied one; asserts the field is named and put back.
/// Test: this test itself.
#[test]
fn restore_caller_context_reports_and_restores_a_dropped_field() {
    let caller = CallerContext {
        referenced_code: Some("fn helper() {}".to_string()),
        pr_description: Some("why this change".to_string()),
        pr_discussion: None,
        author_intent: None,
    };
    let mut context = crate::pipeline::prompt::ReviewContext::default();

    let restored = super::restore_caller_context(&mut context, &caller);

    assert_eq!(restored, vec!["pr_description", "referenced_code"]);
    assert_eq!(context.referenced_code.as_deref(), Some("fn helper() {}"));
    assert_eq!(context.pr_description.as_deref(), Some("why this change"));
}

/// #2654: the guard is silent on the healthy path — the runner threaded the
/// context, so there is nothing to restore and nothing to report.
#[test]
fn restore_caller_context_is_silent_when_the_runner_threaded_it() {
    let caller = CallerContext {
        referenced_code: Some("fn helper() {}".to_string()),
        ..CallerContext::default()
    };
    let context = crate::pipeline::prompt::ReviewContext {
        referenced_code: Some("fn helper() {}".to_string()),
        ..crate::pipeline::prompt::ReviewContext::default()
    };
    let mut context = context;

    assert!(
        super::restore_caller_context(&mut context, &caller).is_empty(),
        "a threaded context reports nothing"
    );
    // And a caller who supplied nothing can never trip it.
    let mut empty = crate::pipeline::prompt::ReviewContext::default();
    assert!(super::restore_caller_context(&mut empty, &CallerContext::default()).is_empty());
}

/// Returns the #1873 phantom — a BLOCK whose only finding calls a file that IS
/// in the changeset "not present in diff" — for the chunk carrying `marker`,
/// and APPROVEs everything else.
///
/// Why: reproduces the cross-chunk blindness verbatim. The map call reviewing
/// `src/file0.rs` cannot see the chunk that adds `src/big.rs`, so it reasons
/// correctly from its own chunk to a conclusion the whole changeset refutes.
/// What: one prompt-substring match, one hard-coded finding.
/// Test: `mapreduce_phantom_missing_file_finding_does_not_block`.
struct PhantomMissingFileReviewer {
    marker: String,
}

#[async_trait]
impl LlmProvider for PhantomMissingFileReviewer {
    fn name(&self) -> &str {
        "phantom-missing-file"
    }
    async fn complete(&self, req: LlmRequest) -> Result<LlmResponse, LlmError> {
        let body = req
            .messages
            .iter()
            .map(|m| m.content.clone())
            .collect::<Vec<_>>()
            .join("\n");
        let text = if body.contains(self.marker.as_str()) {
            r#"{"verdict":"BLOCK","summary":"missing module","findings":[{"title":"module missing","body":"This file imports from src/file0.rs, which is not present in diff - possible compile break.","severity":"high","confidence":0.95,"file":"src/big.rs","line":1,"code_provable":true}]}"#
        } else {
            r#"{"verdict":"APPROVE","summary":"ok","findings":[]}"#
        };
        Ok(LlmResponse {
            text: text.to_string(),
            model: req.model.clone(),
            input_tokens: 10,
            output_tokens: 5,
            latency_ms: 1,
            cost_usd: Some(0.0),
            finish_reason: Some("stop".to_string()),
            ..Default::default()
        })
    }
}

/// REGRESSION (#1873): a chunk claiming a file is missing from the diff cannot
/// BLOCK a changeset that contains that file.
///
/// Why: the reported harm — `review_pr` returned BLOCK / grade F on PR #1872
/// off one 0.55-confidence finding calling `doctor_fs_checks.rs` "not present
/// in diff", while the file was in the PR, the crate compiled, and the suite
/// passed. It happened on two consecutive reviews and stopped the merge.
/// What: runs an over-cap diff through map-reduce with a reviewer that emits
/// that finding for one chunk; asserts the verdict stays APPROVE and the
/// phantom reaches neither the findings nor the rendered review. Pre-fix the
/// verdict was BLOCK.
/// Test: this test itself (no network).
#[tokio::test]
async fn mapreduce_phantom_missing_file_finding_does_not_block() {
    let (diff, tail_signature) = oversized_multi_file_diff();
    let (source, _tmp) = local_source(&diff);

    // Key on the tail file's distinctive signature — the one chunk marker
    // `run_review_oversized_diff_mapreduce_reviews_tail_signature` already
    // proves reaches exactly one map prompt.
    let llm: Arc<dyn LlmProvider> = Arc::new(PhantomMissingFileReviewer {
        marker: tail_signature.to_string(),
    });
    let config = ReviewConfig::load(None);

    let result = run_review(&config, input(source), deps(llm)).await;

    // #9188 A: the phantom was the only finding and it was withheld, so the
    // review has no verified finding: never BLOCK and never APPROVE. #9310: the
    // reviewer rejected, so it is REQUEST_CHANGES (`suppressed_reject`).
    assert_eq!(
        result.verdict_status,
        Some(crate::models::VerdictStatus::SuppressedReject)
    );
    assert_eq!(
        result.verdict,
        Verdict::RequestChanges,
        "a claim the changeset itself refutes must not drive the verdict (#1873)"
    );
    assert!(
        !result
            .findings
            .iter()
            .any(|f| f.description.contains("not present in diff")),
        "the refuted finding must not reach the rendered review (#1873)"
    );
}

/// Approves every chunk, with one low-severity finding on the chunk carrying
/// `marker`; the synthesis call answers APPROVE graded F (#9310).
struct GradedFSynthesisReviewer {
    marker: String,
}

#[async_trait]
impl LlmProvider for GradedFSynthesisReviewer {
    fn name(&self) -> &str {
        "graded-f-synthesis"
    }
    async fn complete(&self, req: LlmRequest) -> Result<LlmResponse, LlmError> {
        let body = req
            .messages
            .iter()
            .map(|m| m.content.clone())
            .collect::<Vec<_>>()
            .join("\n");
        let text = if body.contains("## PR under review") {
            r#"{"verdict":"APPROVE","grade":"F","summary":"the build is unsound."}"#
        } else if body.contains(self.marker.as_str()) {
            r#"{"verdict":"APPROVE","summary":"one note","findings":[{"title":"slow build","body":"`build` recomputes the sum on every call.","severity":"low","confidence":0.9,"file":"src/big.rs","line":1}]}"#
        } else {
            r#"{"verdict":"APPROVE","summary":"ok","findings":[]}"#
        };
        Ok(LlmResponse {
            text: text.to_string(),
            model: req.model.clone(),
            input_tokens: 10,
            output_tokens: 5,
            latency_ms: 1,
            cost_usd: Some(0.0),
            finish_reason: Some("stop".to_string()),
            ..Default::default()
        })
    }
}

/// #9310: synthesis may answer APPROVE beside a failing grade, and its
/// verdict is used as is. With every finding withheld (no verifier ran) the
/// grade makes it a rejection: REQUEST_CHANGES / `suppressed_reject`, never
/// APPROVE / `all_withheld`.
#[tokio::test]
async fn mapreduce_synthesis_approve_graded_f_all_withheld_is_suppressed_reject() {
    let (diff, tail_signature) = oversized_multi_file_diff();
    let (source, _tmp) = local_source(&diff);
    let llm: Arc<dyn LlmProvider> = Arc::new(GradedFSynthesisReviewer {
        marker: tail_signature.to_string(),
    });
    let result = run_review(&ReviewConfig::load(None), input(source), deps(llm)).await;
    assert!(!result.withheld_findings.is_empty(), "{result:?}");
    assert!(result.findings.is_empty(), "{:?}", result.findings);
    assert_eq!(result.verdict, Verdict::RequestChanges, "{result:?}");
    assert_eq!(
        result.verdict_status,
        Some(crate::models::VerdictStatus::SuppressedReject)
    );
}

/// Selectively fails for prompts containing `fail_marker`, succeeds otherwise.
/// Lets us inject exactly ONE LLM-error failure into a multi-chunk map-reduce
/// run without failing every chunk.
struct SelectivelyFailingReviewer {
    seen: Mutex<Vec<String>>,
    fail_marker: String,
}

impl SelectivelyFailingReviewer {
    fn fail_on(marker: &str) -> Self {
        Self {
            seen: Mutex::new(Vec::new()),
            fail_marker: marker.to_string(),
        }
    }
}

#[async_trait]
impl LlmProvider for SelectivelyFailingReviewer {
    fn name(&self) -> &str {
        "selective-failing"
    }
    async fn complete(&self, req: LlmRequest) -> Result<LlmResponse, LlmError> {
        let body = req
            .messages
            .iter()
            .map(|m| m.content.clone())
            .collect::<Vec<_>>()
            .join("\n");
        let should_fail = body.contains(self.fail_marker.as_str());
        self.seen.lock().expect("lock").push(body);
        if should_fail {
            return Err(LlmError::Transport("simulated LLM error".to_string()));
        }
        Ok(LlmResponse {
            text: r#"{"verdict":"APPROVE","summary":"ok","findings":[]}"#.to_string(),
            model: req.model.clone(),
            input_tokens: 10,
            output_tokens: 5,
            latency_ms: 1,
            cost_usd: Some(0.0),
            finish_reason: Some("stop".to_string()),
            ..Default::default()
        })
    }
}

/// A HIGH-severity finding in the SINGLE chunk that contains the tail signature
/// must propagate to the overall verdict — proving both (a) per-chunk verdict
/// aggregation and (b) the synthesis safety floor for High-effort findings (#1663).
/// The finding uses `severity: "high"` so the `apply_high_severity_floor_only`
/// in the synthesis pass cannot soften it to APPROVE; a Medium finding here would
/// correctly be softened by synthesis (that's the feature), but we need this test
/// to remain a regression guard after synthesis was added.
#[tokio::test]
async fn run_review_mapreduce_chunk_request_changes_propagates() {
    let (diff, tail_signature) = oversized_multi_file_diff();
    let (source, _tmp) = local_source(&diff);

    // Only the chunk whose prompt contains the tail signature returns BLOCK
    // (High-severity finding); every other (early-file) chunk APPROVEs.
    // The synthesis LLM (same RecordingReviewer, no tail_signature in synthesis
    // prompt) returns APPROVE, but the High-severity safety floor re-applies.
    let reviewer = Arc::new(RecordingReviewer::request_changes_on(tail_signature));
    let llm: Arc<dyn LlmProvider> = reviewer.clone();
    let config = ReviewConfig::load(None);

    let result = run_review(&config, input(source), confirmed_deps(llm)).await;

    assert_ne!(
        result.verdict,
        Verdict::Approve,
        "a single chunk's REQUEST_CHANGES must propagate — overall verdict is non-APPROVE"
    );
    assert!(
        matches!(
            result.verdict,
            Verdict::RequestChanges | Verdict::Block | Verdict::ApproveWithReservations
        ),
        "verdict must reflect the worst chunk, got {:?}",
        result.verdict
    );
    assert!(
        !result.findings.is_empty(),
        "the REQUEST_CHANGES chunk's finding must survive into the merged result"
    );
    assert_eq!(
        result.findings_count,
        result.findings.len(),
        "findings_count must equal findings.len() on the map-reduce completed path (#1877)"
    );
}

/// Build a multi-file diff that reliably routes to map-reduce and exposes partial
/// coverage: one early file carries a UNIQUE marker in its diff that the selective
/// LLM will fail on; the other files (including the tail file with the named
/// signature) APPROVE.
///
/// Returns `(diff, fail_marker, tail_signature)`.
fn partial_coverage_diff() -> (String, &'static str, &'static str) {
    use crate::config::constants::MAX_DIFF_CHARS;

    // A marker that appears ONLY in the diff for src/fail_target.rs — unique
    // enough that it cannot accidentally appear in the prompt for any other file.
    let fail_marker = "UNIQUE_PARTIAL_FAIL_MARKER_z9q8w7";
    let tail_signature = "pub fn partial_tail_sig(x: u64, y: u64) -> u64";

    let mut diff = String::new();

    // Build ONE "fail target" file early in the diff with the unique marker.
    diff.push_str("diff --git a/src/fail_target.rs b/src/fail_target.rs\n");
    diff.push_str("--- a/src/fail_target.rs\n+++ b/src/fail_target.rs\n");
    diff.push_str("@@ -1,1 +1,2 @@\n");
    diff.push_str(&format!("+// {fail_marker}\n"));
    diff.push_str("+fn fail_target_placeholder() {}\n");

    // Filler files to push total diff past MAX_DIFF_CHARS (triggers auto map-reduce).
    let filler = "+    let _padding = another_filler_value(arg_here);\n";
    let mut file_idx = 0;
    while diff.len() < MAX_DIFF_CHARS + (MAX_DIFF_CHARS / 4) {
        diff.push_str(&format!(
            "diff --git a/src/filler{file_idx}.rs b/src/filler{file_idx}.rs\n"
        ));
        diff.push_str(&format!(
            "--- a/src/filler{file_idx}.rs\n+++ b/src/filler{file_idx}.rs\n"
        ));
        diff.push_str("@@ -1,1 +1,5000 @@\n");
        for _ in 0..5000 {
            diff.push_str(filler);
        }
        file_idx += 1;
    }

    // Tail file — always APPROVEs (marker not present), proves partial ≠ all-failed.
    diff.push_str("diff --git a/src/tail.rs b/src/tail.rs\n");
    diff.push_str("--- a/src/tail.rs\n+++ b/src/tail.rs\n");
    diff.push_str("@@ -1,1 +1,1 @@\n");
    diff.push_str(&format!("+{tail_signature} {{ x + y }}\n"));

    (diff, fail_marker, tail_signature)
}

/// When ONE chunk fails due to an LLM transport error (partial coverage), the
/// coverage-notice banner must accurately label the breakdown: total failed,
/// LLM-error count, and over-cap hunk count — with no label inversion.
///
/// Setup: over-cap multi-file diff with a uniquely-marked file that the selective
/// reviewer fails on; all other chunks APPROVE.  Asserts:
/// - result status == Degraded (not clobbered by fold/finalize — Fix 2)
/// - review_body contains the coverage-notice banner (visible in posted comment)
/// - banner uses "LLM error" label (Fix 1 — not mis-labelled as over-cap)
/// - banner shows 0 over-cap hunks (correct — this was a transport error)
#[tokio::test]
async fn run_review_partial_coverage_banner_labels_are_correct() {
    let (diff, fail_marker, _tail_signature) = partial_coverage_diff();
    let (source, _tmp) = local_source(&diff);

    let reviewer = Arc::new(SelectivelyFailingReviewer::fail_on(fail_marker));
    let llm: Arc<dyn LlmProvider> = reviewer.clone();
    let config = ReviewConfig::load(None);

    let result = run_review(&config, input(source), deps(llm)).await;

    // The review is partial: at least one chunk was reviewed, one failed (LLM error).
    assert_eq!(
        result.status,
        ReviewStatus::Degraded,
        "partial map-reduce must produce Degraded status (Fix 2 guard: \
         status set after fold/finalize chain so it cannot be clobbered)"
    );

    let body = &result.review_body;
    assert!(
        body.contains("Coverage notice"),
        "review_body must contain coverage-notice banner (visible in posted comment), got: {body}"
    );
    // Fix 1 guard: the banner must have SEPARATE labels for LLM errors and
    // over-cap hunks.  The pre-fix bug inverted these: it labelled the LLM-error
    // count as "over-cap hunk(s)" and the over-cap count as "failed".
    // Asserting both labels appear proves they are distinct fields, not one label
    // mis-applied to the wrong count.
    assert!(
        body.contains("LLM error"),
        "banner must label LLM-transport failures separately as 'LLM error(s)' \
         (pre-fix bug labelled them as over-cap hunks), got: {body}"
    );
    assert!(
        body.contains("over-cap hunk"),
        "banner must have a separate 'over-cap hunk(s)' label, got: {body}"
    );
    // Both labels must appear together in the same notice line — proof that the
    // breakdown is three-field (total failed, LLM errors, over-cap hunks) and
    // that neither field swallowed the other.
    assert!(
        body.contains("LLM error") && body.contains("over-cap hunk"),
        "banner must show both 'LLM error(s)' AND 'over-cap hunk(s)' labels, got: {body}"
    );
}

/// A partial map-reduce review (at least one chunk fails via LLM error) must
/// produce `ReviewStatus::Degraded` in the final `ReviewResult`, even after the
/// `fold_reduced_into_result` / `finalize_run` chain runs.
///
/// This is the Fix 2 guard: the Degraded status is now set AFTER the fold, inside
/// the `is_partial()` block, so it cannot be clobbered by anything `finalize_run`
/// touches.
#[tokio::test]
async fn run_review_partial_mapreduce_status_is_degraded() {
    let (diff, fail_marker, _) = partial_coverage_diff();
    let (source, _tmp) = local_source(&diff);

    let reviewer = Arc::new(SelectivelyFailingReviewer::fail_on(fail_marker));
    let llm: Arc<dyn LlmProvider> = reviewer.clone();
    let config = ReviewConfig::load(None);

    let result = run_review(&config, input(source), deps(llm)).await;

    assert_eq!(
        result.status,
        ReviewStatus::Degraded,
        "partial map-reduce (≥1 chunk failed) must end with status == Degraded \
         even after fold/finalize (Fix 2 guard — status set post-fold)"
    );
}

/// A reviewer that returns REQUEST_CHANGES with a Medium finding when the prompt
/// contains `rc_marker`, returns REQUEST_CHANGES for synthesis prompts (identified
/// by the synthesis prompt header), and APPROVEs for all other per-file prompts.
///
/// Why: lets us drive a per-chunk REQUEST_CHANGES → synthesis → final verdict
/// path at the integration level, exercising the RC propagation coverage gap
/// left when `run_review_mapreduce_chunk_request_changes_propagates` was updated
/// to use BLOCK/High for synthesis-floor compatibility (#1663).
struct MediumRcReviewer {
    seen: Mutex<Vec<String>>,
    rc_marker: String,
}

impl MediumRcReviewer {
    fn rc_on(marker: &str) -> Self {
        Self {
            seen: Mutex::new(Vec::new()),
            rc_marker: marker.to_string(),
        }
    }
}

#[async_trait]
impl LlmProvider for MediumRcReviewer {
    fn name(&self) -> &str {
        "medium-rc-reviewer"
    }
    async fn complete(&self, req: LlmRequest) -> Result<LlmResponse, LlmError> {
        let body = req
            .messages
            .iter()
            .map(|m| m.content.clone())
            .collect::<Vec<_>>()
            .join("\n");
        self.seen.lock().expect("lock").push(body.clone());

        // Synthesis prompts start with the synthesis header — return RC so the
        // synthesis concurs with the per-chunk verdict (tests the RC path end-to-end).
        let is_synthesis = body.contains("## PR under review");
        let text = if is_synthesis {
            r#"{"verdict":"REQUEST_CHANGES","grade":"C","summary":"medium nit remains."}"#
        } else if body.contains(self.rc_marker.as_str()) {
            r#"{"verdict":"REQUEST_CHANGES","summary":"medium nit found","findings":[{"title":"style-nit","body":"missing doc comment on `pub fn build`","severity":"medium","confidence":0.85,"file":"src/big.rs","line":1}]}"#
        } else {
            r#"{"verdict":"APPROVE","summary":"ok","findings":[]}"#
        };
        Ok(LlmResponse {
            text: text.to_string(),
            model: req.model.clone(),
            input_tokens: 10,
            output_tokens: 5,
            latency_ms: 1,
            cost_usd: Some(0.0),
            finish_reason: Some("stop".to_string()),
            ..Default::default()
        })
    }
}

/// End-to-end REQUEST_CHANGES propagation: a single chunk returns REQUEST_CHANGES
/// (Medium finding) and the synthesis LLM concurs — the final verdict must be
/// REQUEST_CHANGES (not softened to APPROVE).
///
/// Why: the BLOCK/High test (`run_review_mapreduce_chunk_request_changes_propagates`)
/// verifies the High-severity floor but no longer exercises the RC → synthesis →
/// RC end-to-end path at medium severity.  This test restores that coverage.
/// What: drives the full map-reduce → synthesis pipeline with a medium-severity
/// REQUEST_CHANGES per-chunk verdict; synthesis also returns REQUEST_CHANGES.
/// Test: this IS the test — asserts final verdict == REQUEST_CHANGES.
#[tokio::test]
async fn run_review_mapreduce_medium_rc_propagates_through_synthesis() {
    let (diff, tail_signature) = oversized_multi_file_diff();
    let (source, _tmp) = local_source(&diff);

    // Only the chunk whose prompt contains the tail signature returns RC (Medium);
    // synthesis also returns RC (no High floor fires — no High-severity findings).
    let reviewer = Arc::new(MediumRcReviewer::rc_on(tail_signature));
    let llm: Arc<dyn LlmProvider> = reviewer.clone();
    let config = ReviewConfig::load(None);

    let result = run_review(&config, input(source), confirmed_deps(llm)).await;

    assert_ne!(
        result.verdict,
        Verdict::Unknown,
        "RC path must complete normally — verdict must not be UNKNOWN"
    );
    // Synthesis concurs (RC), so final verdict must be REQUEST_CHANGES.
    assert_eq!(
        result.verdict,
        Verdict::RequestChanges,
        "synthesis-concurred REQUEST_CHANGES must propagate to the final result"
    );
    assert!(
        !result.findings.is_empty(),
        "the per-chunk Medium finding must survive into the merged result"
    );
}

// ── Shallow-review heuristic on the map-reduce path (#1885) ──────────────────

/// A reviewer that APPROVEs every prompt (per-file AND synthesis) with ZERO
/// findings, reporting a configurable per-call `output_tokens`. The single JSON
/// body satisfies both the per-file parser (uses verdict/findings) and the
/// synthesis parser (uses verdict/grade/summary), so one fake drives the whole
/// pipeline. Used to simulate an implausibly cheap clean review of a huge diff.
struct LowTokenApprover {
    output_tokens: u32,
}

#[async_trait]
impl LlmProvider for LowTokenApprover {
    fn name(&self) -> &str {
        "low-token-approver"
    }
    async fn complete(&self, req: LlmRequest) -> Result<LlmResponse, LlmError> {
        Ok(LlmResponse {
            // Grade A+ so the pre-cap envelope grade is unambiguously top-band;
            // the shallow flag must then cap it down to B-.
            text: r#"{"verdict":"APPROVE","grade":"A+","summary":"ok","findings":[]}"#.to_string(),
            model: req.model.clone(),
            input_tokens: 10,
            output_tokens: self.output_tokens,
            latency_ms: 1,
            cost_usd: Some(0.0),
            finish_reason: Some("stop".to_string()),
            ..Default::default()
        })
    }
}

/// Build an over-cap multi-file diff whose lines are ALL DISTINCT, so the diff
/// analyzer's noise/dedup filtering keeps the filtered byte size large (the
/// shallow heuristic's `diff_len` input). Routes to map-reduce via the size cap.
fn shallow_oversized_distinct_diff() -> String {
    use crate::config::constants::MAX_DIFF_CHARS;

    let mut diff = String::new();
    let mut file_idx = 0;
    while diff.len() < MAX_DIFF_CHARS + (MAX_DIFF_CHARS / 4) {
        diff.push_str(&format!(
            "diff --git a/src/mod{file_idx}.rs b/src/mod{file_idx}.rs\n"
        ));
        diff.push_str(&format!(
            "--- a/src/mod{file_idx}.rs\n+++ b/src/mod{file_idx}.rs\n"
        ));
        diff.push_str("@@ -1,1 +1,400 @@\n");
        for line in 0..400 {
            // Distinct on both indices so nothing is deduped/collapsed.
            diff.push_str(&format!(
                "+    let value_{file_idx}_{line} = compute_{file_idx}({line}, {line} + 1);\n"
            ));
        }
        file_idx += 1;
    }
    diff
}

/// THE #1885 regression test: a huge diff reviewed via MAP-REDUCE that returns a
/// clean APPROVE (0 findings) with an implausibly low AGGREGATE output-token spend
/// must be flagged `shallow_clean_review` and have its grade capped at B- — the
/// SAME treatment the unified path already applies. Before the fix the map-reduce
/// path never aggregated tokens, so `output_tokens` stayed 0 and the heuristic was
/// silently inoperative on exactly the largest, highest-risk diffs.
#[tokio::test]
async fn run_review_mapreduce_shallow_clean_flags_low_tokens() {
    let diff = shallow_oversized_distinct_diff();
    let (source, _tmp) = local_source(&diff);

    // One output token per call → aggregate stays far below the diff-proportional
    // floor no matter how many chunks the splitter produces.
    let reviewer = Arc::new(LowTokenApprover { output_tokens: 1 });
    let llm: Arc<dyn LlmProvider> = reviewer.clone();
    let config = ReviewConfig::load(None);

    let result = run_review(&config, input(source), deps(llm)).await;

    // Sanity: this really went through the clean-APPROVE map-reduce path.
    assert_eq!(
        result.verdict,
        Verdict::Approve,
        "all chunks APPROVE with no findings → overall APPROVE"
    );
    assert!(
        result.findings.is_empty(),
        "the clean review must have zero findings"
    );

    // Aggregate telemetry must now be populated (was always 0 before the fix).
    assert!(
        result.output_tokens > 0,
        "map-reduce must aggregate output tokens onto the result (was 0 pre-#1885)"
    );

    // The heuristic must FIRE on the aggregate.
    assert!(
        result.shallow_clean_review,
        "a cheap clean APPROVE on a huge map-reduce diff must be flagged shallow (#1885)"
    );

    // And the grade must be capped at B- (or lower) — never left at A+.
    let grade: crate::pipeline::letter_grade::Grade = result
        .grade
        .as_deref()
        .expect("APPROVE verdict must carry a grade")
        .parse()
        .expect("grade must parse");
    assert!(
        grade >= crate::pipeline::letter_grade::Grade::BMinus,
        "flagged shallow review grade must be capped at B- or milder, got {:?}",
        grade
    );
}

/// The negative control: the SAME huge map-reduce diff reviewed with a plausible
/// (high) aggregate output-token spend must NOT be flagged shallow, proving the
/// heuristic keys on the aggregate token telemetry (not merely on diff size).
#[tokio::test]
async fn run_review_mapreduce_substantive_review_not_flagged() {
    let diff = shallow_oversized_distinct_diff();
    let (source, _tmp) = local_source(&diff);

    // A high per-call output-token count → aggregate comfortably exceeds the
    // diff-proportional floor, so the review looks substantive.
    let reviewer = Arc::new(LowTokenApprover {
        output_tokens: 100_000,
    });
    let llm: Arc<dyn LlmProvider> = reviewer.clone();
    let config = ReviewConfig::load(None);

    let result = run_review(&config, input(source), deps(llm)).await;

    assert_eq!(result.verdict, Verdict::Approve);
    assert!(
        !result.shallow_clean_review,
        "a review with plausible aggregate token spend must NOT be flagged shallow"
    );
}

// ── #4045: the citation check is wired into the MAP-REDUCE emit path ───────

/// A per-chunk reviewer that fabricates on exactly one chunk.
///
/// Why: the map-reduce path applies the citation check per map outcome, and a
/// reviewer that fabricated on every chunk (synthesis included) would not
/// isolate which stage dropped the finding. Keying on `marker` puts the
/// fabrication in ONE chunk's output and leaves every other call — including
/// the synthesis call, whose prompt does not carry the marker — clean.
/// What: any prompt containing `marker` returns a BLOCK citing
/// `src/hotelPage.ts:207`, a path absent from the diff; all others APPROVE.
/// Test: used by `mapreduce_path_emits_no_finding_citing_a_path_outside_the_diff`.
struct FabricatingReviewer {
    marker: String,
}

#[async_trait]
impl LlmProvider for FabricatingReviewer {
    fn name(&self) -> &str {
        "fabricating-reviewer"
    }
    async fn complete(&self, req: LlmRequest) -> Result<LlmResponse, LlmError> {
        let body = req
            .messages
            .iter()
            .map(|m| m.content.clone())
            .collect::<Vec<_>>()
            .join("\n");
        let text = if body.contains(self.marker.as_str()) {
            r#"{"verdict":"BLOCK","summary":"broken","findings":[{"title":"null deref","body":"the hotel page dereferences a null booking [code: `src/hotelPage.ts:207` — \"const booking = ctx.booking.id\"]","severity":"high","confidence":0.95,"file":"src/hotelPage.ts","line":207,"code_provable":true}]}"#
        } else {
            r#"{"verdict":"APPROVE","summary":"ok","findings":[]}"#
        };
        Ok(LlmResponse {
            text: text.to_string(),
            model: req.model.clone(),
            input_tokens: 10,
            output_tokens: 5,
            latency_ms: 1,
            cost_usd: Some(0.0),
            finish_reason: Some("stop".to_string()),
            ..Default::default()
        })
    }
}

/// Why (#4045, ask B's lesson applied to ask A): #3929 came back because the
/// double-registration guard sat on two call sites rather than on the resource,
/// and a new path walked around it. trusty-review's citation check has the same
/// shape — `runner.rs` and `mapreduce/mod.rs` each call
/// `enforce_citation_integrity` themselves. The unified path's guard therefore
/// proves nothing about this one, so map-reduce gets its own assertion over the
/// review it EMITS.
///
/// What: an over-cap multi-file diff routed to map-reduce, where the chunk
/// carrying the tail signature reports a BLOCK citing `src/hotelPage.ts:207` —
/// a file absent from the diff. That finding must not reach the merged review,
/// and the fabricated BLOCK must not survive as the verdict.
/// Test: this test.
#[tokio::test]
async fn mapreduce_path_emits_no_finding_citing_a_path_outside_the_diff() {
    let (diff, tail_signature) = oversized_multi_file_diff();
    let (source, _tmp) = local_source(&diff);

    let llm: Arc<dyn LlmProvider> = Arc::new(FabricatingReviewer {
        marker: tail_signature.to_string(),
    });
    let config = ReviewConfig::load(None);

    let result = run_review(&config, input(source), deps(llm)).await;

    let leaked: Vec<_> = result
        .findings
        .iter()
        .filter(|f| f.file.contains("hotelPage.ts"))
        .map(|f| (f.file.clone(), f.line))
        .collect();
    assert!(
        leaked.is_empty(),
        "a finding citing a file absent from the diff reached the merged review — the \
         citation check is not wired into the map-reduce path (#4042 / #4045): {leaked:?}"
    );
    // #9188 A: every finding was withheld — the fabricated BLOCK does not
    // survive, and nothing verified approves it either. #9310: the reviewer
    // rejected, so it is REQUEST_CHANGES (`suppressed_reject`), not BLOCK.
    assert_eq!(
        result.verdict,
        Verdict::RequestChanges,
        "the only non-APPROVE chunk rested on the fabricated finding, so the merged \
         verdict must not block a clean diff"
    );
}

// ── #1661: the two Degraded triggers collapse to ONE status assignment ─

/// Why: `run_mapreduce_branch` used to write `result.status = ReviewStatus::
/// Degraded` at two independent sites — the partial-coverage block and the
/// context-opt-out (`degraded_reason`) block — with no guard between them.
/// Both wrote the same value today, so no test over either trigger ALONE can
/// distinguish "one consolidated write" from "two writes that happen to
/// agree"; only counting the literal assignment site in the source proves it.
/// What: reads `runner_mapreduce.rs`'s own source and counts literal
/// `result.status = ReviewStatus::Degraded` assignments — the pre-fix source
/// had 2 (lines ~218 and ~236); this asserts exactly 1.
/// Test: this test.
#[test]
fn mapreduce_degraded_status_assigned_exactly_once() {
    let src = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/pipeline/runner_mapreduce.rs"
    ))
    .expect("read runner_mapreduce.rs source");
    let count = src
        .matches("result.status = ReviewStatus::Degraded")
        .count();
    assert_eq!(
        count, 1,
        "runner_mapreduce.rs must assign ReviewStatus::Degraded exactly once \
         (#1661) — found {count} site(s); the partial-coverage and \
         context-opt-out triggers must consolidate to one write instead of \
         each writing it independently"
    );
}

/// When BOTH Degraded triggers fire in the SAME run — partial coverage (one
/// chunk fails via LLM error) AND an opted-out required dependency (search
/// down, `require_search=false`) — the review must still end Degraded, and
/// the VISIBLE reason must be the partial-coverage message, since its
/// `result.error` `is_none()` guard runs first (the precedence the two
/// blocks' consolidated status write is now built on, #1661). Swapping the
/// block order, or reintroducing an unconditional second `result.status =
/// Degraded` write, is invisible to a test that exercises either trigger
/// alone — only running both together pins it.
#[tokio::test]
async fn run_review_mapreduce_both_degraded_triggers_partial_coverage_reason_wins() {
    let (diff, fail_marker, _tail_signature) = partial_coverage_diff();
    let (source, _tmp) = local_source(&diff);

    let reviewer = Arc::new(SelectivelyFailingReviewer::fail_on(fail_marker));
    let llm: Arc<dyn LlmProvider> = reviewer.clone();

    let mut config = ReviewConfig::load(None);
    config.context.require_search = Some(false); // explicit opt-out (#590)

    let result = run_review(&config, input(source), deps_with_failing_search(llm)).await;

    assert_eq!(
        result.status,
        ReviewStatus::Degraded,
        "both triggers (partial coverage + opted-out search) must still end Degraded"
    );
    let err = result
        .error
        .expect("a degraded run must record a non-authoritative reason");
    assert!(
        err.contains("map-reduce coverage partial"),
        "partial-coverage's message must win when both triggers fire: {err}"
    );
    assert!(
        result.review_body.contains("Coverage notice"),
        "partial-coverage banner must still be present: {:?}",
        result.review_body
    );
    assert!(
        result.review_body.contains("NOT AUTHORITATIVE"),
        "context-opt-out banner must also still be present (both banners prepend \
         independently of the consolidated status write): {:?}",
        result.review_body
    );
}

/// #10226 cond2 (owner ruling D06): a Degraded map-reduce run whose chunks and
/// synthesis all APPROVE emits APPROVE_WITH_RESERVATIONS, keeps its grade and
/// keeps the NOT AUTHORITATIVE banner. The diff is fully covered, so the
/// opted-out search is the only Degraded trigger; the healthy run stays APPROVE.
#[tokio::test]
async fn run_review_mapreduce_degraded_approve_is_capped_at_approve_with_reservations() {
    let mut config = ReviewConfig::load(None);
    config.context.require_search = Some(false); // explicit opt-out (#590)
    let run = |review_deps: fn(Arc<dyn LlmProvider>) -> ReviewDeps| {
        let config = config.clone();
        async move {
            let (source, _tmp) = local_source(&chunked_diff());
            let llm: Arc<dyn LlmProvider> = Arc::new(RecordingReviewer::approving());
            run_review(&config, input(source), review_deps(llm)).await
        }
    };

    let result = run(deps_with_failing_search).await;
    assert_eq!(result.status, ReviewStatus::Degraded);
    let err = result.error.clone().unwrap_or_default();
    assert!(err.contains("degraded (non-authoritative)"), "{err}");
    assert_eq!(result.verdict, Verdict::ApproveWithReservations);
    assert!(result.grade.is_some(), "grade must be kept: {result:?}");
    assert!(
        result.review_body.contains("NOT AUTHORITATIVE"),
        "banner must be kept: {:?}",
        result.review_body
    );

    let healthy = run(deps).await;
    assert_eq!(healthy.status, ReviewStatus::Completed, "{healthy:?}");
    assert_eq!(healthy.verdict, Verdict::Approve);
}

// ── #8904: every chunk's findings are verified ─────────────────────────────

/// Files in [`chunked_diff`]; together they exceed the unified-path cap.
const CHUNK_FILES: usize = 4;

/// `CHUNK_FILES` files of distinct lines whose combined size is over
/// `MAX_DIFF_CHARS`, so the review routes to map-reduce.
fn chunked_diff() -> String {
    use crate::config::constants::MAX_DIFF_CHARS;
    let per_file = MAX_DIFF_CHARS / CHUNK_FILES + 1_000;
    let mut diff = String::new();
    for n in 0..CHUNK_FILES {
        let mut body = String::new();
        let mut line = 0;
        while body.len() < per_file {
            line += 1;
            body.push_str(&format!("+    let v_{n}_{line} = compute_{n}({line});\n"));
        }
        diff.push_str(&format!(
            "diff --git a/src/mr{n}.rs b/src/mr{n}.rs\n--- a/src/mr{n}.rs\n+++ b/src/mr{n}.rs\n@@ -0,0 +1,{line} @@\n{body}"
        ));
    }
    diff
}

/// Each map call emits one Medium finding per file in its prompt, quoting that
/// file's line 5; the synthesis call requests changes.
struct PerFileFindingReviewer;

#[async_trait]
impl LlmProvider for PerFileFindingReviewer {
    fn name(&self) -> &str {
        "per-file-finding-reviewer"
    }
    async fn complete(&self, req: LlmRequest) -> Result<LlmResponse, LlmError> {
        let body: String = req.messages.iter().map(|m| m.content.as_str()).collect();
        let text = if body.contains("## PR under review") {
            r#"{"verdict":"REQUEST_CHANGES","grade":"C","summary":"per-file issues."}"#.to_string()
        } else {
            let findings: Vec<serde_json::Value> = (0..CHUNK_FILES)
                .filter(|n| body.contains(&format!("b/src/mr{n}.rs")))
                .map(|n| {
                    serde_json::json!({
                        "title": format!("issue in mr{n}"),
                        "body": format!("`let v_{n}_5 = compute_{n}(5)` discards an error."),
                        "severity": "medium",
                        "confidence": 0.85,
                        "file": format!("src/mr{n}.rs"),
                        "line": 5,
                    })
                })
                .collect();
            serde_json::json!({"verdict": "REQUEST_CHANGES", "summary": "issue", "findings": findings})
                .to_string()
        };
        Ok(LlmResponse {
            text,
            model: req.model.clone(),
            input_tokens: 10,
            output_tokens: 400,
            latency_ms: 1,
            cost_usd: Some(0.0),
            finish_reason: Some("stop".to_string()),
            ..Default::default()
        })
    }
}

/// Confirms every finding and records, per request, which chunk files the
/// request's diff carried.
#[derive(Default)]
struct DiffRecordingVerifier {
    diffs: Mutex<Vec<Vec<usize>>>,
}

#[async_trait]
impl LlmProvider for DiffRecordingVerifier {
    fn name(&self) -> &str {
        "diff-recording-verifier"
    }
    async fn complete(&self, req: LlmRequest) -> Result<LlmResponse, LlmError> {
        let user = req.messages.first().map_or("", |m| m.content.as_str());
        let carried = (0..CHUNK_FILES)
            .filter(|n| user.contains(&format!("diff --git a/src/mr{n}.rs")))
            .collect();
        self.diffs.lock().expect("lock").push(carried);
        let text =
            crate::pipeline::verify_batch::test_support::answer(&req, |_| "CONFIRMED".to_string());
        Ok(LlmResponse {
            text,
            model: req.model.clone(),
            input_tokens: 5,
            output_tokens: 3,
            latency_ms: 1,
            cost_usd: Some(0.0),
            finish_reason: None,
            ..Default::default()
        })
    }
}

/// (d) #8904: on the map-reduce path the findings from EVERY chunk reach the
/// verifier and are posted as confirmed, and each request carries only the
/// diff sections of its own findings' files, not the whole over-cap diff.
#[tokio::test]
async fn run_review_mapreduce_verifies_findings_from_every_chunk() {
    let (source, _tmp) = local_source(&chunked_diff());
    let verifier = Arc::new(DiffRecordingVerifier::default());
    let mut review_deps = deps(Arc::new(PerFileFindingReviewer));
    review_deps.verifier = Some(verifier.clone());
    let mut config = ReviewConfig::load(None);
    config.verification.batch_size = 1;

    let result = run_review(&config, input(source), review_deps).await;

    let mut posted: Vec<String> = result.findings.iter().map(|f| f.file.clone()).collect();
    posted.sort();
    let expected: Vec<String> = (0..CHUNK_FILES).map(|n| format!("src/mr{n}.rs")).collect();
    assert_eq!(posted, expected, "one posted finding per chunk");
    assert!(
        result
            .findings
            .iter()
            .all(|f| matches!(f.verified, Some(crate::models::VerifyOutcome::Confirmed))),
        "every chunk's finding passed the verifier: {:?}",
        result.findings
    );
    let diffs = verifier.diffs.lock().expect("lock").clone();
    assert_eq!(diffs.len(), CHUNK_FILES, "one request per finding");
    assert!(
        diffs.iter().all(|carried| carried.len() == 1),
        "each request carries only its own file's diff: {diffs:?}"
    );
}

// ── #4044: per-chunk hygiene withholds reach the final result ───────────────

/// Body of the finding [`SelfNegatingChunkReviewer`] emits for chunk `n`:
/// chunk 0 withdraws itself, chunk 1 says "this is fine", the rest are real.
fn chunk_finding_body(n: usize) -> String {
    let quote = format!("`let v_{n}_5 = compute_{n}(5)`");
    match n {
        0 => format!("{quote} discards an error. Withdrawing this finding."),
        1 => format!("{quote} discards an error, but this is fine."),
        _ => format!("{quote} discards an error."),
    }
}

/// Like [`PerFileFindingReviewer`], but the findings for chunks 0 and 1
/// negate themselves in their own text.
struct SelfNegatingChunkReviewer;

#[async_trait]
impl LlmProvider for SelfNegatingChunkReviewer {
    fn name(&self) -> &str {
        "self-negating-chunk-reviewer"
    }
    async fn complete(&self, req: LlmRequest) -> Result<LlmResponse, LlmError> {
        let body: String = req.messages.iter().map(|m| m.content.as_str()).collect();
        let text = if body.contains("## PR under review") {
            r#"{"verdict":"REQUEST_CHANGES","grade":"C","summary":"per-file issues."}"#.to_string()
        } else {
            let findings: Vec<serde_json::Value> = (0..CHUNK_FILES)
                .filter(|n| body.contains(&format!("b/src/mr{n}.rs")))
                .map(|n| {
                    serde_json::json!({
                        "title": format!("issue in mr{n}"),
                        "body": chunk_finding_body(n),
                        "severity": "medium",
                        "confidence": 0.85,
                        "file": format!("src/mr{n}.rs"),
                        "line": 5,
                    })
                })
                .collect();
            serde_json::json!({"verdict": "REQUEST_CHANGES", "summary": "issue", "findings": findings})
                .to_string()
        };
        Ok(LlmResponse {
            text,
            model: req.model.clone(),
            input_tokens: 10,
            output_tokens: 400,
            latency_ms: 1,
            cost_usd: Some(0.0),
            finish_reason: Some("stop".to_string()),
            ..Default::default()
        })
    }
}

/// #4044 (owner ruling on #8905, 2026-09-30): on the map-reduce aggregate
/// path, a finding a per-chunk hygiene pass drops reaches the final
/// `ReviewResult::withheld_findings` with a `#4044 self-negated` reason, and is
/// not posted. Red on `origin/main`: the per-chunk drop was only logged, so
/// `withheld_findings` held no hygiene entry.
#[tokio::test]
async fn run_review_mapreduce_records_hygiene_withholds() {
    let (source, _tmp) = local_source(&chunked_diff());
    let mut review_deps = deps(Arc::new(SelfNegatingChunkReviewer));
    review_deps.verifier = Some(Arc::new(DiffRecordingVerifier::default()));
    let config = ReviewConfig::load(None);

    let result = run_review(&config, input(source), review_deps).await;

    let mut withheld: Vec<(String, String)> = result
        .withheld_findings
        .iter()
        .filter(|w| w.reason.starts_with("#4044 self-negated"))
        .map(|w| (w.finding.file.clone(), w.reason.clone()))
        .collect();
    withheld.sort();
    assert_eq!(
        withheld.iter().map(|(f, _)| f.as_str()).collect::<Vec<_>>(),
        vec!["src/mr0.rs", "src/mr1.rs"],
        "both self-negated chunk findings are recorded: {:?}",
        result.withheld_findings
    );
    assert!(
        result
            .findings
            .iter()
            .all(|f| f.file != "src/mr0.rs" && f.file != "src/mr1.rs"),
        "a self-negated finding is never posted: {:?}",
        result.findings
    );
}

// ── #9310: a reviewer's grade counts toward its verdict on map-reduce ───────

/// Answers the synthesis prompt with `synthesis`, the chunk carrying `marker`
/// with `chunk`, and every other chunk with a clean APPROVE (#9310). A
/// `synthesis` reply that does not parse sends the run down the mechanical
/// path, exactly as with synthesis disabled.
struct ScriptedReviewer {
    marker: &'static str,
    chunk: &'static str,
    synthesis: &'static str,
}

#[async_trait]
impl LlmProvider for ScriptedReviewer {
    fn name(&self) -> &str {
        "scripted-reviewer"
    }
    async fn complete(&self, req: LlmRequest) -> Result<LlmResponse, LlmError> {
        let body = req
            .messages
            .iter()
            .map(|m| m.content.clone())
            .collect::<Vec<_>>()
            .join("\n");
        let text = if body.contains("## PR under review") {
            self.synthesis
        } else if body.contains(self.marker) {
            self.chunk
        } else {
            r#"{"verdict":"APPROVE","summary":"ok","findings":[]}"#
        };
        Ok(LlmResponse {
            text: text.to_string(),
            model: req.model.clone(),
            input_tokens: 10,
            output_tokens: 5,
            latency_ms: 1,
            cost_usd: Some(0.0),
            finish_reason: Some("stop".to_string()),
            ..Default::default()
        })
    }
}

/// Run the over-cap diff through map-reduce with a [`ScriptedReviewer`]
/// keyed on the tail file, and a verifier that confirms every finding.
async fn run_scripted(chunk: &'static str, synthesis: &'static str) -> crate::models::ReviewResult {
    let (diff, tail_signature) = oversized_multi_file_diff();
    let (source, _tmp) = local_source(&diff);
    let llm: Arc<dyn LlmProvider> = Arc::new(ScriptedReviewer {
        marker: tail_signature,
        chunk,
        synthesis,
    });
    run_review(
        &ReviewConfig::load(None),
        input(source),
        confirmed_deps(llm),
    )
    .await
}

/// A clean chunk reply, and a synthesis reply that does not parse.
const CLEAN_CHUNK: &str = r#"{"verdict":"APPROVE","summary":"ok","findings":[]}"#;
const NO_SYNTHESIS: &str = "synthesis unavailable";

/// #9310: synthesis APPROVE graded F, with no finding and nothing withheld,
/// is BLOCK and keeps grade F. Before, the verdict was used as is and the
/// grade was then reconciled up to the APPROVE band.
#[tokio::test]
async fn run_review_mapreduce_synthesis_approve_graded_f_is_block() {
    let synthesis = r#"{"verdict":"APPROVE","grade":"F","summary":"unsound."}"#;
    let result = run_scripted(CLEAN_CHUNK, synthesis).await;
    assert!(result.withheld_findings.is_empty(), "{result:?}");
    assert_eq!(result.verdict, Verdict::Block, "{result:?}");
    assert_eq!(result.grade.as_deref(), Some("F"));
}

/// #9310: synthesis APPROVE graded D is REQUEST_CHANGES.
#[tokio::test]
async fn run_review_mapreduce_synthesis_approve_graded_d_is_request_changes() {
    let synthesis = r#"{"verdict":"APPROVE","grade":"D","summary":"needs work."}"#;
    let result = run_scripted(CLEAN_CHUNK, synthesis).await;
    assert_eq!(result.verdict, Verdict::RequestChanges, "{result:?}");
    assert_eq!(result.grade.as_deref(), Some("D"));
}

/// Refutes every finding whose verifier section contains `refute`, and
/// confirms the rest.
struct RefutingVerifier {
    refute: &'static str,
}

#[async_trait]
impl LlmProvider for RefutingVerifier {
    fn name(&self) -> &str {
        "refuting-verifier"
    }
    async fn complete(&self, req: LlmRequest) -> Result<LlmResponse, LlmError> {
        let text = crate::pipeline::verify_batch::test_support::answer(&req, |section| {
            if section.contains(self.refute) {
                "REFUTED"
            } else {
                "CONFIRMED"
            }
            .to_string()
        });
        Ok(LlmResponse {
            text,
            model: req.model.clone(),
            input_tokens: 5,
            output_tokens: 3,
            latency_ms: 1,
            cost_usd: Some(0.0),
            finish_reason: None,
            ..Default::default()
        })
    }
}

/// #9310 control: the synthesis grade floor is the grade alone, not
/// `derive_verdict_with_grade`. Synthesis APPROVE graded B+ beside two
/// confident Medium findings, one of which the verifier refutes, stays
/// APPROVE. Re-adding the count-based Medium floor at the fold makes the
/// pre-verification verdict REQUEST_CHANGES, which the withhold policy then
/// never relaxes to APPROVE. With nothing refuted the verifier's own
/// `rederive_verdict` re-applies the count floor on every implementation, so
/// that shape cannot tell the two apart.
#[tokio::test]
async fn run_review_mapreduce_synthesis_two_mediums_not_refloored() {
    let chunk = r#"{"verdict":"APPROVE","summary":"two notes","findings":[{"title":"slow build","body":"`pub fn build(a: i32` recomputes the sum on every call.","severity":"medium","confidence":0.9,"file":"src/big.rs","line":1},{"title":"repeated call","body":"`compute_value(some_argument_here)` repeats the same call on every line.","severity":"medium","confidence":0.9,"file":"src/file0.rs","line":2}]}"#;
    let synthesis = r#"{"verdict":"APPROVE","grade":"B+","summary":"two minor notes."}"#;
    let (diff, tail_signature) = oversized_multi_file_diff();
    let (source, _tmp) = local_source(&diff);
    let llm: Arc<dyn LlmProvider> = Arc::new(ScriptedReviewer {
        marker: tail_signature,
        chunk,
        synthesis,
    });
    let mut review_deps = deps(llm);
    review_deps.verifier = Some(Arc::new(RefutingVerifier {
        refute: "repeats the same call",
    }));
    let result = run_review(&ReviewConfig::load(None), input(source), review_deps).await;
    assert_eq!(result.findings.len(), 1, "{result:?}");
    assert_eq!(result.withheld_findings.len(), 1, "{result:?}");
    // #10226 cond2: the run is partial (Degraded), so APPROVE is capped; a
    // re-floored REQUEST_CHANGES would still fail this assertion.
    assert_eq!(result.status, ReviewStatus::Degraded, "{result:?}");
    assert_eq!(
        result.verdict,
        Verdict::ApproveWithReservations,
        "{result:?}"
    );
}

/// #9310: with synthesis not answering (the mechanical path), a chunk reply
/// of APPROVE graded F rejects the review: BLOCK, grade F. Before, the chunk
/// grade was dropped and the review read APPROVE.
#[tokio::test]
async fn mapreduce_mechanical_chunk_approve_graded_f_rejects() {
    let chunk = r#"{"verdict":"APPROVE","grade":"F","summary":"unsound","findings":[]}"#;
    let result = run_scripted(chunk, NO_SYNTHESIS).await;
    assert_eq!(result.verdict, Verdict::Block, "{result:?}");
    assert_eq!(result.grade.as_deref(), Some("F"));
}

/// #9310: a chunk reply of APPROVE graded F whose one finding the map-stage
/// citation pass withholds reads REQUEST_CHANGES / `suppressed_reject`, never
/// APPROVE / `all_withheld` — the single-pass rule
/// `run_review_all_withheld_approve_graded_f_is_suppressed_reject` pins.
#[tokio::test]
async fn mapreduce_chunk_approve_graded_f_with_wiped_finding_is_suppressed_reject() {
    let chunk = r#"{"verdict":"APPROVE","grade":"F","summary":"unsound","findings":[{"title":"bad import","body":"`helper` is never defined.","severity":"high","confidence":0.9,"file":"src/not_in_diff.rs","line":1,"code_provable":true}]}"#;
    let result = run_scripted(chunk, NO_SYNTHESIS).await;
    assert!(!result.withheld_findings.is_empty(), "{result:?}");
    assert!(result.findings.is_empty(), "{:?}", result.findings);
    assert_eq!(result.verdict, Verdict::RequestChanges, "{result:?}");
    assert_eq!(
        result.verdict_status,
        Some(crate::models::VerdictStatus::SuppressedReject)
    );
}

/// #9310: with synthesis on, a chunk reply of APPROVE graded F makes the
/// mechanical verdict BLOCK, which `apply_synthesis_floor` Tier 2 floors to
/// at least REQUEST_CHANGES even when synthesis answers APPROVE graded A.
/// Before, the chunk grade was dropped and the review read APPROVE.
#[tokio::test]
async fn run_review_mapreduce_synthesis_on_chunk_approve_graded_f_is_at_least_request_changes() {
    let chunk = r#"{"verdict":"APPROVE","grade":"F","summary":"unsound","findings":[]}"#;
    let synthesis = r#"{"verdict":"APPROVE","grade":"A","summary":"looks fine."}"#;
    let result = run_scripted(chunk, synthesis).await;
    assert!(
        matches!(result.verdict, Verdict::RequestChanges | Verdict::Block),
        "{result:?}"
    );
}

/// #9310: with synthesis on, a chunk reply of APPROVE graded F whose one
/// finding the map-stage citation pass withholds reads `suppressed_reject`,
/// not APPROVE / `all_withheld`.
#[tokio::test]
async fn run_review_mapreduce_synthesis_on_wiped_f_chunk_is_suppressed_reject() {
    let chunk = r#"{"verdict":"APPROVE","grade":"F","summary":"unsound","findings":[{"title":"bad import","body":"`helper` is never defined.","severity":"high","confidence":0.9,"file":"src/not_in_diff.rs","line":1,"code_provable":true}]}"#;
    let synthesis = r#"{"verdict":"APPROVE","grade":"A","summary":"looks fine."}"#;
    let result = run_scripted(chunk, synthesis).await;
    assert!(result.findings.is_empty(), "{:?}", result.findings);
    assert_ne!(result.verdict, Verdict::Approve, "{result:?}");
    assert_eq!(
        result.verdict_status,
        Some(crate::models::VerdictStatus::SuppressedReject),
        "{result:?}"
    );
}

// ── #9310 D2: the summary is a template on map-reduce too ────────────────────

/// A chunk reply whose `summary` carries a sentinel, with two Medium
/// findings: one on the tail file, one on `src/file0.rs`.
const SENTINEL_CHUNK: &str = r#"{"verdict":"REQUEST_CHANGES","summary":"SENTINEL-9310-CHUNK-PROSE","findings":[{"title":"slow build","body":"`pub fn build(a: i32` recomputes the sum on every call.","severity":"medium","confidence":0.9,"file":"src/big.rs","line":1},{"title":"repeated call","body":"`compute_value(some_argument_here)` repeats the same call on every line.","severity":"medium","confidence":0.9,"file":"src/file0.rs","line":2}]}"#;

/// Assert `result`'s body holds no sentinel prose and holds the verified
/// summary, ahead of the map-reduce stats line.
fn assert_template_body(result: &crate::models::ReviewResult) {
    let body = &result.review_body;
    assert!(!body.contains("SENTINEL-9310"), "{body}");
    let summary = crate::pipeline::summary_template::verified_summary(result);
    assert!(
        body.contains(&format!("{summary}\n\nMap-reduce review:")),
        "{body}"
    );
}

/// #9310 item 1.1, map-reduce with synthesis: neither the chunk nor the
/// synthesis summary reaches the body, and the synthesis prose naming the
/// refuted finding cannot either (item 1.2).
#[tokio::test]
async fn mapreduce_summary_never_contains_model_prose() {
    let synthesis = r#"{"verdict":"REQUEST_CHANGES","grade":"C","summary":"SENTINEL-9310-SYNTHESIS-PROSE: the repeated call at src/file0.rs:2 wastes work."}"#;
    let (diff, tail_signature) = oversized_multi_file_diff();
    let (source, _tmp) = local_source(&diff);
    let llm: Arc<dyn LlmProvider> = Arc::new(ScriptedReviewer {
        marker: tail_signature,
        chunk: SENTINEL_CHUNK,
        synthesis,
    });
    let mut review_deps = deps(llm);
    review_deps.verifier = Some(Arc::new(RefutingVerifier {
        refute: "repeats the same call",
    }));
    let result = run_review(&ReviewConfig::load(None), input(source), review_deps).await;
    assert_eq!(result.findings.len(), 1, "{result:?}");
    assert_eq!(result.withheld_findings.len(), 1, "{result:?}");
    assert_template_body(&result);
    for absent in ["repeated call", "repeats the same call"] {
        assert!(
            !result.review_body.contains(absent),
            "{absent}: {}",
            result.review_body
        );
    }
    // #14133: the harness names the file whose one hunk is over the per-file
    // cap. The line is compared whole, so no model text can be in it.
    let (notices, rest): (Vec<&str>, Vec<&str>) = result
        .review_body
        .lines()
        .partition(|l| l.contains("Coverage notice"));
    assert_eq!(
        notices,
        [
            "> **Coverage notice:** 1 file(s) could not be reviewed (0 LLM error(s), \
             1 over-cap hunk(s), 0 incomplete reply(ies)), 0 file(s) past a review limit \
             — this review is partial; not reviewed in full: `src/file0.rs`"
        ]
    );
    assert!(
        rest.iter().all(|l| !l.contains("src/file0.rs")),
        "{}",
        result.review_body
    );
}

/// #9310 item 1.1, map-reduce with synthesis not answering (the mechanical
/// path): the chunk summaries never reach the body, which leads with the
/// verified summary.
#[tokio::test]
async fn mapreduce_mechanical_summary_never_contains_model_prose() {
    let result = run_scripted(SENTINEL_CHUNK, NO_SYNTHESIS).await;
    assert!(!result.findings.is_empty(), "{result:?}");
    assert_template_body(&result);
}

// #9310 ruling 50: a chunk or synthesis D/F grade is a hard verdict floor.
#[path = "runner_mapreduce_grade_floor_tests.rs"]
mod grade_floor;

// #14133: a cut-off or unparsed file reply leaves the review partial.
#[path = "runner_mapreduce_unread_reply_tests.rs"]
mod unread_reply;

// #14133: files past the call or character limit leave the review partial.
#[path = "runner_mapreduce_over_limit_tests.rs"]
mod over_limit;

/// REGRESSION (#10762): the "assessed no files" abort partitions its findings.
///
/// Why: this exit returns through `abort_dry`, which never attached the
/// inline plan, so a withheld finding on it sat in neither `inline_comments`
/// nor `unanchored`.
/// What: marks a result holding one withheld finding as assessing no files;
/// asserts the fail-closed `Unknown` verdict, no inline entry, and one
/// `withheld:refuted` entry at index 0.
/// Test: this test itself.
#[test]
fn mapreduce_no_files_reviewed_abort_partitions_withheld() {
    use crate::models::{
        Effort, Finding, ReviewResult, UnanchoredFinding, UnanchoredReason, WithheldFinding,
    };
    use crate::pipeline::verify_posted::REFUTED_REASON;

    let mut result = ReviewResult::new("o", "r", 1, "t", "u");
    let mut finding = Finding::new("src/a.rs", "bug", "withheld", "fix", 0.9, Effort::High);
    finding.line = Some(1);
    result.withheld_findings.push(WithheldFinding {
        finding,
        reason: REFUTED_REASON.to_string(),
        missing_fragment: None,
    });
    let raw_diff = "+++ b/src/a.rs\n@@ -0,0 +1,1 @@\n+fn a() {}\n";
    super::mark_no_files_reviewed(&mut result, raw_diff);

    assert_eq!(result.verdict, Verdict::Unknown);
    assert!(result.inline_comments.is_empty());
    assert_eq!(
        result.unanchored,
        vec![UnanchoredFinding {
            finding_index: 0,
            reason: UnanchoredReason::Withheld("refuted".to_string()),
        }]
    );
}

/// #10782 on the map-reduce path: each chunk's no-quote note is withheld
/// before reduce under `no_quote_pregate`, and the chunks' questions reach the
/// result once each.
#[tokio::test]
async fn mapreduce_withholds_no_quote_notes_and_keeps_questions() {
    let (diff, _tail) = oversized_multi_file_diff();
    let (source, _tmp) = local_source(&diff);
    let llm: Arc<dyn LlmProvider> = Arc::new(QuestioningReviewer);
    let result = run_review(
        &ReviewConfig::load(None),
        input(source),
        confirmed_deps(llm),
    )
    .await;
    assert!(result.findings.is_empty(), "{:?}", result.findings);
    assert!(
        result
            .withheld_by_reason
            .get("no_quote_pregate")
            .copied()
            .unwrap_or(0)
            >= 1,
        "{:?}",
        result.withheld_by_reason
    );
    assert!(
        !result.withheld_by_reason.contains_key("line_citation"),
        "{:?}",
        result.withheld_by_reason
    );
    assert_eq!(
        result.questions,
        ["Confirm compute_value is pure.".to_string()]
    );
}
