//! Map-reduce branch of the review runner (Phase 5, #1643 / #680).
//!
//! Why: over-cap diffs must be reviewed COMPLETELY, per-file, with no
//! truncation.  The unified path (and the #1639 fail-closed backstop) cannot do
//! that.  This module is the runner's map-reduce branch: it runs split → map →
//! reduce, then folds the deterministic `ReducedReview` into the SAME
//! `ReviewResult` shape the unified path produces so downstream grade / verify /
//! coverage-floor / inline-comment / post code is unchanged.
//!
//! Extracted from `runner.rs` to keep that file under the 500-SLOC cap (#610);
//! the runner only computes `DiffStats`, calls `select_review_mode`, and on
//! `ReviewPath::MapReduce` delegates here.
//!
//! What: `run_mapreduce_branch` is the single entry point.  The verdict is
//! derived DETERMINISTICALLY inside `reduce` (never by a summariser), then the
//! existing `apply_grade_and_floor` → coverage-floor → citation gate → verify (#8904) → grade
//! clamp → inline-comment → finalize chain runs exactly as for the unified path.
//!
//! Test: `run_review_oversized_diff_mapreduce_reviews_tail_signature`,
//! `run_review_mapreduce_chunk_request_changes_propagates` (runner_tests.rs).

use std::collections::BTreeSet;

use tracing::{error, info, warn};

use crate::{
    config::{MapReduceConfig, ReviewConfig},
    coverage::{CoverageVerdictContrib, apply_coverage_floor},
    models::{ReviewResult, ReviewStatus},
    pipeline::{
        diff_analyzer::models::FilteredDiff,
        letter_grade::{Grade, default_grade_for_verdict, reconcile_grade_with_verdict},
        mapreduce::{
            MapContext,
            MapReduceRunOutput,
            reduce::{INCOMPLETE_REPLY_REASON, withhold}, // #14133
            run_map_reduce_with_wiped,
        },
        optional_context::assemble::{AppliedContext, refs_for_review}, // #9192, #9197
        parser::ParsedReview,
        prompt::{ReviewContext, ReviewPrMeta},
        prompt_templates::ReviewerPrompts,
        runner::{CallerContext, ReviewDeps, ReviewInput},
        runner_helpers::{
            DedupClaim, abort_dry, apply_grade_and_floor, attach_inline_comments,
            build_author_rationale, finalize_run,
        },
        summary_template::one_line,               // #14133
        verdict_status::{Judged, judged_verdict}, // #9310
        verify_posted::{GateInputs, gate_then_verify},
        withheld_contract::regrade_from_survivors,
    },
    voice::VoiceConfig,
};

/// Longest file list in the coverage notice; well under GitHub's
/// 65,536-character comment limit (#14133).
const GAP_LIST_CAP_CHARS: usize = 8_000;

/// Owned inputs the map-reduce branch needs beyond the borrowed config/deps.
///
/// Why: bundling the per-run values (filtered diff, PR metadata, gathered
/// context, raw diff, coverage contribution, degraded reason) into one struct
/// keeps `run_mapreduce_branch`'s signature short and mirrors how the unified
/// path threads these through `run_review`.
/// What: all fields are owned/moved values produced earlier in `run_review`.
/// Test: constructed by `run_review`; exercised via the runner integration tests.
pub(super) struct MapReduceRun {
    /// Noise-filtered diff (DiffAnalyzer Stages A+B output) to split per-file.
    pub filtered: FilteredDiff,
    /// Raw (pre-filter) diff for inline-comment anchoring (#1414 parity).
    pub raw_diff: String,
    /// PR metadata for the per-file prompts.
    pub pr_meta: ReviewPrMeta,
    /// Gathered code-search/analyze context (PR-level, sliced per file).
    pub context: ReviewContext,
    /// External (JIRA/Confluence) context markdown.
    pub external_context: String,
    /// Coverage verdict contribution (None when coverage gating disabled).
    pub coverage_contrib: Option<CoverageVerdictContrib>,
    /// Degraded reason from the #590 context gate (None = authoritative).
    pub degraded_reason: Option<String>,
    /// #9192 corpus switch and #9197 issue section from `apply_caller_context`.
    pub(crate) applied: AppliedContext,
    /// #9015: the reviewer prompts the unified path would have used.
    pub(crate) prompts: std::sync::Arc<ReviewerPrompts>,
    /// #9015: the voice layers, built with the prompts before any fetch.
    pub(crate) voice_config: VoiceConfig,
}

/// Run the map-reduce review branch and return the finalized `ReviewResult`.
///
/// Why: this is the REAL fix for over-cap diffs — every file is reviewed with
/// its own LLM call so no changed code is ever invisible (the #1638 symptom).
/// What: runs split → map → reduce via `run_map_reduce_with_wiped`, then folds the
/// `ReducedReview` into `result` and runs the SAME post-LLM chain as the unified
/// path (grade floor, coverage floor, verification, grade clamp, inline comments,
/// finalize).  When the reduce stage assessed NOTHING (no reviewed chunks), the
/// result fails CLOSED to UNKNOWN (the #1639 backstop, now only for the truly
/// pathological all-failed case).  Partial coverage (some files failed/oversized)
/// is honestly labelled via a degraded banner that names the files, not failed
/// closed. #14133: a file whose reply was cut off or did not parse counts as
/// failed, and code past the call or character limit also makes coverage partial.
/// Test: `run_review_oversized_diff_mapreduce_reviews_tail_signature`,
/// `run_review_mapreduce_chunk_request_changes_propagates`.
pub(super) async fn run_mapreduce_branch(
    config: &ReviewConfig,
    input: &ReviewInput,
    deps: &ReviewDeps,
    mr_config: &MapReduceConfig,
    mut result: ReviewResult,
    mut run: MapReduceRun,
) -> ReviewResult {
    // #2654: the caller's context reaches the per-file prompts only because
    // `run_review` copied it into `context` several steps above this call. That
    // coupling is invisible from here, so a drop would strip the context from
    // exactly the largest PRs and say nothing.
    for field in restore_caller_context(&mut run.context, &input.caller_context) {
        error!(
            field,
            "map-reduce: caller-supplied context did not reach this branch — \
             restored it, but the runner's threading is broken (#2654)"
        );
    }

    // #13849: an invalid reasoning setting fails the review before any call.
    let reasoning = match super::reasoning::map_reduce_reasoning(config, &input.reviewer_model) {
        Ok(setting) => setting,
        Err(e) => {
            warn!("map-reduce branch: {e} — failing CLOSED to UNKNOWN (#13849)");
            result.verdict = crate::models::Verdict::Unknown;
            result.error = Some(e.to_string());
            return abort_dry(result, config, input, deps, DedupClaim::Held).await;
        }
    };
    let ctx = MapContext {
        prompts: &run.prompts, // #9015
        owner: &result.owner,
        repo: &result.repo,
        pr_meta: &run.pr_meta,
        context: &run.context,
        external_context: &run.external_context,
        reviewer_model: &input.reviewer_model,
        voice_config: &run.voice_config,
        coverage_enabled: config.coverage.enabled,
        reviewer_caps: &config.role_models.reviewer_output_caps, // #13226, #13849
        reasoning,
    };

    info!(
        files = run.filtered.files.len(),
        "map-reduce branch: reviewing over-cap diff per-file (no truncation)"
    );
    // #9310 ruling 50: `grade_floor` is the synthesis or worst-chunk floor (Q2).
    let MapReduceRunOutput {
        review: mut reduced,
        wiped_model_verdict,
        grade_floor,
        questions,
        unreviewed_files,
        unread_replies,
        over_limit_files,
    } = run_map_reduce_with_wiped(
        &run.filtered,
        &deps.llm,
        &ctx,
        mr_config,
        // #9193, #9195; #10758: the author intent leads every chunk prompt.
        &|file: &str, first: bool| {
            crate::pipeline::author_intent::with_intent_section(
                input.caller_context.author_intent.as_deref(),
                run.applied.chunk_sections(file, first),
            )
        },
    )
    .await;
    // #4044: per-chunk hygiene, dedup and cap withholds reach the review record.
    result
        .withheld_findings
        .append(&mut reduced.withheld_findings);

    // #14133: set before the abort below, since an unread reply was paid for.
    // Telemetry: the AGGREGATE token/cost usage summed across every map-stage
    // call plus the synthesis call (#1885). The unified path reads these straight
    // off its single LlmResponse; on this path they were never populated, which
    // left `result.output_tokens == 0` and made the shallow-review heuristic
    // (wired below in `fold_reduced_into_result`) silently inoperative on exactly
    // the largest, highest-risk diffs.
    result.input_tokens = reduced.tokens.input_tokens;
    result.output_tokens = reduced.tokens.output_tokens;
    result.cache_read_input_tokens = reduced.tokens.cache_read_input_tokens;
    result.cache_write_input_tokens = reduced.tokens.cache_write_input_tokens;
    // #13849: one unpriced call makes the whole aggregate unpriced.
    result.set_cost_estimate(reduced.tokens.cost_usd);

    result.over_limit_files = over_limit_files.iter().cloned().collect(); // #14133

    // Pathological all-failed case: nothing was actually reviewed.  This is the
    // residual #1639 backstop — fail CLOSED to UNKNOWN rather than emit a green
    // check for a review that produced zero assessed chunks.
    if reduced.stats.files_reviewed == 0 {
        warn!(
            units = reduced.stats.units_total,
            failed = reduced.stats.files_failed,
            skipped = reduced.stats.files_skipped,
            "map-reduce branch: no chunk was reviewed — failing CLOSED to UNKNOWN (#1639 backstop)"
        );
        // #14133: nothing here was verified, so a readable finding is recorded,
        // not posted.
        result.withheld_findings.extend(
            reduced
                .findings
                .drain(..)
                .map(|f| withhold(f, INCOMPLETE_REPLY_REASON)),
        );
        result.questions = questions;
        mark_no_files_reviewed(&mut result, &run.raw_diff); // #10762
        if unread_replies > 0 || !over_limit_files.is_empty() {
            let gaps = coverage_gaps(&unreviewed_files, &over_limit_files, usize::MAX);
            mark_unread_coverage(&mut result, unread_replies, &gaps);
        }
        return abort_dry(result, config, input, deps, DedupClaim::Held).await;
    }

    // When the synthesis pass (#1663) ran successfully, `reduced.grade` carries
    // the calibrated letter grade and `reduced.summary` carries the prose summary.
    // Thread both into the ParsedReview so the downstream grade/verify chain can
    // use them; the synthesis_active flag tells fold_reduced_into_result to use
    // the synthesis-floored verdict directly instead of re-applying the full
    // derive_verdict_with_grade (which would re-add the count-based Medium floor
    // that synthesis is calibrating away).
    // #9310: an UNKNOWN review is never labelled `parsed`. #14133: replies that
    // did not parse already ended in the abort above when no file was reviewed.
    if reduced.verdict == crate::models::Verdict::Unknown {
        result.verdict_status = Some(crate::models::VerdictStatus::ParseFailed);
    }
    let model_verdict = reviewer_verdict(&reduced.verdict, wiped_model_verdict.as_ref());
    // #9310: the synthesis grade floors the reviewers' verdict, as in `run_review`.
    // Ruling 50: so does a chunk floor, so the withheld mapping reads a chunk F
    // as the rejection it is (Q1), not the relaxed aggregate.
    let judged = Judged {
        verdict: crate::pipeline::grade::stricter_of(
            judged_verdict(
                model_verdict,
                reduced.grade.as_deref(),
                run.coverage_contrib.as_ref(),
            ),
            grade_floor.clone(),
        ),
        grade_floor,
    };
    let synthesis_active = reduced.grade.is_some();
    let parsed = ParsedReview {
        verdict: reduced.verdict.clone(),
        grade: reduced.grade.clone(),
        // Thread the pre-floor grade for observable telemetry (#1665 item 3).
        // When synthesis fired the two-tier floor, grade_pre_floor differs from
        // grade and downstream code can detect it.
        grade_pre_floor: reduced.grade_pre_floor.clone(),
        summary: reduced.summary.clone(),
        findings: reduced.findings.clone(),
        questions, // #10782
        is_fail_safe: false,
        fail_safe_reason: None,
    };

    result.model = input.reviewer_model.clone();

    // Narrative body: use the synthesis prose summary when available (#1663);
    // fall back to the deterministic stats string when synthesis is disabled.
    // #9310 D2: `gate_then_verify` replaces the summary with the verified one.
    let stats_body = format!(
        "Map-reduce review: {} file(s) reviewed across {} unit(s), \
         {} skipped, {} failed; {} finding(s) surfaced.",
        reduced.stats.files_reviewed,
        reduced.stats.units_total,
        reduced.stats.files_skipped,
        reduced.stats.files_failed,
        reduced.stats.findings_surfaced,
    );
    result.review_body = if !reduced.summary.is_empty() {
        format!("{}\n\n{}", reduced.summary, stats_body)
    } else {
        stats_body
    };

    let degraded_reason = run.degraded_reason.clone();
    fold_reduced_into_result(
        config,
        input,
        deps,
        &mut result,
        parsed,
        &run,
        ReduceFacts {
            synthesis_active,
            wiped_model_verdict,
            judged,
        },
    )
    .await;

    // Honest partial-coverage labelling (analogous to the #1638 truncation
    // marker): when some files could not be reviewed the review is non-
    // authoritative.  Surface it in BOTH the posted body (a visible banner) and
    // the internal `error` field (files that failed) or `over_limit_files`, so
    // neither the PR author nor a log consumer mistakes a partial review for a
    // complete one.
    // #14133: code past a limit is changed code nobody read, unlike the other
    // skipped units (deleted, renamed, binary, summary-only).
    let is_partial_coverage = reduced.stats.is_partial() || !over_limit_files.is_empty();
    if is_partial_coverage {
        let llm_errors = reduced
            .stats
            .files_failed
            .saturating_sub(reduced.stats.hunks_oversized)
            .saturating_sub(unread_replies); // #14133
        // #14133: the body's lists are capped; `error` and `over_limit_files` are not.
        let gaps = coverage_gaps(&unreviewed_files, &over_limit_files, GAP_LIST_CAP_CHARS);
        let notice = format!(
            "> **Coverage notice:** {} file(s) could not be reviewed \
             ({} LLM error(s), {} over-cap hunk(s), {unread_replies} incomplete reply(ies)), \
             {} file(s) past a review limit — this review is partial; {gaps}\n\n",
            reduced.stats.files_failed,
            llm_errors,
            reduced.stats.hunks_oversized,
            over_limit_files.len(),
        );
        result.review_body = format!("{notice}{}", result.review_body);
        // #14133: a limit alone is not an error. It is deterministic, so a failed
        // run would only be retried, paid for again and stopped at the same place;
        // `status` and `over_limit_files` report it.
        if reduced.stats.is_partial() {
            let gaps = coverage_gaps(&unreviewed_files, &over_limit_files, usize::MAX);
            let partial = format!(
                "map-reduce coverage partial: {} reviewed, {} skipped, {} failed \
                 ({} LLM error(s), {} over-cap hunk(s), {unread_replies} incomplete reply(ies)); \
                 {gaps}",
                reduced.stats.files_reviewed,
                reduced.stats.files_skipped,
                reduced.stats.files_failed,
                llm_errors,
                reduced.stats.hunks_oversized,
            );
            // A gate's earlier note must not drop the file names.
            result.error = Some(match result.error.take() {
                Some(earlier) => format!("{earlier}; {partial}"),
                None => partial,
            });
        }
    }

    // Degraded labelling (#590 parity with the unified path): when an operator
    // opted out of a required context dependency, prepend a banner and set the
    // error reason so no consumer mistakes the review for authoritative.
    if let Some(reason) = degraded_reason.as_ref() {
        result.review_body = format!(
            "{}{}",
            crate::pipeline::context_gate::degraded_banner(reason),
            result.review_body
        );
        if result.error.is_none() {
            result.error = Some(format!("degraded (non-authoritative): {reason}"));
        }
    }

    // #1661: both triggers above make the review non-authoritative; consolidate
    // to the ONE status assignment below instead of each block writing
    // `Degraded` independently.  Previously that duplication was harmless only
    // because both sites wrote the identical value — a future finer-grained
    // status for one trigger (e.g. distinguishing partial-coverage from an
    // opted-out dependency) would have been silently overwritten by whichever
    // block ran second.  `result.error` above already establishes the intended
    // precedence when both fire (partial-coverage's message wins, since it
    // is set first); this mirrors that by deriving the single
    // status write from the same two conditions.
    // Note: status is set AFTER the fold so finalize_run cannot clobber it.
    if is_partial_coverage || degraded_reason.is_some() {
        mark_degraded(&mut result);
    }

    finalize_run(result, config, input, deps.dedup.as_ref()).await
}

/// Put back any caller-supplied context field that did not reach this branch,
/// and name what was put back (#2654).
///
/// Why: `referenced_code` is the caller's semantic context — a downstream
/// consumer populates it with multi-repo code the diff depends on, and the
/// largest PRs are exactly where a diff-only review is weakest. It reaches the
/// per-file prompts through a field assignment in `run_review`, and losing that
/// assignment would cost nothing observable: no error, no warning, just weaker
/// reviews. This is the Fail-Open shape the issue names — the context would
/// disappear while the review advanced and reported success.
/// What: for each of the three [`CallerContext`] fields, restores the caller's
/// value when the caller supplied a non-blank one and `context` carries none,
/// and returns the names of the fields restored. An empty return is the healthy
/// state, and the ONLY state a caller who supplied nothing can produce.
/// Test: `restore_caller_context_reports_and_restores_a_dropped_field`,
/// `restore_caller_context_is_silent_when_the_runner_threaded_it`.
pub(super) fn restore_caller_context(
    context: &mut ReviewContext,
    caller: &CallerContext,
) -> Vec<&'static str> {
    let mut restored = Vec::new();
    let fields: [(&'static str, &Option<String>, &mut Option<String>); 3] = [
        (
            "pr_description",
            &caller.pr_description,
            &mut context.pr_description,
        ),
        (
            "pr_discussion",
            &caller.pr_discussion,
            &mut context.pr_discussion,
        ),
        (
            "referenced_code",
            &caller.referenced_code,
            &mut context.referenced_code,
        ),
    ];
    for (name, supplied, carried) in fields {
        let Some(value) = supplied.as_ref().filter(|v| !v.trim().is_empty()) else {
            continue;
        };
        if carried.as_ref().is_some_and(|v| !v.trim().is_empty()) {
            continue;
        }
        *carried = Some(value.clone());
        restored.push(name);
    }
    restored
}

/// What the reduce stage knew that the post-LLM chain needs besides the parse.
struct ReduceFacts {
    /// The synthesis pass (#1663) ran and floored the verdict itself.
    synthesis_active: bool,
    /// From `run_map_reduce_with_wiped`, for `settle_no_survivors` (#9188).
    wiped_model_verdict: Option<crate::models::Verdict>,
    /// #9310: the reviewers' verdict the withheld mapping reads, and the
    /// ruling-50 grade floor the gates end on.
    judged: Judged,
}

/// The reviewers' own verdict on the map-reduce path (#9310).
///
/// What: the reduced verdict, or the strictest chunk verdict the hygiene pass
/// relaxed when that is stricter; UNKNOWN stays UNKNOWN.
/// Test: `mapreduce_phantom_missing_file_finding_does_not_block`.
fn reviewer_verdict(
    reduced: &crate::models::Verdict,
    wiped: Option<&crate::models::Verdict>,
) -> crate::models::Verdict {
    match wiped {
        Some(w)
            if *reduced != crate::models::Verdict::Unknown && w.ordinal() > reduced.ordinal() =>
        {
            w.clone()
        }
        _ => reduced.clone(),
    }
}

/// Apply the post-LLM grade/verify/inline chain to a reduced parse.
///
/// Why: the reduce output must go through the severity floor, coverage floor,
/// verification round, grade clamp, and inline-comment mapping so the verdict
/// policy is applied consistently.  When `synthesis_active` is `true` (#1663),
/// the synthesis pass has already applied the High-severity safety floor and we
/// MUST NOT re-apply `apply_grade_and_floor` (which would re-add the count-based
/// `≥2 Medium → REQUEST_CHANGES` floor that synthesis is calibrating away).
/// Instead we take the already-floored `parsed.verdict`, tightened only by the
/// verdict its own grade implies (#9310), bypassing `derive_verdict_with_grade`.
/// What: mirrors `run_review` steps 7b–7e against the `parsed` input.
///
///   - `synthesis_active=false` → full `apply_grade_and_floor` (mechanical path).
///   - `synthesis_active=true`  → stricter of the synthesis-floored verdict and
///     its grade's verdict; the grade is used directly.
///
/// Test: `run_review_mapreduce_synthesis_approve_graded_f_is_block`,
/// `run_review_mapreduce_synthesis_two_mediums_not_refloored`, and the other
/// map-reduce runner integration tests.
async fn fold_reduced_into_result(
    config: &ReviewConfig,
    input: &ReviewInput,
    deps: &ReviewDeps,
    result: &mut ReviewResult,
    parsed: ParsedReview,
    run: &MapReduceRun,
    facts: ReduceFacts,
) {
    // Derive (final_verdict, final_grade, original_llm_grade) depending on path.
    //
    // For the synthesis path (#1663 / #1665 item 3):
    //   - `final_grade`        = grade for the FLOORED verdict (post-floor).
    //   - `original_llm_grade` = grade from the LLM's RAW synthesis verdict
    //                            (pre-floor), threaded in via `ReducedReview::grade_pre_floor`.
    //   When the two-tier floor (#1665) changed the verdict, the two grades differ
    //   and downstream telemetry can detect the flooring.  When no floor fired,
    //   both are equal (same behaviour as before #1665).
    //
    // Both grades are Option<Grade> (#1474 parity): None for an UNKNOWN verdict.
    // The synthesis path is always a real verdict (not UNKNOWN), so Some() wraps
    // the concrete grades to keep the type consistent with apply_grade_and_floor.
    let (final_verdict, final_grade, original_llm_grade) = if facts.synthesis_active {
        // Synthesis path (#1663): verdict is already floored by apply_synthesis_floor.
        // Re-applying derive_verdict_with_grade would wrongly re-add the count
        // floor, so only the synthesis grade's own implied verdict applies.
        let final_grade: Grade = parsed
            .grade
            .as_deref()
            .and_then(|s| s.parse().ok())
            .unwrap_or_else(|| default_grade_for_verdict(&parsed.verdict));
        // Pre-floor grade for telemetry: use grade_pre_floor when available;
        // fall back to final_grade when no flooring occurred (they'll be equal).
        let pre_floor_grade: Grade = parsed
            .grade_pre_floor
            .as_deref()
            .and_then(|s| s.parse().ok())
            .unwrap_or(final_grade);
        // #9310: the grade floors the verdict (stricter-of only, no count floor).
        let verdict = judged_verdict(parsed.verdict.clone(), parsed.grade.as_deref(), None);
        (verdict, Some(final_grade), Some(pre_floor_grade))
    } else {
        // Mechanical path: apply the full severity floor via apply_grade_and_floor.
        // Returns Option<Grade> for each — None when the verdict is UNKNOWN (#1474).
        apply_grade_and_floor(&parsed)
    };

    // Coverage floor (no-op when coverage gating disabled).
    let (final_verdict, _cov_grade) = if let Some(ref cov) = run.coverage_contrib {
        apply_coverage_floor(final_verdict, final_grade, cov)
    } else {
        (final_verdict, final_grade)
    };

    // Citation gate (#8905), then verification of every surviving finding from
    // every chunk (#8904). The verifier gets each finding's own file sections of
    // the RAW diff (`per_file`), since the whole diff is over the size cap.
    // Author rationale (#1618) lets the verifier REFUTE an addressed finding.
    result.verdict = final_verdict;
    result.findings = parsed.findings;
    result.questions = parsed.questions; // #10782: never graded or gated
    let author_rationale = build_author_rationale(
        input.caller_context.pr_description.as_deref(),
        input.caller_context.pr_discussion.as_deref(),
    );
    // #9188 D: context citations resolve in what the reviewer was shown.
    // #9197: plus the issue section every chunk prompt carried.
    let refs = refs_for_review(
        &run.pr_meta,
        &run.external_context,
        &run.context,
        &run.applied,
    );
    let inputs = GateInputs {
        filtered: &run.filtered,
        diff: &run.raw_diff,
        per_file: true,
        author_rationale: author_rationale.as_deref(),
        refs: &refs,
        docs: &run.applied.docs,    // #9193
        narrative: &parsed.summary, // #9188 C: the synthesis summary
        wiped_model_verdict: facts.wiped_model_verdict,
        judged: facts.judged,
    };
    gate_then_verify(config, deps.verifier.as_ref(), result, &inputs).await;

    // Envelope grade: reconcile the original (pre-floor) grade with the post-
    // verification verdict (closes #1486 parity with the unified path).
    // None when UNKNOWN (#1474 parity) — never emits "F" for un-reviewable diffs.
    // #4044: `reconcile_grade_with_verdict`, not `clamp_grade_to_verdict` — the
    // clamp leaves a too-SEVERE grade untouched, so a refuted blocking finding
    // relaxed the verdict while the model's "F" stood. Same fix as `runner.rs`.
    // #8905: a withheld review (UNKNOWN) carries no grade, as #1474 requires.
    let original_llm_grade =
        original_llm_grade.filter(|_| result.verdict != crate::models::Verdict::Unknown);
    result.grade =
        original_llm_grade.map(|g| reconcile_grade_with_verdict(g, &result.verdict).to_string());
    regrade_from_survivors(result); // #9188 J: withheld findings never shape it

    // Inline per-line comments from the RAW diff (#1414 parity).
    attach_inline_comments(result, &run.raw_diff);

    // Shallow-review flag (#1877 / #1885) — now wired on the map-reduce path.
    //
    // Historically this path never populated `result.output_tokens` (it stayed 0),
    // so the heuristic could not run here without false-positiving on every large
    // clean review. Issue #1885 closes that gap: the aggregate token total is now
    // summed across all map + synthesis calls (`reduced.tokens`) and set on
    // `result` by `run_mapreduce_branch` BEFORE this fold. We therefore apply the
    // SAME `is_shallow_clean_review` / `cap_shallow_review_grade` logic the unified
    // path uses (`runner.rs` step 7d-post), so a suspiciously cheap clean APPROVE
    // on a huge diff is flagged and grade-capped regardless of which path produced
    // it. `filtered.filtered_byte_size` is the map-reduce analog of the unified
    // path's rendered `diff.len()` — the char count actually sent to the reviewers,
    // which the aggregate token spend is proportional to.
    apply_shallow_review_flag(result, run.filtered.filtered_byte_size);

    // Reconciliation (#1886 grade, #1902 verdict) — mirror both final top-level
    // values into any JSON embedded in `review_body` so the two observable
    // copies of each can never disagree. In this path `review_body` is normally
    // the synthesis PROSE summary with no embedded JSON, making both a no-op;
    // they run unconditionally as defence-in-depth against a summary format
    // that embeds either field.
    //
    // #1902: this runs AFTER `apply_shallow_review_flag`, not before it. The
    // shallow cap lowers `result.grade`, so reconciling ahead of it mirrored a
    // grade the envelope no longer carried — the same staleness #1886 fixed,
    // reintroduced by ordering. The unified path has always reconciled after
    // its own shallow cap (`runner.rs` step 7d).
    result.review_body = crate::pipeline::grade_reconcile::reconcile_review_body_grade(
        &result.review_body,
        result.grade.as_deref(),
    );
    result.review_body = crate::pipeline::grade_reconcile::reconcile_review_body_verdict(
        &result.review_body,
        &result.verdict,
    );
}

/// Fail a map-reduce review that assessed no file CLOSED, partitioned (#10762).
///
/// Why: this exit returns through `abort_dry`, which never calls
/// `attach_inline_comments`, yet the result already holds the run's
/// `withheld_findings`; without the attach they sat in neither
/// `inline_comments` nor `unanchored`.
/// What: sets the verdict to `Unknown` and the "assessed no files" error
/// (#1639 backstop), then attaches the inline plan against `raw_diff`.
/// Test: `mapreduce_no_files_reviewed_abort_partitions_withheld`.
fn mark_no_files_reviewed(result: &mut ReviewResult, raw_diff: &str) {
    result.verdict = crate::models::Verdict::Unknown;
    result.error = Some(
        "map-reduce review assessed no files (all chunks failed or were skipped) — \
         could not review"
            .to_string(),
    );
    attach_inline_comments(result, raw_diff);
}

/// Label `result` non-authoritative: the one place this file sets the status
/// (#1661). The two callers are separate exits, so neither overwrites the other.
/// Test: `mapreduce_degraded_status_assigned_exactly_once`.
fn mark_degraded(result: &mut ReviewResult) {
    result.status = ReviewStatus::Degraded;
}

/// Name the coverage gaps behind a review that assessed no file (#14133).
///
/// Why: the abort's own error says only that no file was assessed, and
/// `abort_dry` would label the run `no_reviewer_output` although replies came.
/// What: status `Degraded`, and `gaps` appended to `error`. With unread
/// `replies`, also `verdict_status` `ParseFailed`, as the unified path marks a
/// truncated reply (#13226), and their count. The verdict stays `Unknown`.
/// Test: `mapreduce_every_reply_unread_is_unknown_naming_every_file`,
/// `mapreduce_no_file_reviewed_names_the_files_past_a_limit`.
fn mark_unread_coverage(result: &mut ReviewResult, replies: usize, gaps: &str) {
    mark_degraded(result);
    let mut error = result.error.take().unwrap_or_default();
    if replies > 0 {
        result.verdict_status = Some(crate::models::VerdictStatus::ParseFailed);
        error.push_str(&format!("; {replies} reply(ies) cut off or not parsed"));
    }
    result.error = Some(format!("{error}; {gaps}"));
}

/// The files a partial review did not read, by cause (#14133).
///
/// What: the files whose review failed, then the files past the call or
/// character limit; an empty set adds nothing. Each list holds about
/// `max_chars` characters.
/// Test: `mapreduce_files_past_the_call_limit_make_the_review_partial`.
fn coverage_gaps(
    unreviewed: &BTreeSet<String>,
    over_limit: &BTreeSet<String>,
    max_chars: usize,
) -> String {
    [
        ("not reviewed in full", unreviewed),
        ("past the call or character limit", over_limit),
    ]
    .into_iter()
    .filter(|(_, files)| !files.is_empty())
    .map(|(cause, files)| format!("{cause}: {}", file_list(files, max_chars)))
    .collect::<Vec<_>>()
    .join("; ")
}

/// `files` as one comma-separated line of code spans (#14133).
///
/// Why: a very large PR can leave enough files out that naming each one would
/// pass GitHub's comment limit, and the whole review would fail to post.
/// What: stops before `max_chars` characters, always after at least one name,
/// and counts the rest.
/// Test: `coverage_file_list_counts_what_it_leaves_out`.
fn file_list(files: &BTreeSet<String>, max_chars: usize) -> String {
    let mut out = String::new();
    for (shown, file) in files.iter().enumerate() {
        let name = format!("`{}`", one_line(file));
        if shown > 0 {
            if out.chars().count() + name.chars().count() > max_chars {
                return format!("{out} and {} more", files.len() - shown);
            }
            out.push_str(", ");
        }
        out.push_str(&name);
    }
    out
}

/// Flag and grade-cap a suspiciously shallow clean review on the map-reduce path.
///
/// Why: map-reduce handles the LARGEST diffs, exactly the population the #1877
/// heuristic targets; leaving it unwired (the #1885 gap) meant a fast/cheap
/// rubber-stamp APPROVE on a huge diff kept an unearned top grade. Extracting the
/// wiring into a helper keeps `fold_reduced_into_result` readable and gives the
/// behaviour a direct unit-test seam.
/// What: runs `is_shallow_clean_review` against the post-verification verdict,
/// empty-findings check, the filtered diff length, and the aggregate
/// `result.output_tokens`; when it fires, sets `result.shallow_clean_review` and
/// caps `result.grade` at B- via `cap_shallow_review_grade` (leaving the APPROVE
/// verdict untouched — this is a confidence signal, not a severity judgement).
/// Test: `run_review_mapreduce_shallow_clean_flags_low_tokens`,
/// `run_review_mapreduce_substantive_review_not_flagged` (runner_mapreduce_tests.rs).
fn apply_shallow_review_flag(result: &mut ReviewResult, filtered_byte_size: usize) {
    result.shallow_clean_review = crate::pipeline::letter_grade::is_shallow_clean_review(
        &result.verdict,
        result.findings.is_empty(),
        filtered_byte_size,
        result.output_tokens,
    );
    if !result.shallow_clean_review {
        return;
    }
    warn!(
        verdict = %result.verdict,
        diff_len = filtered_byte_size,
        output_tokens = result.output_tokens,
        cost_usd = ?result.cost_estimate_usd,
        "flagged shallow clean review on map-reduce path — zero findings with \
         implausibly low aggregate token spend for this diff size (#1885); grade capped at B-"
    );
    if let Some(g) = result
        .grade
        .as_deref()
        .and_then(|s| s.parse::<Grade>().ok())
    {
        result.grade = Some(crate::pipeline::letter_grade::cap_shallow_review_grade(g).to_string());
    }
}

#[cfg(test)]
#[path = "runner_mapreduce_tests.rs"]
mod tests;
