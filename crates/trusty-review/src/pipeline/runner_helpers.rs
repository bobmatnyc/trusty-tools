//! Helper functions for the review runner (extracted from runner.rs).
//!
//! Why: extracted from `runner.rs` to keep that file under the 500-line cap
//! (#610) after the coverage-gating additions in #1014.  All functions here
//! are small, cohesive helpers called exactly once by `run_review`.
//!
//! What: grade derivation, GitHub PR metadata fetch, abort-dry, and finalise-run.
//!
//! Test: covered transitively by runner integration tests.

use std::ops::ControlFlow;
use std::sync::Arc;

use tracing::{debug, error, info, warn};

use crate::integrations::github::{
    AuthStrategy, CommentableLines, GithubClient, GithubError, RunMode, build_inline_plan,
    fetch_pr_metadata,
};
use crate::{
    config::{ReviewConfig, constants::LOCAL_OWNER},
    models::{
        InlineCommentOut, ReviewResult, ReviewStatus, UnanchoredFinding, UnanchoredReason, Verdict,
    },
    pipeline::{
        diff::DiffSource,
        grade::derive_verdict_with_grade,
        letter_grade::default_grade_for_verdict,
        output::{print_review_result, write_review_log},
        post::{FinalizeAction, PostContext, decide_action, finalize_review},
        prompt::ReviewPrMeta,
        prompt_templates::ReviewerPrompts,
        severity::effective_severity,
        voice_config::build_voice_config,
        withheld_contract::reason_class,
    },
    store::{ClaimOutcome, DedupError, DedupStore},
    voice::VoiceConfig,
};

use super::runner::{ReviewDeps, ReviewInput};

/// The PR's GitHub URL; empty for a local source (moved from `run_pipeline`, #11899).
pub(super) fn pr_url_of(owner: &str, repo: &str, pr: u64, is_local: bool) -> String {
    if is_local {
        String::new()
    } else {
        format!("https://github.com/{owner}/{repo}/pull/{pr}")
    }
}

/// The review subject a diff source names: `(owner, repo, pr, is_local)`.
///
/// Why: moved from `run_pipeline` step 1 for `runner.rs` SLOC headroom (#9194).
/// What: a GitHub source names its PR. `LocalFile`, `GitRange` and `Stdin`
/// share the owner [`LOCAL_OWNER`], the sentinel `post::finalize_review`
/// checks (`is_github = owner != "local"`) to force `FinalizeAction::LogOnly`,
/// so every non-GitHub source inherits the never-post / #2993 dry-run
/// guarantee without a separate posting check.
/// Test: `run_review_local_diff_is_dry_run_and_not_posted`,
/// `run_review_git_range_is_dry_run_and_not_posted`,
/// `run_review_stdin_is_dry_run_and_not_posted`.
pub(super) fn subject_of(source: &DiffSource) -> (String, String, u64, bool) {
    match source {
        DiffSource::Github {
            owner, repo, pr, ..
        } => (owner.clone(), repo.clone(), *pr, false),
        DiffSource::LocalFile { path } => {
            let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("local");
            (LOCAL_OWNER.to_string(), stem.to_string(), 0_u64, true)
        }
        DiffSource::GitRange { base, head, .. } => {
            let head_label = head.as_deref().unwrap_or("HEAD");
            let repo = format!("{base}...{head_label}");
            (LOCAL_OWNER.to_string(), repo, 0_u64, true)
        }
        DiffSource::Stdin => (LOCAL_OWNER.to_string(), "stdin".to_string(), 0_u64, true),
    }
}

/// The reviewer prompts and voice layers this review builds from
/// (`Continue`), or the finished abort (`Break`) (#9015).
///
/// Why: the prompts, the principles addendum when enabled (#9991), and any
/// voice or review template the config names, are runtime content (ADR-0064). Without them the review cannot run as
/// configured, and the run must stop before it claims a dedup slot, fetches
/// the PR or calls a model, so a retry once content is installed starts clean.
/// What: the prompts the caller supplied, else [`ReviewerPrompts::load`]; then
/// [`build_voice_config`] over those prompts' content. On an error: one ERROR line, then
/// [`ReviewResult::mark_infra_skip`] with `"not reviewed: <error>"` (the error
/// text names its remedy; the MCP envelope turns `isError` on), finished by
/// [`abort_dry`] with [`DedupClaim::NotHeld`]. Never a default or empty prompt,
/// and never a review without the voice or template the config named.
/// Test: `run_review_without_prompts_fails_closed_before_any_fetch_or_model_call`,
/// `run_review_uses_supplied_prompts_without_loading`,
/// `run_review_without_the_configured_voice_fails_closed_before_any_fetch`.
pub(super) async fn content_or_abort(
    supplied: Option<&Arc<ReviewerPrompts>>,
    subject: (&str, &str, u64, &str),
    config: &ReviewConfig,
    input: &ReviewInput,
    deps: &ReviewDeps,
) -> ControlFlow<ReviewResult, (Arc<ReviewerPrompts>, VoiceConfig)> {
    let loaded = match supplied {
        Some(prompts) => Ok(Arc::clone(prompts)),
        None => ReviewerPrompts::load().map(Arc::new),
    }
    .and_then(|prompts| {
        // #9991: the principles addendum comes from the prompts' own content.
        let voice = build_voice_config(config, &prompts)?;
        Ok((prompts, voice))
    });
    let err = match loaded {
        Ok(content) => return ControlFlow::Continue(content),
        Err(err) => err,
    };
    let (owner, repo, pr, pr_url) = subject;
    error!(error = %err, "review content unavailable — not reviewed (#9015)");
    let mut result = ReviewResult::new(owner, repo, pr, format!("PR #{pr}"), pr_url);
    result.mark_infra_skip(format!("not reviewed: {err}"));
    // #9015: NotHeld — the load runs before any claim is attempted.
    ControlFlow::Break(abort_dry(result, config, input, deps, DedupClaim::NotHeld).await)
}

/// Combine caller-supplied PR description + discussion into a single author-
/// rationale block for the adversarial verifier (#1618).
///
/// Why: the verifier can refute a finding the author has already empirically
/// addressed (e.g. "checked the data source; no values exceed X; contract owner
/// agreed"), but only if it sees the author's own words.  The reviewer renders
/// description and discussion as separate sections; the verifier just needs the
/// combined prose as context, so we fold them into one labelled block here.
/// What: returns `None` when BOTH inputs are absent/blank (verifier prompt stays
/// unchanged for existing callers); otherwise returns the present pieces joined
/// under `## PR Description` / `## PR Discussion / Author Rationale` sub-headings.
/// Provider-agnostic — just the caller's free-form prose.
/// Test: `build_author_rationale_*` (runner_tests.rs) and
/// `verify_request_includes_author_rationale` (verify_prompt_tests.rs).
pub(super) fn build_author_rationale(
    pr_description: Option<&str>,
    pr_discussion: Option<&str>,
) -> Option<String> {
    let desc = pr_description.map(str::trim).filter(|t| !t.is_empty());
    let disc = pr_discussion.map(str::trim).filter(|t| !t.is_empty());
    if desc.is_none() && disc.is_none() {
        return None;
    }
    let mut out = String::new();
    if let Some(d) = desc {
        out.push_str("## PR Description\n\n");
        out.push_str(d);
        out.push_str("\n\n");
    }
    if let Some(d) = disc {
        out.push_str("## PR Discussion / Author Rationale\n\n");
        out.push_str(d);
        out.push('\n');
    }
    Some(out.trim_end().to_string())
}

/// Derive (verdict, floor_grade, original_llm_grade) from a `ParsedReview`.
///
/// Why: extracted to keep `run_review` under the line cap and make it testable.
/// Also returns the original LLM grade (pre-floor) so the runner can re-derive
/// the envelope grade AFTER verification by clamping the original grade to the
/// post-verification verdict (fixes #1486: the floor-escalated grade must not
/// survive verification relaxation).
///
/// What: fail-safe → `(verdict, grade, grade)` where an UNKNOWN fail-safe carries
/// `None` for BOTH grades (un-reviewable ⇒ no letter grade, #1474) and any other
/// fail-safe verdict carries its default grade; normal → resolves LLM grade string
/// (or default), calls `derive_verdict_with_grade` for max(grade, model) + floor.
/// Both `floor_grade` and `original_llm_grade` are `None` whenever the diff was
/// un-reviewable (verdict UNKNOWN), so the post-verification envelope grade (step
/// 7d) also resolves to `None` — never an "F" (#1474).
/// Returns `(floor_verdict, floor_grade, original_llm_grade)`.
/// Test: covered by runner integration tests and the #1486 regression test.
pub(super) fn apply_grade_and_floor(
    parsed: &crate::pipeline::parser::ParsedReview,
) -> (
    Verdict,
    Option<crate::pipeline::letter_grade::Grade>,
    Option<crate::pipeline::letter_grade::Grade>,
) {
    if parsed.is_fail_safe {
        let v = parsed.verdict.clone();
        // An UNKNOWN fail-safe is un-reviewable — no letter grade (#1474).
        let g = (v != Verdict::Unknown).then(|| default_grade_for_verdict(&v));
        return (v, g, g);
    }
    // An UNKNOWN verdict is un-reviewable — suppress the LLM grade entirely so the
    // post-verification clamp (step 7d) yields `None`, not the LLM's grade (#1474).
    let original_llm_grade = (parsed.verdict != Verdict::Unknown).then(|| {
        parsed
            .grade
            .as_deref()
            .and_then(|s| s.parse().ok())
            .unwrap_or_else(|| {
                let g = default_grade_for_verdict(&parsed.verdict);
                warn!(
                    verdict = %parsed.verdict,
                    default_grade = %g,
                    "LLM grade absent or unparseable — using default for verdict"
                );
                g
            })
    });
    // `derive_verdict_with_grade` returns `None` for an UNKNOWN verdict; for any
    // real verdict it returns `Some(grade)`.  Feed it the resolved LLM grade (or a
    // conservative default for the UNKNOWN case, which it ignores).
    let grade_input =
        original_llm_grade.unwrap_or_else(|| default_grade_for_verdict(&parsed.verdict));
    let (floor_verdict, floor_grade) =
        derive_verdict_with_grade(parsed.verdict.clone(), grade_input, &parsed.findings);
    (floor_verdict, floor_grade, original_llm_grade)
}

/// Whether a PR's head is in a different repository than its base (#9193).
///
/// Why: a fork head's commit may not be readable from the base repository, so
/// a doc read that 404s there is `unavailable`, not `absent`.
/// What: each label is `owner:branch`; the head is a fork unless both labels
/// are present and name the same owner. GitHub logins are case-insensitive,
/// so owners that differ only in case are the same owner. A missing or
/// colon-free label cannot prove the same repository, so it counts as a fork.
/// Test: `head_is_fork_compares_label_owners`.
pub(crate) fn head_is_fork(head_label: Option<&str>, base_label: Option<&str>) -> bool {
    let owner = |label: Option<&str>| label?.split_once(':').map(|(o, _)| o.to_lowercase());
    match (owner(head_label), owner(base_label)) {
        (Some(head), Some(base)) => head != base,
        _ => true,
    }
}

/// Fetch PR metadata and return `(ReviewPrMeta, head_sha)`.
///
/// Why: centralises the GitHub API call and head-SHA surfacing so the runner
/// can key the dedup store.
/// What: resolves token via run_mode, calls `fetch_pr_metadata`.
/// Test: tested indirectly via mock in integration tests.
pub(super) async fn fetch_github_pr_meta(
    config: &ReviewConfig,
    owner: &str,
    repo: &str,
    pr: u64,
    run_mode: RunMode,
) -> Result<
    (
        ReviewPrMeta,
        crate::pipeline::optional_context::seams::PrHead,
    ),
    GithubError,
> {
    let client = GithubClient::new()?;
    let token = AuthStrategy::select(run_mode, None)
        .resolve_token(&client, config, owner)
        .await?;
    let meta = fetch_pr_metadata(&client, owner, repo, pr, &token).await?;
    let head = crate::pipeline::optional_context::seams::PrHead {
        sha: meta.head.sha.clone(),
        fork: head_is_fork(meta.head.label.as_deref(), meta.base.label.as_deref()), // #9193
        base_sha: meta.base.sha.clone(),                                            // #11899
    };
    Ok((
        ReviewPrMeta {
            title: meta.title,
            // Fix 3 (#599): thread the PR description through so the external
            // context sources can scan it for ticket keys + fold it into queries.
            body: meta.body.unwrap_or_default(),
            author: meta.user.login,
            url: meta.html_url,
        },
        head,
    ))
}

/// Resolve the GitHub token for a diff-fetch, replacing an empty placeholder.
///
/// Why: service-path callers (`resolve_diff_source` in `service/handlers.rs`,
/// and the webhook dispatcher in `service/webhook.rs`) intentionally build
/// `DiffSource::Github` with an empty `token` field, commenting that "the
/// pipeline will resolve it from config" — but nothing ever did that
/// resolution, so serve-mode diff fetches sent an empty bearer token straight
/// to GitHub and got back an opaque `401 Bad credentials` (#1880). This is the
/// single funnel that closes that gap, mirroring the token resolution already
/// performed independently for PR-metadata fetch (`fetch_github_pr_meta`
/// above) and for posting (`pipeline::post::finalize_review`).
/// What: `LocalFile` sources need no GitHub credentials and pass through
/// unchanged. `Github` sources with an already-resolved (non-empty) token —
/// the CLI `run`/`compare`/`calibrate` paths, which resolve up front — also
/// pass through unchanged so this never triggers a redundant token exchange.
/// Only a `Github` source with an *empty* token triggers resolution via
/// `AuthStrategy::select(run_mode, None).resolve_token(...)`, returning a new
/// `DiffSource::Github` with the resolved token. If no token can be resolved
/// (no PAT, no `gh` login, no App credentials, or no installation for the
/// owner) this returns the underlying `GithubError` — whose `Display` already
/// names the missing env var / config key — so the caller fails CLOSED with an
/// actionable message instead of silently sending an empty-token request.
/// Test: `resolve_diff_token_passes_through_local_file`,
/// `resolve_diff_token_passes_through_already_resolved_token`,
/// `resolve_diff_token_serve_mode_without_app_creds_errors`,
/// `resolve_diff_token_cli_mode_resolves_from_config_token`.
///
/// #1632: `pub` (not `pub(super)`) so `commands::calibrate` (a different
/// crate — the `trusty-review` binary) can call this SAME funnel instead of
/// re-deriving the `GithubClient`/`AuthStrategy` dance independently, which is
/// exactly the auth-path divergence risk this function exists to close.
pub async fn resolve_diff_token(
    source: &DiffSource,
    config: &ReviewConfig,
    run_mode: RunMode,
) -> Result<DiffSource, GithubError> {
    let DiffSource::Github {
        owner,
        repo,
        pr,
        token,
    } = source
    else {
        return Ok(source.clone());
    };
    if !token.is_empty() {
        return Ok(source.clone());
    }

    let client = GithubClient::new()?;
    let resolved = AuthStrategy::select(run_mode, None)
        .resolve_token(&client, config, owner)
        .await?;
    Ok(DiffSource::Github {
        owner: owner.clone(),
        repo: repo.clone(),
        pr: *pr,
        token: resolved,
    })
}

/// Whether an aborting review holds the dedup claim for its head SHA (#5064).
///
/// Why: `abort_dry` releases the claim so a retry can re-run the SHA. That is
/// correct only when this process acquired it. A review aborting *because* the
/// claim failed holds nothing — releasing there removes whatever record is on
/// disk, including a `Completed` one written by another process, which reopens
/// the duplicate-comment hole the abort exists to close.
/// What: `Held` releases the claim; `NotHeld` leaves the store untouched.
/// Test: `failed_claim_abort_does_not_delete_another_processes_record`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DedupClaim {
    /// This review acquired the claim; the abort must release it.
    Held,
    /// This review never acquired the claim; the abort must not write.
    NotHeld,
}

/// Mark a review aborted because it has no head SHA to key its dedup claim to.
///
/// Why: the claim in `run_review` and the `complete()` in `finalize_review` are
/// both keyed on the head SHA, and `decide_action` never reads it — so a failed
/// `fetch_github_pr_meta` used to leave an empty SHA and still reach
/// `FinalizeAction::Post`, posting with the claim never taken and never
/// completed (#6062). The caller decides the post path is reachable and then
/// calls this; it lives here to keep `runner.rs` under its SLOC cap.
/// What: logs the abort and writes the verdict and the operator-facing reason
/// onto `result`, appending the metadata-fetch error when there is one so the
/// message names the cause as well as the consequence. The caller still owns
/// the `abort_dry` exit, which releases nothing (the claim was never held).
/// Test: `run_review_empty_head_sha_fails_closed_before_posting`,
/// `run_review_serve_mode_empty_token_fails_closed_with_actionable_error`.
pub(super) fn mark_no_head_sha_abort(result: &mut ReviewResult, meta_error: Option<&str>) {
    error!(
        owner = %result.owner,
        repo = %result.repo,
        pr = result.pr_number,
        "PR metadata carried no head SHA and posting is enabled — aborting without posting (#6062)"
    );
    result.verdict = Verdict::Unknown;
    let cause = meta_error
        .map(|e| format!("; PR metadata fetch failed: {e}"))
        .unwrap_or_default();
    result.error = Some(format!(
        "not reviewed: the PR metadata fetch produced no head SHA, so the dedup claim cannot \
         be keyed and a re-run could post a duplicate comment (#6062){cause}"
    ));
}

/// Finalise an *aborted* review as dry-run only, releasing the dedup claim.
///
/// Why: a review that aborts before producing a real verdict (diff-load failure
/// or LLM transport error) must never be posted live — it carries only a
/// fail-safe APPROVE/UNKNOWN.  It must also *release* its dedup claim so a later
/// retry (e.g. once the LLM recovers) can re-run instead of being suppressed.
/// What: syncs `findings_count` to `findings.len()` (#1877), sets a missing
/// `verdict_status` to `no_reviewer_output` (#9310), writes the verified
/// summary as the body (#9310 D2), releases the
/// in-progress dedup claim when `claim` is `Held` and the run could post (the
/// only runs that claim, #9348; fail-safe on error), writes
/// the dry-run log so the failure is inspectable, prints when requested, and
/// returns the result flagged `dry_run = true`.
/// Test: `run_review_fail_safe_on_llm_error`, `run_review_missing_diff_file_sets_error`,
/// `findings_count_matches_len_on_abort`,
/// `failed_claim_abort_does_not_delete_another_processes_record`,
/// `dry_run_abort_keeps_a_completed_record`,
/// `no_reviewer_reply_reads_no_reviewer_output`,
/// `a_truncated_reply_body_is_the_template`.
pub(super) async fn abort_dry(
    mut result: ReviewResult,
    config: &ReviewConfig,
    input: &ReviewInput,
    deps: &ReviewDeps,
    claim: DedupClaim,
) -> ReviewResult {
    result.dry_run = true;
    // #1877: keep the authoritative findings_count in sync at this canonical
    // early-abort exit point, regardless of which guard triggered the abort.
    result.findings_count = result.findings.len();
    // #4459: the same sync for the unverified count, so an aborted run reports
    // it too rather than leaving a stale zero.
    result.unverified_count = crate::pipeline::post::count_unverified(&result.findings)
        + result.withheld_unverified_count; // #8904
    // #9310: an abort has no parsed reviewer reply, unless a stage said otherwise.
    result
        .verdict_status
        .get_or_insert(crate::models::VerdictStatus::NoReviewerOutput);
    crate::pipeline::withheld_contract::sync_withheld_counts(&mut result); // #9188
    // #9310 D2: an abort's body is the template too, never a truncated reply.
    result.review_body = crate::pipeline::summary_template::verified_summary(&result);
    // Release the in-progress claim so a retry can re-run this head SHA.
    // #5064: only when this review actually acquired it — see `DedupClaim`.
    // #9348: a run that cannot post never claimed, so its `Held` means nothing.
    if claim == DedupClaim::Held
        && claims_dedup_slot(config, input)
        && !result.head_sha.is_empty()
        && let Some(store) = deps.dedup.as_ref()
        && let Err(e) = store
            .release(
                &result.owner,
                &result.repo,
                result.pr_number,
                &result.head_sha,
            )
            .await
    {
        // Non-fatal: nothing was posted, and the InProgress record ages out.
        warn!("dedup release() after abort failed (non-fatal): {e}");
    }
    if input.write_log {
        write_review_log(&result, &config.log_dir);
    }
    if input.print_result {
        print_review_result(&result);
    }
    result
}

/// Build inline per-line comments from the raw diff and attach to the result (#1414).
///
/// Why: findings reach posting with only `file` + `line`; to post them as inline
/// review comments (or, in dry-run, preview them) the runner must map each finding
/// to a commentable diff line and divert off-diff findings to the summary body.
/// Computing this here — where the raw, unfiltered diff is available — is the only
/// place that knows the true PR diff positions GitHub will accept.
/// What: parses `raw_diff` into a `CommentableLines` index, builds the inline plan
/// from `result.findings`, and stores the inline comments as `InlineCommentOut` on
/// the result plus the suppressed-nit count (#1420).  Findings that fall back to the
/// summary stay in `result.findings` (the body renders the non-inline ones).
/// #10762: each inline entry carries its finding's index, severity and category,
/// and the plan's `side` and `subject_type`;
/// every other finding, and every withheld finding (index `n + i`, reason
/// `withheld:<class>`), goes to `result.unanchored`. A no-op only when both
/// `findings` and `withheld_findings` are empty.
/// Test: `attach_inline_comments_maps_on_diff` (runner_tests.rs),
/// `attach_inline_comments_partitions_withheld_findings`,
/// `partition_invariant_with_fixture`,
/// `inline_entry_carries_severity_source_finding_index`.
pub(super) fn attach_inline_comments(result: &mut ReviewResult, raw_diff: &str) {
    // #10762: withheld findings need an `unanchored` entry even with no survivor.
    if result.findings.is_empty() && result.withheld_findings.is_empty() {
        return;
    }
    let commentable = CommentableLines::from_unified_diff(raw_diff);
    let plan = build_inline_plan(&result.findings, &commentable);
    result.suppressed_nits = plan.suppressed_nits;
    // #10762: `effective_severity` is what `finalize_review` stamps later, and
    // nothing changes a finding's effort between here and there.
    let findings = &result.findings;
    result.inline_comments = plan
        .comments
        .into_iter()
        .zip(&plan.inline_indices)
        .map(|(c, &idx)| InlineCommentOut {
            path: c.path,
            line: c.line,
            // #10762: LEFT for a removed line; `file` for a file-level anchor.
            side: c.side,
            subject_type: c.subject_type,
            severity: findings.get(idx).map(effective_severity),
            category: findings.get(idx).map(|f| f.category).unwrap_or_default(),
            finding_index: idx,
            body: c.body,
            ..InlineCommentOut::default()
        })
        .collect();
    // Carry the authoritative inline/summary partition by finding identity so the
    // summary body never drops a finding that shares a (file, line) with an inline
    // one (#1414 silent-omission fix).
    result.inline_finding_indices = plan.inline_indices;
    let offset = result.findings.len();
    let withheld = result
        .withheld_findings
        .iter()
        .enumerate()
        .map(|(i, w)| UnanchoredFinding {
            finding_index: offset + i,
            reason: UnanchoredReason::Withheld(reason_class(&w.reason).to_string()),
        });
    result.unanchored = plan.unanchored.into_iter().chain(withheld).collect();
}

/// Cap a Degraded run's APPROVE at APPROVE_WITH_RESERVATIONS.
///
/// Why: a Degraded review is non-authoritative, so it must never emit a clean
/// APPROVE (#10226 cond2, owner ruling D06). The status, grade and banner stay,
/// because the code-intelligence consumer reads `degraded` and the grade.
/// What: on `status == Degraded` and `verdict == Approve`, sets the verdict to
/// `ApproveWithReservations` and mirrors it into any JSON in `review_body`.
/// Every other verdict, and every non-Degraded run, is left unchanged.
/// Test: `cap_degraded_approve_only_moves_a_degraded_approve`,
/// `run_review_degraded_approve_is_capped_at_approve_with_reservations`,
/// `run_review_mapreduce_degraded_approve_is_capped_at_approve_with_reservations`.
pub(super) fn cap_degraded_approve(result: &mut ReviewResult) {
    if result.status != ReviewStatus::Degraded || result.verdict != Verdict::Approve {
        return;
    }
    result.verdict = Verdict::ApproveWithReservations;
    result.review_body = crate::pipeline::grade_reconcile::reconcile_review_body_verdict(
        &result.review_body,
        &result.verdict,
    );
}

/// Apply post-or-log finalisation (Phase 1, #582) for a completed review.
///
/// Why: single exit path so live/dry policy is applied exactly once.
/// What: caps a Degraded APPROVE, builds `PostContext` from result fields,
/// and delegates to `finalize_review`.
/// Test: `post::tests` cover branch selection; runner tests assert dry-run.
pub(super) async fn finalize_run(
    mut result: ReviewResult,
    config: &ReviewConfig,
    input: &ReviewInput,
    dedup: Option<&Arc<DedupStore>>,
) -> ReviewResult {
    // #10226: cond2 owner ruling D06 — both review paths reach this one call.
    cap_degraded_approve(&mut result);
    // Clone the dedup-key fields up front so `result` can be moved into
    // `finalize_review` while `PostContext` borrows the owned copies.
    let owner = result.owner.clone();
    let repo = result.repo.clone();
    let pr = result.pr_number;
    let head_sha = result.head_sha.clone();
    let post_ctx = PostContext {
        owner: &owner,
        repo: &repo,
        pr,
        head_sha: &head_sha,
        run_mode: input.run_mode,
        dedup,
    };
    finalize_review(
        result,
        config,
        input.trigger,
        input.allow_posting,
        input.write_log,
        input.print_result,
        post_ctx,
    )
    .await
}

/// Run every output-hygiene and grounding pass over a freshly parsed review.
///
/// Why: four passes must all run BEFORE grading, in this order, and they moved
/// here together when the #1873 pass pushed `runner.rs` over the 500-SLOC cap.
/// Keeping them in one function is also what keeps the unified path's ordering
/// visible beside the map-reduce path's, which runs the same four in
/// `mapreduce/mod.rs`.
/// What, in order:
///   1. `finding_hygiene::sanitize_findings` — drop self-negated / CoT-leaking
///      findings and demote the speculative ones (#4043, #4044, #4081, #5309).
///   2. `citation_check::enforce_citation_integrity` — drop any finding whose
///      cited path or quoted content the diff does not contain (#2881, #4042).
///   3. `absence_claim::drop_refuted_absence_claims` — drop any finding whose
///      premise is that a file is missing from a diff that contains it (#1873).
///   4. `quote_admission::admit_quoted_findings` — withhold any finding that
///      quotes no code, class `no_quote_pregate` (#10782).
///   5. `finding_hygiene::relax_verdict_if_evidence_wiped` — when 1–4 removed
///      every finding, the model's own verdict rested on the same evidence and
///      is relaxed with it (#4042, #4044).
///
/// Returns every finding passes 1–4 dropped, each with its reason, for the
/// caller to record in `ReviewResult::withheld_findings` (#4044; owner ruling
/// on #8905, 2026-09-30), and the model's verdict when pass 5 relaxed it, for
/// `settle_no_survivors` (#9188, option A).
/// Test: `run_review_outer_and_embedded_verdict_agree_after_severity_floor`,
/// `unified_path_emits_no_finding_citing_a_path_outside_the_diff`,
/// `run_review_records_self_negated_findings_as_withheld`.
pub(super) fn ground_parsed_findings(
    parsed: &mut crate::pipeline::parser::ParsedReview,
    filtered: &crate::pipeline::diff_analyzer::models::FilteredDiff,
    intent: Option<&str>,
    raw_diff: &str,
) -> (
    Vec<crate::models::WithheldFinding>,
    Option<crate::models::Verdict>,
) {
    let findings_before = parsed.findings.len();
    let mut withheld = Vec::new();
    crate::pipeline::finding_hygiene::sanitize_findings(&mut parsed.findings, &mut withheld);

    let cite_index = crate::pipeline::citation_check::DiffContentIndex::from_filtered(filtered);
    crate::pipeline::citation_check::enforce_citation_integrity(
        &mut parsed.findings,
        &cite_index,
        &mut withheld,
    );
    crate::pipeline::absence_claim::drop_refuted_absence_claims(
        &mut parsed.findings,
        &cite_index,
        &mut withheld,
    );
    // #10782: a finding that quotes no code never reaches grading or the gate.
    crate::pipeline::quote_admission::admit_quoted_findings(&mut parsed.findings, &mut withheld);
    // #10758: a declared as-is migration's carried-over code is not graded.
    crate::pipeline::author_intent::withhold_carried_over(
        intent,
        raw_diff,
        &mut parsed.findings,
        &mut withheld,
    );

    let wiped_model_verdict = crate::pipeline::finding_hygiene::relax_wiped_verdict(
        &mut parsed.verdict,
        &mut parsed.grade,
        findings_before,
        &parsed.findings,
    );
    (withheld, wiped_model_verdict)
}

// ─── Unit tests ───────────────────────────────────────────────────────────────
// Split into a sibling file to keep this file under the 500-line cap.

/// What the runner does with a `claim()` outcome.
///
/// Why: naming the outcomes makes the fail-closed rule reviewable in one place.
/// It used to be an inline `match` whose error arm proceeded with the review,
/// so a store failure produced an ungated live comment — and on the next
/// redelivery, another one.
/// What: `Proceed` owns the slot; `DuplicateSkip` short-circuits a review that
/// already ran to completion; `InProgressElsewhere` blocks a review that has
/// NOT run because another holder owns the slot (#5126); `Abort` carries the
/// reason a claim could not be established.
/// Test: `classify_claim_*` in `runner_tests.rs`.
pub(super) enum ClaimGate {
    /// This caller owns the review slot.
    Proceed,
    /// A completed review already exists for this head SHA.
    DuplicateSkip,
    /// Another holder owns a fresh in-progress claim; nothing was reviewed.
    InProgressElsewhere,
    /// The claim gate did not engage; abort without posting.
    Abort(String),
}

/// Decide what a `claim()` result means for the review about to run.
///
/// Why: #5064 — every `DedupError` means the same thing operationally. The
/// caller does not know whether this head SHA was already reviewed, and could
/// not record that it is reviewing it now. Proceeding posts an unguarded
/// comment; aborting drops the review. The webhook handler has already returned
/// 202 by this point (`service::webhook`), so GitHub will NOT redeliver — the
/// review is lost until a human re-requests it. That is still the better half
/// of the trade: a dropped review is visible and re-requestable, a duplicate
/// comment cannot be retracted. Every error aborts, `Contended` included, which
/// is the variant a stuck sibling process produces during a rolling upgrade.
/// What: maps `Ok(Claimed)` → `Proceed`, `Ok(Skipped)` → `DuplicateSkip`,
/// `Ok(InProgressElsewhere)` → `InProgressElsewhere` (#5126), and every `Err` →
/// `Abort` carrying the error's `Display`.
/// Test: `classify_claim_contended_aborts`, `classify_claim_open_error_aborts`,
/// `classify_claim_claimed_proceeds`, `classify_claim_skipped_is_duplicate`,
/// `stranded_in_progress_claim_is_not_a_duplicate_skip`.
pub(super) fn classify_claim(outcome: Result<ClaimOutcome, DedupError>) -> ClaimGate {
    match outcome {
        Ok(ClaimOutcome::Claimed) => ClaimGate::Proceed,
        Ok(ClaimOutcome::Skipped) => ClaimGate::DuplicateSkip,
        Ok(ClaimOutcome::InProgressElsewhere) => ClaimGate::InProgressElsewhere,
        Err(e) => ClaimGate::Abort(e.to_string()),
    }
}

/// Whether this review takes a dedup claim at all (#9348).
///
/// Why: the claim exists to make a live post idempotent (#5113). A run that
/// cannot post took it anyway and released it only on an abort, so a dry run
/// left an `InProgress` record that blocked a live review of the same head for
/// the whole `DEDUP_STALE_SECS` window.
/// What: true exactly when `decide_action` lets this input reach
/// `FinalizeAction::Post` on a GitHub source — the same question the runner's
/// #5113 and #6062 guards ask, and the same inputs `finalize_review` decides
/// on, so a run that claims is the only run that can post.
/// Test: `dry_run_leaves_no_in_progress_claim`,
/// `dry_run_never_claims_over_another_holder`.
pub(super) fn claims_dedup_slot(config: &ReviewConfig, input: &ReviewInput) -> bool {
    decide_action(config.dry_run, input.trigger, input.allow_posting, true) == FinalizeAction::Post
}

/// Take the dedup claim for this review's head SHA, or end the review (#582).
///
/// Why: moved out of `run_review` for `runner.rs`'s SLOC cap (#9192). A
/// completed claim for the same head SHA short-circuits the whole pipeline,
/// and a store error aborts without posting (#5064). A skipped run reports
/// `Verdict::Unknown`.
/// What: on a GitHub source with a head SHA, a wired store, and a run that can
/// post ([`claims_dedup_slot`], #9348), claims `(owner, repo, pr, head_sha)`
/// and maps the outcome through [`classify_claim`]: `Continue(result)`
/// proceeds, `Break(result)` is the finished result the runner returns. Every
/// other case is `Continue` with no claim taken.
/// Test: `live_run_on_a_completed_head_is_still_skipped`,
/// `a_skipped_run_reports_unknown`,
/// `stranded_in_progress_claim_is_not_a_duplicate_skip`,
/// `failed_claim_abort_does_not_delete_another_processes_record`,
/// `dry_run_leaves_no_in_progress_claim`.
pub(super) async fn claim_slot(
    config: &ReviewConfig,
    input: &ReviewInput,
    deps: &ReviewDeps,
    mut result: ReviewResult,
    is_local: bool,
) -> ControlFlow<ReviewResult, ReviewResult> {
    let (owner, repo, pr_number) = (result.owner.clone(), result.repo.clone(), result.pr_number);
    let head_sha = result.head_sha.clone();
    // #9348: a run that cannot post holds no claim, so it strands none.
    let Some(store) = deps
        .dedup
        .as_ref()
        .filter(|_| !is_local && !head_sha.is_empty() && claims_dedup_slot(config, input))
    else {
        return ControlFlow::Continue(result);
    };
    match classify_claim(store.claim(&owner, &repo, pr_number, &head_sha).await) {
        ClaimGate::DuplicateSkip => {
            info!(
                owner = %owner,
                repo = %repo,
                pr = pr_number,
                head_sha = %head_sha,
                "dedup: a completed review already exists for this head SHA — skipping"
            );
            result.verdict = Verdict::Unknown;
            result.error = Some("skipped: duplicate of a completed review".to_string());
            // #14413: the only state that proves a finished review.
            result.duplicate_of_finished = true;
            result.dry_run = true;
            // #1877: `result.findings` is empty here (no LLM call happened
            // yet) but keep the sync explicit rather than relying on the
            // `ReviewResult::new()` default staying 0 forever.
            result.findings_count = result.findings.len();
            // #9310: no reviewer ran for this result.
            result.verdict_status = Some(crate::models::VerdictStatus::NoReviewerOutput);
            ControlFlow::Break(result)
        }
        // #5126: the slot is held by someone else, so this review never
        // ran. Report that, never a verdict.
        ClaimGate::InProgressElsewhere => {
            warn!(
                owner = %owner,
                repo = %repo,
                pr = pr_number,
                head_sha = %head_sha,
                "dedup: another holder owns the in-progress claim — not reviewed"
            );
            let stale_secs = crate::config::constants::DEDUP_STALE_SECS;
            result.verdict = Verdict::Unknown;
            result.error = Some(format!(
                "not reviewed: another review holds the in-progress dedup claim for \
                 head SHA {head_sha}; it clears when that review finishes or after \
                 {stale_secs}s"
            ));
            // NotHeld — this review never acquired the claim, so it must
            // not delete the holder's record.
            ControlFlow::Break(abort_dry(result, config, input, deps, DedupClaim::NotHeld).await)
        }
        ClaimGate::Proceed => {
            debug!(head_sha = %head_sha, "dedup: claimed review slot");
            ControlFlow::Continue(result)
        }
        // #5064: the claim gate did not engage — abort rather than post.
        ClaimGate::Abort(reason) => {
            error!(
                owner = %owner,
                repo = %repo,
                pr = pr_number,
                head_sha = %head_sha,
                "dedup claim failed — aborting without posting: {reason}"
            );
            result.error = Some(format!("dedup claim unavailable: {reason}"));
            // #5064: NotHeld — this review never acquired the claim, so it
            // must not delete whatever record is on disk.
            ControlFlow::Break(abort_dry(result, config, input, deps, DedupClaim::NotHeld).await)
        }
    }
}

#[cfg(test)]
#[path = "runner_helpers_tests.rs"]
mod tests;
