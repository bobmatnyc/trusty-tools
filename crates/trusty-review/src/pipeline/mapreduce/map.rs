//! Map stage — bounded-parallel per-file LLM reviews (Phase 3, #1643 / #680).
//!
//! Why: the unified path sends one truncated diff to a single LLM call, dropping
//! trailing files.  The map stage instead reviews EACH `MapUnit` (one file, or a
//! whole-hunk sub-chunk of an oversized file) with its OWN LLM call, so no
//! changed code is ever invisible — the exact failure mode from #1638 (a changed
//! `build(…, null)` signature near the end of a large diff).
//!
//! What: `run_map_stage` fans the units out over `buffer_unordered(concurrency)`
//! (the same bounded pattern as the verify round, `verify.rs:142`), builds each
//! call's prompt with the SAME `build_review_prompt_with_coverage` the unified
//! path uses (so `parse_review_response` works unchanged), and collects one
//! `MapOutcome` per unit.  Failures are fail-OPEN: a failed unit becomes
//! `MapOutcome::Failed` (its file's review is dropped, recorded in stats) rather
//! than poisoning the whole review.  A reply that was cut off or did not parse is
//! `Failed` too (#14133); what it cost and any finding it held travel beside the
//! outcome in `UnreadReply`.  A single hunk that alone exceeds the budget
//! (`hunk_oversized`) is the pathological #1639 case — it is failed-closed for
//! that chunk ONLY.
//!
//! Test: `mapreduce/map_tests.rs`.

use std::{collections::HashSet, sync::Arc};

use futures_util::stream::{self, StreamExt};
use tracing::{debug, warn};

use crate::{
    config::ReviewerOutputCaps,
    llm::{LlmProvider, LlmRequest, LlmResponse, reasoning::ReasoningSetting},
    models::{Finding, Verdict},
    pipeline::{
        letter_grade::grade_floor, // #9310 ruling 50: a chunk's grade floor
        parser::{ParsedReview, parse_review_reply}, // #9310: tool-call replies parse their input only
        prompt::{ReviewContext, ReviewPrMeta, build_review_prompt_with_sections},
        prompt_templates::ReviewerPrompts,
        reply_shape::describe_reply,
        runner::is_truncated,           // #14133
        verdict_status::judged_verdict, // #9310: a chunk's grade floors its verdict
    },
    voice::VoiceConfig,
};

use super::outcome::{MapOutcome, TokenUsage};
use super::unit::{MapUnit, MapUnitKind};

/// Borrowed inputs shared across every map-stage LLM call.
///
/// Why: each per-file call reuses the SAME PR metadata, code-search context,
/// model id, and voice config as the unified path — only the diff text differs
/// per unit.  Bundling the shared borrows into one struct keeps `run_map_stage`'s
/// signature small and avoids threading eight arguments through the fan-out.
/// What: all fields are borrows into the runner's owned values; the struct is
/// `Copy`-cheap to clone for each task because it holds references.
/// Test: constructed in `map_tests.rs`.
pub struct MapContext<'a> {
    /// The reviewer system prompts (#9015: read from content, not compiled in).
    pub prompts: &'a ReviewerPrompts,
    /// GitHub org (passed through to the prompt builder).
    pub owner: &'a str,
    /// GitHub repo.
    pub repo: &'a str,
    /// PR metadata (title/body/author/url) — same for every chunk.
    pub pr_meta: &'a ReviewPrMeta,
    /// Code-search / analyze context — same for every chunk (PR-level slice).
    pub context: &'a ReviewContext,
    /// External (JIRA/Confluence) context markdown — same for every chunk.
    pub external_context: &'a str,
    /// Reviewer model id (may carry a routing prefix; prompt builder strips it).
    pub reviewer_model: &'a str,
    /// Layered voice config — same for every chunk.
    pub voice_config: &'a VoiceConfig,
    /// Whether coverage-gating prompt language is enabled.
    pub coverage_enabled: bool,
    /// Configured reviewer output caps (#13226, #13849).
    pub reviewer_caps: &'a ReviewerOutputCaps,
    /// The reviewer's checked reasoning setting (#13849), sent on every
    /// per-file call and on synthesis; `None` sends none.
    pub reasoning: Option<ReasoningSetting>,
}

/// Review every `MapUnit` and return one `MapOutcome` per unit.
///
/// Why: this is the core of the no-truncation guarantee — each unit's diff text
/// is bounded to the per-file budget by the splitter, so every changed line
/// reaches a reviewer.  Bounded concurrency caps cost / rate-limit pressure.
/// What:
///   - `MetadataOnly` units → `Skipped` (no LLM call).
///   - `Review` units with `hunk_oversized` → `Failed { hunk_oversized: true }`
///     (the #1639 pathological single-hunk-over-cap case; failed-closed for that
///     chunk only so it never poisons the rest of the review).
///   - other `Review` units → one LLM call; on success `Reviewed`, on transport
///     error `Failed { hunk_oversized: false }` (fail-open, drop that file), and
///     the same for a reply that was cut off or did not parse (#14133).
///
/// Concurrency is bounded by `concurrency` (mirrors `VERIFY_CONCURRENCY`).
/// Per-chunk results are returned in COMPLETION order; the reduce stage sorts
/// deterministically, so order here is not load-bearing.
///
/// Test: `map_reviews_each_unit`, `map_skips_metadata_only`,
/// `map_failed_unit_does_not_poison`, `map_oversized_hunk_fails_closed_for_chunk`.
pub async fn run_map_stage(
    units: &[MapUnit],
    llm: &Arc<dyn LlmProvider>,
    ctx: &MapContext<'_>,
    concurrency: usize,
) -> Vec<MapOutcome> {
    run_map_stage_graded(units, llm, ctx, concurrency, &no_sections)
        .await
        .into_iter()
        .map(|chunk| chunk.outcome)
        .collect()
}

/// One chunk's map-stage result: its outcome, its grade floor (#9310 ruling
/// 50) and the reviewer's non-postable `questions` (#10782).
pub(crate) struct GradedChunk {
    /// The chunk's outcome.
    pub(crate) outcome: MapOutcome,
    /// The chunk's grade floor; APPROVE when no reply graded it.
    pub(crate) floor: Verdict,
    /// #10782: the chunk reply's questions; empty when no reply parsed.
    pub(crate) questions: Vec<String>,
    /// #14133: set when a reply arrived but does not count as a review of the
    /// file; `outcome` is then `Failed`.
    pub(crate) unread: Option<UnreadReply>,
}

/// What a per-file reply that does not count as a review still carries
/// (#14133).
///
/// Why: the file reads `MapOutcome::Failed`, which holds neither cost nor
/// findings, yet the call was paid for and a reply that ended at the output
/// cap can still parse. `MapOutcome` is public, so this travels beside it.
/// What: the reply's verdict, findings and usage. The verdict may tighten the
/// review and never approves it (`reduce::reduce_with_unread`).
/// Test: `mapreduce_unread_replies_still_count_toward_cost`,
/// `mapreduce_capped_reply_that_parses_keeps_its_finding_and_is_partial`.
#[derive(Debug, Clone)]
pub(crate) struct UnreadReply {
    /// The reply's verdict; `Unknown` when it did not parse.
    pub(crate) verdict: Verdict,
    /// Findings read from the reply; empty when it did not parse.
    pub(crate) findings: Vec<Finding>,
    /// The call's token and cost usage.
    pub(crate) tokens: TokenUsage,
}

/// [`run_map_stage`], pairing each outcome with its chunk's grade floor
/// (#9310, owner ruling 50) and questions (#10782).
///
/// Why: the floor must be read from the reviewer's own grade before hygiene
/// relaxes a chunk, and `MapOutcome` is public, so the floor travels beside it.
/// What: `letter_grade::grade_floor` of each `Reviewed` chunk's raw grade;
/// APPROVE (no floor) for a skipped or failed unit. #9197: every chunk prompt
/// carries the caller sections, as the unified prompt does. #9195: `sections`
/// answers per chunk; `first` is true only for a file's first chunk that
/// sends a prompt (ruling B), so a file's text rides one chunk.
/// Test: `run_map_stage_graded_reports_each_chunk_floor`,
/// `mapreduce_chunk_prompts_carry_the_issue_block`.
pub(crate) async fn run_map_stage_graded(
    units: &[MapUnit],
    llm: &Arc<dyn LlmProvider>,
    ctx: &MapContext<'_>,
    concurrency: usize,
    sections: ChunkSections<'_>,
) -> Vec<GradedChunk> {
    let conc = concurrency.max(1);
    debug!(
        units = units.len(),
        concurrency = conc,
        "map stage: starting bounded fan-out"
    );

    // Plan every unit SYNCHRONOUSLY into an owned task — building the
    // `LlmRequest` up front means the async tasks hold no borrows into `ctx`
    // across an await point.  This keeps the fan-out future `Send` for ALL
    // lifetimes (it is `tokio::spawn`-ed by the webhook service), avoiding the
    // higher-ranked-lifetime Send failure that a borrowed `&MapContext` would
    // otherwise introduce.
    // #9195 ruling B: only a unit that sends a prompt asks for sections.
    let mut carried: HashSet<&str> = HashSet::new();
    let tasks: Vec<MapTask> = units
        .iter()
        .map(|u| {
            let extra = if sends_prompt(u) {
                sections(&u.file, carried.insert(u.file.as_str()))
            } else {
                String::new()
            };
            plan_unit(u, ctx, &extra)
        })
        .collect();

    // Tasks that need no LLM call resolve immediately; only `Call` tasks fan out.
    stream::iter(tasks)
        .map(|task| {
            let llm = Arc::clone(llm);
            async move { run_task(task, &llm).await }
        })
        .buffer_unordered(conc)
        .collect::<Vec<GradedChunk>>()
        .await
}

/// What each chunk prompt carries beyond its diff, by `(file, first)` (#9197,
/// #9195).
pub(crate) type ChunkSections<'a> = &'a (dyn Fn(&str, bool) -> String + Sync);

/// No extra section in any chunk prompt.
pub(crate) fn no_sections(_file: &str, _first: bool) -> String {
    String::new()
}

/// Whether `unit` sends a reviewer prompt (#9195 ruling B): a metadata-only
/// unit and an oversized hunk resolve without one.
///
/// Test: `a_unit_without_a_prompt_gets_no_text_and_is_not_used`.
pub(crate) fn sends_prompt(unit: &MapUnit) -> bool {
    !unit.is_metadata_only() && !unit.hunk_oversized
}

/// An owned, borrow-free plan for processing one `MapUnit`.
///
/// Why: pre-computing the per-unit work as an owned value (request + file, or a
/// terminal outcome) removes every borrow from the async fan-out, which is what
/// keeps the spawned review future `Send` for all lifetimes.
/// What: `Resolved` carries an already-decided outcome (metadata-only skip or
/// the #1639 oversized-hunk fail-closed); `Call` carries the built `LlmRequest`
/// and the file path needed to stamp findings + build the outcome.
/// Test: exercised by all `map_*` tests via `run_map_stage`.
enum MapTask {
    /// No LLM call — the outcome is already known.
    Resolved(MapOutcome),
    /// One LLM call is required for `file`; `req` is fully built.
    Call {
        /// File path for this unit (used for findings + the outcome).
        file: String,
        /// The fully-built reviewer request for this unit's diff text.
        req: Box<LlmRequest>,
    },
}

/// Build the owned `MapTask` for a unit (synchronous, borrow-free output).
///
/// Why: see `MapTask` — planning synchronously is what keeps the fan-out `Send`.
/// What: metadata-only → `Resolved(Skipped)`; oversized single hunk →
/// `Resolved(Failed{hunk_oversized:true})` (#1639 backstop); otherwise builds the
/// reviewer prompt and returns `Call`.
/// Test: covered by `map_*` tests.
fn plan_unit(unit: &MapUnit, ctx: &MapContext<'_>, extra_sections: &str) -> MapTask {
    match &unit.kind {
        MapUnitKind::MetadataOnly { note } => MapTask::Resolved(MapOutcome::Skipped {
            file: unit.file.clone(),
            note: note.clone(),
        }),
        MapUnitKind::Review { diff_text } => {
            if unit.hunk_oversized {
                warn!(
                    file = %unit.file,
                    chunk = unit.chunk_index,
                    "map stage: single hunk exceeds per-file budget — failing CLOSED for this chunk only (#1639 backstop)"
                );
                return MapTask::Resolved(MapOutcome::Failed {
                    file: unit.file.clone(),
                    error: format!(
                        "file {} chunk {} is a single hunk larger than the per-file budget; \
                         could not review without truncation",
                        unit.file, unit.chunk_index
                    ),
                    hunk_oversized: true,
                });
            }
            let mut req = build_review_prompt_with_sections(
                ctx.prompts,
                ctx.owner,
                ctx.repo,
                ctx.pr_meta,
                diff_text,
                ctx.context,
                ctx.external_context,
                ctx.reviewer_model,
                ctx.voice_config,
                ctx.coverage_enabled,
                extra_sections,    // #9197
                ctx.reviewer_caps, // #13226, #13849
            );
            req.reasoning = ctx.reasoning; // #13849
            MapTask::Call {
                file: unit.file.clone(),
                req: Box::new(req),
            }
        }
    }
}

/// Execute one planned `MapTask`, producing its `MapOutcome` and the chunk's
/// grade floor (#9310 ruling 50; APPROVE when no reply graded it).
///
/// Why: the async half of the split — it only owns the task and a cloned `Arc`,
/// so it holds no borrows across the LLM await.
/// What: `Resolved` returns its outcome directly; `Call` issues the LLM request,
/// parses the response (stamping the unit's file onto file-less findings so
/// inline anchoring is preserved, and folding the chunk's grade into its
/// verdict), and fail-OPENs a transport error to `Failed`. #14133: a reply
/// [`unread_reason`] names is `Failed` too, with its contents in `unread`.
/// Test: covered by all `map_*` tests; the grade fold by
/// `map_chunk_approve_graded_f_reads_block`; the floor by
/// `run_map_stage_graded_reports_each_chunk_floor`.
async fn run_task(task: MapTask, llm: &Arc<dyn LlmProvider>) -> GradedChunk {
    let (file, req) = match task {
        MapTask::Resolved(outcome) => return GradedChunk::ungraded(outcome),
        MapTask::Call { file, req } => (file, *req),
    };
    let max_tokens = req.max_tokens; // #14133: read before the request is moved

    match llm.complete(req).await {
        Ok(resp) => {
            let parsed = parse_review_reply(&resp);
            if parsed.is_fail_safe {
                // #9310: record the unparsed chunk reply's shape; the raw text is not kept.
                warn!(
                    file = %file,
                    reason = ?parsed.fail_safe_reason,
                    shape = %describe_reply(&resp),
                    "map stage: chunk review not parsed — fail-safe UNKNOWN"
                );
            }
            let incomplete = unread_reason(&parsed, &resp, max_tokens); // #14133
            debug!(
                file = %file,
                verdict = %parsed.verdict,
                findings = parsed.findings.len(),
                unread = ?incomplete,
                "map stage: chunk reply received"
            );
            let findings: Vec<Finding> = parsed
                .findings
                .into_iter()
                .map(|mut f| {
                    if f.file.trim().is_empty() || f.file == "unknown" {
                        f.file = file.clone();
                    }
                    f
                })
                .collect();
            // #9310: fold the chunk grade into its verdict before hygiene runs,
            // so a wiped chunk carries the grade-floored verdict.
            let verdict = judged_verdict(parsed.verdict, parsed.grade.as_deref(), None);
            let floor = grade_floor(parsed.grade.as_deref()); // #9310 ruling 50: the raw grade
            // Capture this chunk's token/cost telemetry so the reduce stage
            // can sum it into the aggregate the shallow-review heuristic
            // reads (#1885) — the unified path gets these off its single call.
            let tokens = TokenUsage::of_response(&resp);
            // #14133: an incomplete reply leaves its file not reviewed.
            let (outcome, unread) = match incomplete {
                Some(error) => (
                    MapOutcome::Failed {
                        file,
                        error,
                        hunk_oversized: false,
                    },
                    Some(UnreadReply {
                        verdict,
                        findings,
                        tokens,
                    }),
                ),
                None => (
                    MapOutcome::Reviewed {
                        file,
                        verdict,
                        findings,
                        tokens,
                    },
                    None,
                ),
            };
            GradedChunk {
                outcome,
                floor,
                questions: parsed.questions, // #10782
                unread,
            }
        }
        Err(e) => {
            // Fail-OPEN: one chunk's transport error drops that file's review and
            // is recorded, but the rest of the map stage proceeds.  The reduce
            // stage flags partial coverage.
            warn!(
                file = %file,
                error = %e,
                "map stage: chunk LLM call failed — dropping this file's review (fail-open)"
            );
            let outcome = MapOutcome::Failed {
                file,
                error: format!("LLM error: {e}"),
                hunk_oversized: false,
            };
            GradedChunk::ungraded(outcome)
        }
    }
}

/// Why a per-file reply does not count as a review of its file, or `None` when
/// it does (#14133).
///
/// What: a reply that ended at the output cap (`runner::is_truncated`, the
/// unified path's #1241 test), even when it still parses, since findings after
/// the cut are missing; a reply the parser failed closed on; and a reply whose
/// verdict reads UNKNOWN, which assessed nothing.
/// Test: `map_unread_reply_is_failed_with_its_usage`,
/// `mapreduce_one_unread_reply_is_partial_and_never_a_clean_approve`.
fn unread_reason(parsed: &ParsedReview, resp: &LlmResponse, max_tokens: u32) -> Option<String> {
    if is_truncated(
        resp.finish_reason.as_deref(),
        resp.output_tokens,
        max_tokens,
    ) {
        return Some(format!(
            "reply cut off at the output cap ({}/{max_tokens} tokens)",
            resp.output_tokens
        ));
    }
    if parsed.is_fail_safe {
        let why = parsed.fail_safe_reason.as_deref().unwrap_or("unparseable");
        return Some(format!("reply not parsed: {why}"));
    }
    (parsed.verdict == Verdict::Unknown).then(|| "reply carries no usable verdict".to_string())
}

impl GradedChunk {
    /// A chunk no reply graded: APPROVE floor, no questions.
    fn ungraded(outcome: MapOutcome) -> Self {
        Self {
            outcome,
            floor: Verdict::Approve,
            questions: Vec::new(),
            unread: None,
        }
    }
}

#[cfg(test)]
#[path = "map_tests.rs"]
mod tests;
