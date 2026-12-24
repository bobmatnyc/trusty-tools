//! Map-reduce review pipeline — per-file diff splitting + LLM fan-out + reduce.
//!
//! Why: the unified-diff path silently drops files when the diff exceeds
//! `MAX_DIFF_CHARS`; the map-reduce path reviews each file independently and
//! then reduces the per-file verdicts into one merged result.  This module is
//! the public API surface for all map-reduce sub-stages and the top-level
//! `run_map_reduce` orchestrator the runner calls (Phase 5, #1643).
//!
//! What:
//!  - Phase 2: `split_into_units` turns a `FilteredDiff` into `Vec<MapUnit>`.
//!  - Phase 3: `run_map_stage` reviews each unit with a bounded-parallel LLM
//!    fan-out (`map.rs`).
//!  - Phase 4: `reduce` aggregates the per-chunk outcomes into one
//!    `ReducedReview` (`reduce.rs`).
//!  - Phase 5: `run_map_reduce` (this file) wires split → map → reduce so the
//!    runner has a single entry point.
//!
//! The module uses a re-export facade (`mod.rs`) per the 500-line-cap convention.
//!
//! Test: comprehensive unit tests live in `splitter_tests.rs`, `map_tests.rs`,
//! `reduce_tests.rs`, `outcome_tests.rs`, and the end-to-end runner tests.

use std::{collections::BTreeSet, sync::Arc};

use tracing::info;

use crate::{
    config::mapreduce::MapReduceConfig,
    llm::LlmProvider,
    models::Verdict,
    pipeline::{diff_analyzer::models::FilteredDiff, grade::stricter_of},
};

pub mod map;
pub mod outcome;
pub mod reduce;
pub mod splitter;
pub mod synthesis;
pub mod unit;

use map::{ChunkSections, UnreadReply, run_map_stage_graded}; // #9310 ruling 50, #9195, #14133
pub use map::{MapContext, run_map_stage};
pub use outcome::{MapOutcome, MapReduceStats, ReducedReview};
pub use reduce::reduce;
use reduce::reduce_with_unread; // #14133
use splitter::files_past_a_limit; // #14133
pub use splitter::split_into_units;
pub use synthesis::synthesize_review;
use synthesis::synthesize_review_graded; // #9310 ruling 50
pub use unit::{MapUnit, MapUnitKind};

/// Run the full map-reduce review: split → map (bounded fan-out) → reduce → synthesis.
///
/// Why: the runner needs ONE call that takes the already-filtered diff and the
/// shared review context and returns a merged `ReducedReview` whose shape matches
/// the unified path.  Keeping the split/map/reduce wiring here (not in the
/// near-cap `runner.rs`) honours the SLOC cap and keeps the runner readable.
/// What: splits `filtered` into `MapUnit`s under the config budgets, fans the
/// `Review` units out over `config.concurrency` LLM calls, reduces the
/// outcomes into a `ReducedReview` (deterministic verdict + deduped findings +
/// partial-coverage stats), and then runs an optional LLM synthesis pass
/// (`config.synthesis`, default `true`, closes #1663) that calibrates the
/// aggregate verdict to match a single holistic reviewer.  The synthesis pass
/// applies a High-severity safety floor so critical findings can never be softened;
/// the count-based `≥2 Medium → REQUEST_CHANGES` floor is intentionally omitted
/// in the synthesis path because the LLM has already judged those findings
/// holistically.  Never truncates: every surviving file/hunk reaches a reviewer
/// (or is honestly recorded as skipped/failed in the stats).
/// Test: `reduce_tests.rs`, `synthesis_tests.rs`, and the runner integration tests
/// `run_review_oversized_diff_mapreduce_reviews_tail_signature` etc.
pub async fn run_map_reduce(
    filtered: &FilteredDiff,
    llm: &Arc<dyn LlmProvider>,
    ctx: &MapContext<'_>,
    config: &MapReduceConfig,
) -> ReducedReview {
    run_map_reduce_with_wiped(filtered, llm, ctx, config, &map::no_sections)
        .await
        .review
}

/// What [`run_map_reduce_with_wiped`] returns (#9310 ruling 50, #10782).
pub(crate) struct MapReduceRunOutput {
    /// The reduced (and, when enabled, synthesized) review.
    pub(crate) review: ReducedReview,
    /// The strictest verdict a chunk had before hygiene relaxed it (#9188 A).
    pub(crate) wiped_model_verdict: Option<Verdict>,
    /// The review's grade floor (#9310 ruling 50).
    pub(crate) grade_floor: Verdict,
    /// #10782: every chunk's questions, in chunk order, duplicates dropped.
    pub(crate) questions: Vec<String>,
    /// #14133: every file with a failed unit, for the coverage notice.
    pub(crate) unreviewed_files: BTreeSet<String>,
    /// #14133: replies that were cut off or not parsed, a subset of
    /// `stats.files_failed`.
    pub(crate) unread_replies: usize,
    /// #14133: every file wholly or partly past the call or character limit,
    /// a subset of `stats.files_skipped`.
    pub(crate) over_limit_files: BTreeSet<String>,
}

/// [`run_map_reduce`], also returning the strictest verdict a chunk reported
/// before the pre-grade hygiene pass dropped all its findings and relaxed it
/// to APPROVE; `None` when none was relaxed (#9188, Architect ruling option A).
/// #9310 ruling 50: the third value is the review's grade floor: the raw
/// synthesis grade's when synthesis answered (owner answer Q2), else the
/// strictest chunk grade's, read before the wipe relaxes any chunk.
/// Test: `mapreduce_phantom_missing_file_finding_does_not_block`,
/// `mapreduce_path_emits_no_finding_citing_a_path_outside_the_diff`,
/// `mapreduce_wiped_f_chunk_beside_a_surviving_chunk_reads_block`,
/// `synthesis_answering_ignores_the_chunk_floor`.
pub(crate) async fn run_map_reduce_with_wiped(
    filtered: &FilteredDiff,
    llm: &Arc<dyn LlmProvider>,
    ctx: &MapContext<'_>,
    config: &MapReduceConfig,
    sections: ChunkSections<'_>, // #9197, #9195: caller sections per chunk prompt
) -> MapReduceRunOutput {
    let units = split_into_units(filtered, config);
    let over_limit_files = files_past_a_limit(&units); // #14133
    info!(
        files = filtered.files.len(),
        units = units.len(),
        concurrency = config.concurrency,
        "map-reduce: split diff into units"
    );
    let graded = run_map_stage_graded(&units, llm, ctx, config.concurrency, sections).await;
    // #9310 ruling 50: the strictest chunk floor, before hygiene relaxes a chunk.
    let chunk_floor = graded.iter().fold(Verdict::Approve, |worst, c| {
        stricter_of(worst, c.floor.clone())
    });
    let mut questions: Vec<String> = Vec::new();
    let mut unread: Vec<UnreadReply> = Vec::new();
    let mut outcomes: Vec<MapOutcome> = Vec::with_capacity(graded.len());
    for chunk in graded {
        for q in chunk.questions {
            if !questions.contains(&q) {
                questions.push(q); // #10782
            }
        }
        unread.extend(chunk.unread); // #14133
        outcomes.push(chunk.outcome);
    }

    // Sanitize + verify citation integrity BEFORE reduce derives the aggregate
    // verdict (#2881, #4042, #4044): a per-unit reviewer can self-negate a
    // finding in its own text, leak raw deliberation, or confabulate a
    // `code_provable: true` finding whose cited content is not in the file it
    // reviewed. Drop any such finding against the whole filtered diff so it can
    // never force the deterministic BLOCK / REQUEST_CHANGES floor in
    // `reduce`/`synthesize`, nor reach the rendered review.
    // #4044: every finding these passes drop is kept for the review record.
    let cite_index = crate::pipeline::citation_check::DiffContentIndex::from_filtered(filtered);
    let mut withheld = Vec::new();
    let mut wiped_model_verdict: Option<Verdict> = None;
    // #14133: an unread reply's findings pass the same checks.
    let replies = outcomes
        .iter_mut()
        .filter_map(|outcome| match outcome {
            MapOutcome::Reviewed {
                findings, verdict, ..
            } => Some((findings, verdict)),
            _ => None,
        })
        .chain(unread.iter_mut().map(|r| (&mut r.findings, &mut r.verdict)));
    for (findings, verdict) in replies {
        let findings_before = findings.len();
        crate::pipeline::finding_hygiene::sanitize_findings(findings, &mut withheld);
        crate::pipeline::citation_check::enforce_citation_integrity(
            findings,
            &cite_index,
            &mut withheld,
        );
        // #1873: a map call sees ONE chunk, so it cannot see the chunk that
        // ADDS the file it is about to call missing. The whole changeset
        // can, and refutes the claim here before it reaches the floor.
        crate::pipeline::absence_claim::drop_refuted_absence_claims(
            findings,
            &cite_index,
            &mut withheld,
        );
        // #10782: a finding that quotes no code never reaches reduce or the gate.
        crate::pipeline::quote_admission::admit_quoted_findings(findings, &mut withheld);
        // This chunk's own `verdict` field rested on the SAME findings we
        // may have just wiped out — relax it too so a wiped-out chunk
        // cannot poison `reduce`'s stricter-of-all-chunks seed (#4042,
        // #4044).
        let mut grade_unused = None;
        let wiped = crate::pipeline::finding_hygiene::relax_wiped_verdict(
            verdict,
            &mut grade_unused,
            findings_before,
            findings,
        );
        // #9188 option A: keep the strictest verdict a chunk had relaxed.
        if let Some(v) = wiped
            && wiped_model_verdict
                .as_ref()
                .is_none_or(|w| v.ordinal() > w.ordinal())
        {
            wiped_model_verdict = Some(v);
        }
    }

    // #14133: sorted, since outcomes arrive in completion order.
    let unreviewed_files: BTreeSet<String> = outcomes
        .iter()
        .filter(|o| matches!(o, MapOutcome::Failed { .. }))
        .map(|o| o.file().to_string())
        .collect();
    let unread_replies = unread.len();
    let mut reduced = reduce_with_unread(outcomes, unread, config);
    withheld.append(&mut reduced.withheld_findings);
    reduced.withheld_findings = withheld;
    let (reviewed, synthesis_floor) = synthesize_review_graded(reduced, llm, ctx, config).await;
    // #9310 Q2: when synthesis answered, only its grade floors the review.
    let floor = synthesis_floor.unwrap_or(chunk_floor);
    MapReduceRunOutput {
        review: reviewed,
        wiped_model_verdict,
        grade_floor: floor,
        questions,
        unreviewed_files,
        unread_replies,
        over_limit_files,
    }
}
