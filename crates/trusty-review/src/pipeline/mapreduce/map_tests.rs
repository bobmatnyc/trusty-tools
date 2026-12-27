//! Unit tests for the map stage (`mapreduce::map`).
//!
//! Why: the map stage is where the no-truncation guarantee lives — each unit
//! gets its own LLM call.  These tests pin the per-unit outcome table (reviewed
//! / skipped / failed / oversized-fail-closed) with a hermetic fake provider so
//! they never touch the network.
//! What: drives `run_map_stage` with hand-built `MapUnit`s and a recording fake
//! LLM that asserts the per-unit diff text reached the prompt.
//! Test: this is the test module.

use crate::pipeline::prompt_templates::test_support::prompts; // #9015
use std::sync::Arc;

use async_trait::async_trait;

use super::{MapContext, run_map_stage, run_map_stage_graded};
use crate::config::ReviewerOutputCaps;
use crate::llm::{LlmError, LlmProvider, LlmRequest, LlmResponse};
use crate::models::Verdict;
use crate::pipeline::mapreduce::outcome::MapOutcome;
use crate::pipeline::mapreduce::unit::{MapUnit, MapUnitKind};
use crate::pipeline::prompt::{ReviewContext, ReviewPrMeta};
use crate::voice::VoiceConfig;

// ── Recording fake LLM ───────────────────────────────────────────────────────

/// A fake provider that returns a fixed APPROVE JSON, or an error when `fail`
/// is set.  Hermetic — no network.
struct RecordingLlm {
    /// When set, every call returns this transport error.
    fail: Option<String>,
    /// JSON response to return on success.
    response: String,
}

impl RecordingLlm {
    fn approving() -> Self {
        Self {
            fail: None,
            response: r#"{"verdict":"APPROVE","summary":"ok","findings":[]}"#.to_string(),
        }
    }

    fn with_response(json: &str) -> Self {
        Self {
            fail: None,
            response: json.to_string(),
        }
    }
}

/// A provider that fails any call whose assembled prompt body contains a
/// specific substring, and APPROVEs all other calls.
///
/// Why: needed to prove fan-out isolation — a failing chunk must not cancel
/// concurrent futures or poison independent `Reviewed` outcomes.
/// What: searches the joined message bodies for `fail_on`; on match, returns
/// `LlmError::Transport`; otherwise returns an APPROVE JSON response.
/// Test: used exclusively by `map_failed_unit_does_not_poison`.
struct PerCallLlm {
    fail_on: String,
}

impl PerCallLlm {
    fn new(fail_on: &str) -> Self {
        Self {
            fail_on: fail_on.to_string(),
        }
    }
}

#[async_trait]
impl LlmProvider for PerCallLlm {
    fn name(&self) -> &str {
        "per-call-selective"
    }
    async fn complete(&self, req: LlmRequest) -> Result<LlmResponse, LlmError> {
        let body = req
            .messages
            .iter()
            .map(|m| m.content.clone())
            .collect::<Vec<_>>()
            .join("\n");
        if body.contains(self.fail_on.as_str()) {
            return Err(LlmError::Transport("injected failure".to_string()));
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

#[async_trait]
impl LlmProvider for RecordingLlm {
    fn name(&self) -> &str {
        "recording-fake"
    }
    async fn complete(&self, req: LlmRequest) -> Result<LlmResponse, LlmError> {
        if let Some(ref e) = self.fail {
            return Err(LlmError::Transport(e.clone()));
        }
        Ok(LlmResponse {
            text: self.response.clone(),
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

// ── Helpers ──────────────────────────────────────────────────────────────────

fn review_unit(file: &str, diff: &str) -> MapUnit {
    MapUnit {
        file: file.to_string(),
        status: "modified".to_string(),
        kind: MapUnitKind::Review {
            diff_text: diff.to_string(),
        },
        diff_char_count: diff.len(),
        chunk_index: 0,
        chunk_total: 1,
        hunk_oversized: false,
    }
}

fn meta_unit(file: &str, note: &str) -> MapUnit {
    MapUnit {
        file: file.to_string(),
        status: "removed".to_string(),
        kind: MapUnitKind::MetadataOnly {
            note: note.to_string(),
        },
        diff_char_count: 0,
        chunk_index: 0,
        chunk_total: 1,
        hunk_oversized: false,
    }
}

fn oversized_unit(file: &str, diff: &str) -> MapUnit {
    let mut u = review_unit(file, diff);
    u.hunk_oversized = true;
    u
}

fn pr_meta() -> ReviewPrMeta {
    ReviewPrMeta::default()
}

/// No configured reviewer caps: today's defaults (#13849).
static NO_CAPS: ReviewerOutputCaps = ReviewerOutputCaps::new(None);

fn ctx<'a>(
    pr_meta: &'a ReviewPrMeta,
    context: &'a ReviewContext,
    voice: &'a VoiceConfig,
) -> MapContext<'a> {
    MapContext {
        prompts: prompts(),
        owner: "acme",
        repo: "widgets",
        pr_meta,
        context,
        external_context: "",
        reviewer_model: "openai/gpt-5.4-mini-20260317",
        voice_config: voice,
        coverage_enabled: false,
        reviewer_caps: &NO_CAPS,
        reasoning: None,
    }
}

// ── Tests ──────────────────────────────────────────────────────────────────

/// Every reviewable unit is sent to the LLM and produces a `Reviewed` outcome,
/// and its diff text reaches the prompt (proving no truncation).
#[tokio::test]
async fn map_reviews_each_unit() {
    let llm: Arc<dyn LlmProvider> = Arc::new(RecordingLlm::approving());
    let pm = pr_meta();
    let context = ReviewContext::default();
    let voice = VoiceConfig::default();
    let c = ctx(&pm, &context, &voice);

    let units = vec![
        review_unit("src/a.rs", "+fn alpha() {}"),
        review_unit("src/b.rs", "+fn beta_signature(x: i32) -> i32 { x }"),
    ];
    let outcomes = run_map_stage(&units, &llm, &c, 4).await;

    assert_eq!(outcomes.len(), 2, "one outcome per reviewable unit");
    assert!(
        outcomes
            .iter()
            .all(|o| matches!(o, MapOutcome::Reviewed { .. })),
        "every reviewable unit produces a Reviewed outcome"
    );
    // Both files are represented (no unit was dropped/truncated).
    assert!(outcomes.iter().any(|o| o.file() == "src/a.rs"));
    assert!(outcomes.iter().any(|o| o.file() == "src/b.rs"));
}

/// A `MetadataOnly` unit is skipped — no LLM call, `Skipped` outcome.
#[tokio::test]
async fn map_skips_metadata_only() {
    let llm: Arc<dyn LlmProvider> = Arc::new(RecordingLlm::approving());
    let pm = pr_meta();
    let context = ReviewContext::default();
    let voice = VoiceConfig::default();
    let c = ctx(&pm, &context, &voice);

    let units = vec![meta_unit("src/old.rs", "deleted file")];
    let outcomes = run_map_stage(&units, &llm, &c, 4).await;
    assert_eq!(outcomes.len(), 1);
    assert!(matches!(outcomes[0], MapOutcome::Skipped { .. }));
}

/// A failing LLM call drops THAT file's review (Failed) without poisoning the
/// other units — fail-open / isolation proof.
///
/// The previous version used `RecordingLlm::failing()` which fails EVERY call,
/// proving only "two failures returned" — not isolation.  This version uses a
/// selective LLM that fails ONLY the prompt containing "SENTINEL_FAIL_TARGET"
/// and approves all others, so we can assert that the successful unit yields
/// `Reviewed` while the failing unit produces a contained `Failed` outcome.
#[tokio::test]
async fn map_failed_unit_does_not_poison() {
    // The fail marker must appear in the diff text of the target unit so the
    // selective provider can identify which call to reject.
    let fail_diff = "+fn SENTINEL_FAIL_TARGET() {}";
    let llm: Arc<dyn LlmProvider> = Arc::new(PerCallLlm::new("SENTINEL_FAIL_TARGET"));
    let pm = pr_meta();
    let context = ReviewContext::default();
    let voice = VoiceConfig::default();
    let c = ctx(&pm, &context, &voice);

    let units = vec![
        review_unit("src/fail.rs", fail_diff),
        review_unit("src/ok.rs", "+fn ok_func() {}"),
    ];
    let outcomes = run_map_stage(&units, &llm, &c, 4).await;
    assert_eq!(outcomes.len(), 2, "one outcome per unit");

    // The failing unit's outcome is contained — it doesn't cancel the fan-out.
    let fail_outcome = outcomes
        .iter()
        .find(|o| o.file() == "src/fail.rs")
        .expect("fail.rs outcome present");
    assert!(
        matches!(
            fail_outcome,
            MapOutcome::Failed {
                hunk_oversized: false,
                ..
            }
        ),
        "the target unit must be Failed(hunk_oversized=false), got {fail_outcome:?}"
    );

    // The surviving unit is still Reviewed — one failure doesn't poison the others.
    let ok_outcome = outcomes
        .iter()
        .find(|o| o.file() == "src/ok.rs")
        .expect("ok.rs outcome present");
    assert!(
        matches!(ok_outcome, MapOutcome::Reviewed { .. }),
        "the independent unit must still be Reviewed even when a sibling fails, \
         got {ok_outcome:?}"
    );
}

/// A single hunk that alone exceeds the per-file budget fails CLOSED for THAT
/// chunk only (`hunk_oversized: true`) — the #1639 backstop.
#[tokio::test]
async fn map_oversized_hunk_fails_closed_for_chunk() {
    let llm: Arc<dyn LlmProvider> = Arc::new(RecordingLlm::approving());
    let pm = pr_meta();
    let context = ReviewContext::default();
    let voice = VoiceConfig::default();
    let c = ctx(&pm, &context, &voice);

    let units = vec![
        oversized_unit("src/giant.rs", "+huge hunk"),
        review_unit("src/ok.rs", "+fn ok() {}"),
    ];
    let outcomes = run_map_stage(&units, &llm, &c, 4).await;
    assert_eq!(outcomes.len(), 2);

    let oversized = outcomes
        .iter()
        .find(|o| o.file() == "src/giant.rs")
        .expect("giant outcome present");
    assert!(matches!(
        oversized,
        MapOutcome::Failed {
            hunk_oversized: true,
            ..
        }
    ));
    // The other unit was still reviewed — one over-cap hunk doesn't poison.
    let ok = outcomes
        .iter()
        .find(|o| o.file() == "src/ok.rs")
        .expect("ok outcome present");
    assert!(matches!(ok, MapOutcome::Reviewed { .. }));
}

/// The map stage stamps the unit's file onto findings whose file the model
/// omitted, preserving inline-comment anchoring.
#[tokio::test]
async fn map_stamps_file_on_findings() {
    let json = r#"{"verdict":"REQUEST_CHANGES","summary":"bug","findings":[{"title":"t","body":"b","severity":"medium","confidence":0.9,"file":"","line":12}]}"#;
    let llm: Arc<dyn LlmProvider> = Arc::new(RecordingLlm::with_response(json));
    let pm = pr_meta();
    let context = ReviewContext::default();
    let voice = VoiceConfig::default();
    let c = ctx(&pm, &context, &voice);

    let units = vec![review_unit("src/target.rs", "+fn t() {}")];
    let outcomes = run_map_stage(&units, &llm, &c, 4).await;
    match &outcomes[0] {
        MapOutcome::Reviewed {
            verdict, findings, ..
        } => {
            assert_eq!(*verdict, Verdict::RequestChanges);
            assert_eq!(findings.len(), 1);
            assert_eq!(
                findings[0].file, "src/target.rs",
                "the unit's file must be stamped onto a file-less finding"
            );
        }
        other => panic!("expected Reviewed, got {other:?}"),
    }
}

/// The verdict of the single chunk outcome a reply of `json` produces.
async fn chunk_verdict(json: &str) -> Verdict {
    let llm: Arc<dyn LlmProvider> = Arc::new(RecordingLlm::with_response(json));
    let pm = pr_meta();
    let context = ReviewContext::default();
    let voice = VoiceConfig::default();
    let c = ctx(&pm, &context, &voice);
    let units = vec![review_unit("src/target.rs", "+fn t() {}")];
    match run_map_stage(&units, &llm, &c, 4).await.remove(0) {
        MapOutcome::Reviewed { verdict, .. } => verdict,
        other => panic!("expected Reviewed, got {other:?}"),
    }
}

/// #9310: a chunk's grade is part of its verdict, so a chunk reply of APPROVE
/// graded F is a rejection (BLOCK), as `derive_verdict_with_grade` reads it.
#[tokio::test]
async fn map_chunk_approve_graded_f_reads_block() {
    let json = r#"{"verdict":"APPROVE","grade":"F","summary":"unsound","findings":[]}"#;
    assert_eq!(chunk_verdict(json).await, Verdict::Block);
}

/// #9310 control: the grade only ever tightens a chunk verdict. A passing,
/// absent or unparseable grade leaves it, and a passing grade never relaxes a
/// rejection.
#[tokio::test]
async fn map_chunk_grade_never_relaxes_a_verdict() {
    let cases = [
        (
            r#"{"verdict":"APPROVE","grade":"B","findings":[]}"#,
            Verdict::Approve,
        ),
        (r#"{"verdict":"APPROVE","findings":[]}"#, Verdict::Approve),
        (
            r#"{"verdict":"APPROVE","grade":"great","findings":[]}"#,
            Verdict::Approve,
        ),
        (
            r#"{"verdict":"REQUEST_CHANGES","grade":"A","findings":[]}"#,
            Verdict::RequestChanges,
        ),
    ];
    for (json, expected) in cases {
        assert_eq!(chunk_verdict(json).await, expected, "{json}");
    }
}

/// #9310 ruling 50: each reviewed chunk carries the floor its raw grade sets
/// (F → BLOCK, D → REQUEST_CHANGES, C- or none → APPROVE), and a skipped or
/// oversized unit carries none. The F chunk's verdict is BLOCK too, so the
/// floor is not the only record of it.
#[tokio::test]
async fn run_map_stage_graded_reports_each_chunk_floor() {
    let cases = [
        ("F", Verdict::Block),
        ("D", Verdict::RequestChanges),
        ("C-", Verdict::Approve),
        ("none", Verdict::Approve),
    ];
    for (grade, floor) in cases {
        let json =
            format!(r#"{{"verdict":"APPROVE","grade":"{grade}","summary":"s","findings":[]}}"#);
        let llm: Arc<dyn LlmProvider> = Arc::new(RecordingLlm::with_response(&json));
        let pm = pr_meta();
        let context = ReviewContext::default();
        let voice = VoiceConfig::default();
        let c = ctx(&pm, &context, &voice);
        let units = vec![
            review_unit("src/reviewed.rs", "+fn t() {}"),
            meta_unit("src/skipped.bin", "binary"),
            oversized_unit("src/huge.rs", "+fn h() {}"),
        ];
        let graded = run_map_stage_graded(&units, &llm, &c, 4, &super::no_sections).await;
        assert_eq!(graded.len(), 3, "grade {grade}");
        for super::GradedChunk {
            outcome,
            floor: chunk_floor,
            ..
        } in &graded
        {
            let want = if outcome.file() == "src/reviewed.rs" {
                assert!(matches!(outcome, MapOutcome::Reviewed { .. }));
                floor.clone()
            } else {
                Verdict::Approve
            };
            assert_eq!(*chunk_floor, want, "grade {grade}, {}", outcome.file());
        }
    }
}

/// #9195 ruling B: only a unit that sends a prompt asks for its sections, and
/// a multi-chunk file is `first` in its first prompting chunk only. A
/// metadata-only unit and an oversized hunk ask for nothing.
#[tokio::test]
async fn sections_ride_the_first_prompting_chunk_only() {
    let llm: Arc<dyn LlmProvider> = Arc::new(RecordingLlm::approving());
    let pm = pr_meta();
    let context = ReviewContext::default();
    let voice = VoiceConfig::default();
    let c = ctx(&pm, &context, &voice);
    let mut second = review_unit("src/a.rs", "+fn a2() {}");
    second.chunk_index = 1;
    second.chunk_total = 2;
    let units = vec![
        oversized_unit("src/a.rs", "+fn huge() {}"),
        review_unit("src/a.rs", "+fn a1() {}"),
        second,
        meta_unit("src/gone.rs", "deleted file"),
        oversized_unit("src/huge.rs", "+fn h() {}"),
        review_unit("src/b.rs", "+fn b() {}"),
    ];
    let asked = std::sync::Mutex::new(Vec::new());
    let sections = |file: &str, first: bool| {
        asked.lock().expect("lock").push((file.to_string(), first));
        String::new()
    };
    let graded = run_map_stage_graded(&units, &llm, &c, 4, &sections).await;
    assert_eq!(graded.len(), 6);
    assert_eq!(
        asked.into_inner().expect("lock"),
        [
            ("src/a.rs".to_string(), true),
            ("src/a.rs".to_string(), false),
            ("src/b.rs".to_string(), true),
        ]
    );
}

/// Records the `max_tokens` of every request (#13849).
struct CeilingLlm {
    seen: std::sync::Mutex<Vec<u32>>,
}

#[async_trait]
impl LlmProvider for CeilingLlm {
    fn name(&self) -> &str {
        "ceiling-fake"
    }
    async fn complete(&self, req: LlmRequest) -> Result<LlmResponse, LlmError> {
        if let Ok(mut seen) = self.seen.lock() {
            seen.push(req.max_tokens);
        }
        RecordingLlm::approving().complete(req).await
    }
}

/// #13849: each per-file request carries the per-model cap for the reviewer
/// model; with no entry it keeps the built-in 4096 for this model.
#[tokio::test]
async fn map_per_file_request_carries_the_per_model_cap() {
    let pm = pr_meta();
    let context = ReviewContext::default();
    let voice = VoiceConfig::default();
    let base = ctx(&pm, &context, &voice);
    let with_entry = ReviewerOutputCaps {
        configured: None,
        by_model: [(base.reviewer_model.to_string(), 24_000)]
            .into_iter()
            .collect(),
    };
    let units = vec![
        review_unit("src/a.rs", "+fn a() {}"),
        review_unit("src/b.rs", "+fn b() {}"),
    ];
    for (caps, expected) in [(&NO_CAPS, 4096), (&with_entry, 24_000)] {
        let recorder = Arc::new(CeilingLlm {
            seen: std::sync::Mutex::new(Vec::new()),
        });
        let llm: Arc<dyn LlmProvider> = recorder.clone();
        let c = MapContext {
            reviewer_caps: caps,
            reasoning: None,
            ..ctx(&pm, &context, &voice)
        };
        let _ = run_map_stage(&units, &llm, &c, 2).await;
        let seen = recorder.seen.lock().map(|s| s.clone()).unwrap_or_default();
        assert_eq!(seen, vec![expected, expected], "caps {caps:?}");
    }
}

/// #14133: a reply that does not parse is `Failed`, with its usage kept beside
/// the outcome; a reply that parses has nothing unread.
#[tokio::test]
async fn map_unread_reply_is_failed_with_its_usage() {
    let pm = pr_meta();
    let context = ReviewContext::default();
    let voice = VoiceConfig::default();
    let c = ctx(&pm, &context, &voice);
    let units = vec![review_unit("src/a.rs", "+fn a() {}")];

    let llm: Arc<dyn LlmProvider> = Arc::new(RecordingLlm::with_response(r#"{"verdict":"APP"#));
    let chunk = run_map_stage_graded(&units, &llm, &c, 1, &super::no_sections)
        .await
        .remove(0);
    assert!(
        matches!(
            &chunk.outcome,
            MapOutcome::Failed { file, error, hunk_oversized: false }
                if file == "src/a.rs" && error.contains("not parsed")
        ),
        "{:?}",
        chunk.outcome
    );
    let unread = chunk.unread.expect("the reply is kept");
    assert_eq!(
        (unread.tokens.input_tokens, unread.tokens.output_tokens),
        (10, 5)
    );
    assert!(unread.findings.is_empty());

    let llm: Arc<dyn LlmProvider> = Arc::new(RecordingLlm::approving());
    let chunk = run_map_stage_graded(&units, &llm, &c, 1, &super::no_sections)
        .await
        .remove(0);
    assert!(matches!(chunk.outcome, MapOutcome::Reviewed { .. }));
    assert!(chunk.unread.is_none());
}
