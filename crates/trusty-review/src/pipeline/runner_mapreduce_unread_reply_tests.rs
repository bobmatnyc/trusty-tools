//! Map-reduce regressions for #14133: a file whose reply was cut off or did
//! not parse is not reviewed, and the review says so.
//!
//! Why: such a file counted as reviewed, so the review was not marked partial
//! and could end as a clean APPROVE.
//! What: drives `run_review` over `chunked_diff` (one chunk per file, every
//! chunk within budget, so nothing else can make the run partial).
//! [`CutReviewer`] answers chosen files with chosen replies, the rest with a
//! clean APPROVE, and synthesis with APPROVE graded A. No network.
//! Test: this module.

use super::*;
use crate::models::VerdictStatus;

// #14133: what the webhook drain does with such a review.
#[path = "runner_mapreduce_drain_tests.rs"]
mod drain;

/// A clean per-file reply.
const CLEAN: &str = r#"{"verdict":"APPROVE","summary":"ok","findings":[]}"#;

/// A structured reply cut off inside its findings array.
const CUT: &str = r#"{"verdict":"APPROVE","summary":"ok","findings":[{"title":"iss"#;

/// The cost of every fake call; a sum of these is exact in `f64`.
const CALL_COST: f64 = 0.25;

/// Answers file `src/mr{n}.rs` with the `(reply, finish_reason)` that `replies`
/// pairs with `n`, and records every prompt.
struct CutReviewer {
    replies: Vec<(usize, String, &'static str)>,
    prompts: Mutex<Vec<String>>,
}

impl CutReviewer {
    fn new(replies: Vec<(usize, String, &'static str)>) -> Arc<Self> {
        Arc::new(Self {
            replies,
            prompts: Mutex::new(Vec::new()),
        })
    }

    fn calls(&self) -> usize {
        self.prompts.lock().expect("lock").len()
    }

    fn synthesis_calls(&self) -> usize {
        let prompts = self.prompts.lock().expect("lock");
        prompts.iter().filter(|p| is_synthesis(p)).count()
    }
}

/// Whether `prompt` is the synthesis call's.
fn is_synthesis(prompt: &str) -> bool {
    prompt.contains("## PR under review")
}

#[async_trait]
impl LlmProvider for CutReviewer {
    fn name(&self) -> &str {
        "cut-reviewer"
    }
    async fn complete(&self, req: LlmRequest) -> Result<LlmResponse, LlmError> {
        let body: String = req.messages.iter().map(|m| m.content.as_str()).collect();
        let (text, finish) = if is_synthesis(&body) {
            let approve = r#"{"verdict":"APPROVE","grade":"A","summary":"all good."}"#;
            (approve.to_string(), "stop")
        } else {
            self.replies
                .iter()
                .find(|(n, ..)| body.contains(&format!("b/src/mr{n}.rs")))
                .map_or_else(
                    || (CLEAN.to_string(), "stop"),
                    |(_, reply, finish)| (reply.clone(), *finish),
                )
        };
        self.prompts.lock().expect("lock").push(body);
        Ok(LlmResponse {
            text,
            model: req.model.clone(),
            input_tokens: 10,
            output_tokens: 400,
            latency_ms: 1,
            cost_usd: Some(CALL_COST),
            finish_reason: Some(finish.to_string()),
            ..Default::default()
        })
    }
}

/// Review `chunked_diff` with `reviewer` and a verifier that confirms every
/// finding.
async fn run(reviewer: &Arc<CutReviewer>) -> crate::models::ReviewResult {
    let (source, _tmp) = local_source(&chunked_diff());
    let llm: Arc<dyn LlmProvider> = reviewer.clone();
    run_review(
        &ReviewConfig::load(None),
        input(source),
        confirmed_deps(llm),
    )
    .await
}

/// The same reply for every file.
fn every_file(reply: impl Fn(usize) -> String, finish: &'static str) -> Arc<CutReviewer> {
    CutReviewer::new((0..CHUNK_FILES).map(|n| (n, reply(n), finish)).collect())
}

/// A complete reply for file `n`: REQUEST_CHANGES graded D, with one Medium
/// finding that quotes line 5.
fn rejecting_reply(n: usize) -> String {
    serde_json::json!({
        "verdict": "REQUEST_CHANGES",
        "grade": "D",
        "summary": "one issue",
        "findings": [{
            "title": format!("issue in mr{n}"),
            "body": format!("`let v_{n}_5 = compute_{n}(5)` discards an error."),
            "severity": "medium",
            "confidence": 0.95,
            "file": format!("src/mr{n}.rs"),
            "line": 5,
        }],
    })
    .to_string()
}

/// Assert the run is partial and that both the body and the error name file 1
/// and no other file.
fn assert_partial_naming_only_file_1(result: &crate::models::ReviewResult, why: &str) {
    assert_eq!(result.status, ReviewStatus::Degraded, "{why}: {result:?}");
    let error = result.error.as_deref().unwrap_or_default();
    assert!(error.contains("coverage partial"), "{why}: {error}");
    assert!(result.review_body.contains("Coverage notice"), "{why}");
    let notice = result
        .review_body
        .lines()
        .find(|l| l.contains("Coverage notice"))
        .unwrap_or_default();
    for text in [error, notice] {
        assert!(text.contains("src/mr1.rs"), "{why}: {text}");
        assert!(!text.contains("src/mr0.rs"), "{why}: {text}");
    }
}

/// #14133: one file's reply is unreadable while every other file and synthesis
/// approve. The review is partial, names the file, and is not a clean APPROVE.
#[tokio::test]
async fn mapreduce_one_unread_reply_is_partial_and_never_a_clean_approve() {
    let cases = [
        ("cut off at the cap", CUT, "length"),
        ("cut off, no length reason", CUT, "stop"),
        ("prose", "I approve this file.", "stop"),
        ("blank", "", "stop"),
        (
            "unreadable verdict",
            r#"{"verdict":"MAYBE","summary":"?","findings":[]}"#,
            "stop",
        ),
    ];
    for (why, reply, finish) in cases {
        let reviewer = CutReviewer::new(vec![(1, reply.to_string(), finish)]);
        let result = run(&reviewer).await;
        assert_eq!(
            result.verdict,
            Verdict::ApproveWithReservations,
            "{why}: a partial review must not approve: {result:?}"
        );
        assert_partial_naming_only_file_1(&result, why);
    }
}

/// #14133: no file's reply can be read. The review is UNKNOWN, names every
/// file, and a synthesis APPROVE cannot replace that.
#[tokio::test]
async fn mapreduce_every_reply_unread_is_unknown_naming_every_file() {
    let reviewer = every_file(|_| CUT.to_string(), "length");
    let result = run(&reviewer).await;
    assert_eq!(result.verdict, Verdict::Unknown, "{result:?}");
    assert_eq!(result.status, ReviewStatus::Degraded);
    assert_eq!(result.verdict_status, Some(VerdictStatus::ParseFailed));
    assert_eq!(result.grade, None);
    let error = result.error.as_deref().unwrap_or_default();
    for n in 0..CHUNK_FILES {
        assert!(error.contains(&format!("src/mr{n}.rs")), "{error}");
    }
    assert_eq!(
        reviewer.synthesis_calls(),
        0,
        "synthesis has nothing to judge, so it is not paid for"
    );
}

/// #14133: unread replies were paid for, so the token and cost totals count
/// them, both beside reviewed files and when every file is affected.
#[tokio::test]
async fn mapreduce_unread_replies_still_count_toward_cost() {
    for reviewer in [
        CutReviewer::new(vec![(1, CUT.to_string(), "length")]),
        every_file(|_| CUT.to_string(), "length"),
    ] {
        let result = run(&reviewer).await;
        let calls = reviewer.calls();
        assert!(calls >= CHUNK_FILES, "{calls}");
        assert_eq!(result.cost_estimate_usd, Some(calls as f64 * CALL_COST));
        assert_eq!(result.output_tokens as usize, calls * 400);
        assert_eq!(result.input_tokens as usize, calls * 10);
    }
}

/// #14133: a reply that ended at the output cap but still parses is not a
/// complete review of its file, yet its finding is posted and its rejection
/// stands.
#[tokio::test]
async fn mapreduce_capped_reply_that_parses_keeps_its_finding_and_is_partial() {
    let reviewer = CutReviewer::new(vec![(1, rejecting_reply(1), "max_tokens")]);
    let result = run(&reviewer).await;
    let files: Vec<&str> = result.findings.iter().map(|f| f.file.as_str()).collect();
    assert_eq!(files, ["src/mr1.rs"], "{:?}", result.withheld_findings);
    assert!(
        matches!(result.verdict, Verdict::RequestChanges | Verdict::Block),
        "{result:?}"
    );
    assert_partial_naming_only_file_1(&result, "capped but parsed");
}

/// #14133: when every reply ended at the cap the review is UNKNOWN, and the
/// findings those replies held stay in the review record.
#[tokio::test]
async fn mapreduce_every_reply_capped_records_the_readable_findings() {
    let reviewer = every_file(rejecting_reply, "length");
    let result = run(&reviewer).await;
    assert_eq!(result.verdict, Verdict::Unknown, "{result:?}");
    assert!(result.findings.is_empty(), "none was verified");
    let mut kept: Vec<&str> = result
        .withheld_findings
        .iter()
        .map(|w| w.finding.file.as_str())
        .collect();
    kept.sort_unstable();
    assert_eq!(
        kept,
        ["src/mr0.rs", "src/mr1.rs", "src/mr2.rs", "src/mr3.rs"]
    );
    assert_eq!(
        result.withheld_by_reason.get("incomplete_reply").copied(),
        Some(CHUNK_FILES)
    );
}
