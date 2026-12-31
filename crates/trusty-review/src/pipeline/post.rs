//! Post-or-log finalisation — the live/dry-run decision (Phase 1, #582).
//!
//! Why: a completed review must either be *posted* to the PR (live) or merely
//! *logged* (dry-run).  Concentrating that decision — and its fail-safe error
//! handling — in one place keeps `runner.rs` focused on the pipeline stages and
//! keeps the policy testable in isolation.  The decision folds three inputs:
//! the global `dry_run` flag, the trigger classification, and a hard
//! `allow_posting` belt (false for `compare`/`--local-diff`).
//!
//! What: `finalize_review` applies the effective-dry-run formula; when live it
//! resolves a token through the dual-mode auth abstraction and posts a PR review
//! comment and settles the dedup claim; when dry it writes the JSON/MD log.
//! Every GitHub / dedup error is logged and swallowed — a post failure must
//! never crash a review (fail-safe), and falls back to leaving the result
//! flagged dry-run.
//!
//! `format_review_footer` renders the compact metadata footer appended to
//! `review_body` before posting or returning — ensuring the footer is identical
//! in the GitHub comment and the dry-run/MCP response (closes #728).
//!
//! Test: `effective_dry_run` math lives in `trigger`; the post/log branch
//! selection is covered by `decide_action_*` here; `format_review_footer` is
//! covered by `footer_format_known_tuple` and `footer_thousands_separator`; the
//! live happy path is covered by `#[ignore]` integration tests (needs a live PR).

use std::sync::Arc;

use tracing::{error, info, warn};

use crate::{
    config::ReviewConfig,
    integrations::github::{
        AuthStrategy, GithubClient, GithubError, RunMode,
        posting::{GITHUB_API, ReviewPostError, post_pr_review_at},
    },
    models::{Finding, ReviewResult, Verdict},
    pipeline::{
        output::{print_review_result, write_review_log},
        trigger::{TriggerDecision, effective_dry_run},
    },
    store::DedupStore,
};

// ─── Metadata footer (closes #728) ───────────────────────────────────────────

/// Render the compact metadata footer appended to every completed review body.
///
/// Why: the GitHub PR comment and the MCP `review_pr` structured response both
/// expose `review_body`, but neither previously recorded which model produced the
/// review or how much it cost — making reviews hard to audit at a glance.
/// Appending the footer here (before the post/log branch) ensures a single source
/// of truth: the same footer text appears in the live GitHub comment AND in the
/// dry-run / MCP response, so callers see exactly what was (or would be) posted
/// (closes #728, #732).
/// What: formats one line `[Grade: <g> · ]🤖 Reviewed by Trusty-Review (\`<model>\`) · tokens ↑<in> ↓<out> · est. $<cost>`
/// where the grade prefix is included when `grade` is `Some`, token counts use
/// thousands separators, and cost is rounded to 3 decimal places (e.g. `$0.066`).
/// An empty model string is rendered as `(unknown)` so the line is always well-formed.
/// A Bedrock ARN model shows with its account id masked, and an
/// application-inference-profile ARN (#9200) or any unpriced cost (`None`,
/// #13849) shows `est. unpriced` in place of a dollar figure.
/// Test: `footer_format_known_tuple` (exact-string regression for the sample
/// tuple from #728), `footer_format_with_grade` (grade-prefixed form from #732),
/// `footer_thousands_separator` (boundary at 1 000),
/// `footer_masks_the_account_and_says_unpriced_for_an_application_profile`,
/// `footer_says_unpriced_for_an_unpriced_cost`.
pub fn format_review_footer(
    grade: Option<&str>,
    model: &str,
    input_tokens: u32,
    output_tokens: u32,
    cost_usd: Option<f64>,
) -> String {
    // #9200: the footer is posted publicly; never show an ARN's account id.
    let model_display = if model.is_empty() {
        "(unknown)".to_string()
    } else {
        crate::llm::bedrock::arn::mask_account_ids(model).into_owned()
    };
    // Format token counts with locale-style thousands separators (groups of 3).
    let in_fmt = format_with_thousands(input_tokens);
    let out_fmt = format_with_thousands(output_tokens);
    // Round cost to 3 decimal places; strip trailing zeros after the 3rd digit.
    // #9200: an application inference profile's $0 is not a measured cost.
    let bare_model = crate::llm::strip_provider_prefix(model);
    // #13849: an unpriced cost is `None`; never render it as `$0`.
    let cost_fmt = match cost_usd {
        Some(cost) if !crate::llm::bedrock::arn::is_unpriced(bare_model) => {
            format!("${}", format_cost(cost))
        }
        _ => "unpriced".to_string(),
    };
    let grade_prefix = match grade {
        Some(g) if !g.is_empty() => format!("Grade: {g} · "),
        _ => String::new(),
    };
    format!(
        "\n---\n{grade_prefix}🤖 Reviewed by Trusty-Review (`{model_display}`) · tokens ↑{in_fmt} ↓{out_fmt} · est. {cost_fmt}"
    )
}

/// Format a `u32` integer with comma thousands separators.
///
/// Why: token counts in the footer must be human-readable (e.g. `13,499`);
/// Rust's standard library does not provide locale-aware formatting.
/// What: splits the decimal representation into groups of three from the right,
/// joining them with commas.
/// Test: `footer_thousands_separator`.
fn format_with_thousands(n: u32) -> String {
    let s = n.to_string();
    let bytes = s.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len + len / 3);
    for (i, &b) in bytes.iter().enumerate() {
        if i > 0 && (len - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(b as char);
    }
    out
}

/// Format a cost in USD to a compact, sensibly-rounded string.
///
/// Why: `f64` default Display produces too many or too few digits (e.g.
/// `0.06626699999` or `0.1`); the footer needs a fixed-width, readable form.
/// What: renders at 3 decimal places, then strips trailing zeros so `$0.100`
/// becomes `$0.1` but `$0.066` stays `$0.066`.  A zero cost renders as `$0`.
/// Test: covered transitively by `footer_format_known_tuple`.
fn format_cost(cost_usd: f64) -> String {
    if cost_usd == 0.0 {
        return "0".to_string();
    }
    // 3 decimal places covers sub-cent precision without excessive noise.
    let raw = format!("{cost_usd:.3}");
    // Strip trailing zeros after the decimal point, but keep at least one digit.
    let trimmed = raw.trim_end_matches('0');
    // If we stripped all fractional digits, keep the decimal point + one zero.
    if trimmed.ends_with('.') {
        format!("{trimmed}0")
    } else {
        trimmed.to_string()
    }
}

/// The finalisation action selected for a completed review.
///
/// Why: separating the *decision* from the *side effect* lets the branch
/// selection be unit-tested without a network or filesystem, while the runner
/// still gets a single `finalize_review` call.
/// What: `Post` means attempt a live PR comment; `LogOnly` means write the
/// dry-run log.
/// Test: `decide_action_live_posts`, `decide_action_dry_logs`,
/// `decide_action_disallowed_logs`, `decide_action_local_logs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FinalizeAction {
    /// Post the review live as a GitHub PR review comment.
    Post,
    /// Write a dry-run log only; do not post.
    LogOnly,
}

/// Decide whether a completed review should be posted or only logged.
///
/// Why: the live-vs-dry choice has three gates that must all agree — the
/// effective-dry-run formula (config flag folded with the trigger), the hard
/// `allow_posting` belt, and the requirement that the diff actually came from a
/// GitHub PR (a local diff has nowhere to post).  Centralising the conjunction
/// avoids subtly different copies in the runner and the service.
/// What: returns `Post` only when posting is allowed, the source is a GitHub PR,
/// and the effective decision is *not* dry-run; otherwise `LogOnly`.
/// Test: `decide_action_live_posts`, `decide_action_dry_logs`,
/// `decide_action_disallowed_logs`, `decide_action_local_logs`.
pub fn decide_action(
    config_dry_run: bool,
    trigger: TriggerDecision,
    allow_posting: bool,
    is_github_source: bool,
) -> FinalizeAction {
    let dry = effective_dry_run(config_dry_run, trigger);
    if !dry && allow_posting && is_github_source {
        FinalizeAction::Post
    } else {
        FinalizeAction::LogOnly
    }
}

/// Why a surface's reviews run dry, when they cannot run live at all (#4254).
///
/// Why: a health endpoint that reports the raw `config.dry_run` answers a
/// different question from the one the caller asked. `review_health` reported
/// `dry_run: false` while every `review_pr` on the same process returned
/// `dry_run: true` and posted nothing, because the MCP tools pass
/// `allow_posting: false` and `TriggerDecision::ForceDryRun` — two gates the
/// config flag never sees. A caller that trusts the config flag believes
/// reviews reach GitHub when they cannot.
/// What: the sentence a health payload carries beside an effective `dry_run` of
/// `true`, naming which gate decided it. `None` when the surface would post.
/// Test: `surface_dry_run_reason_names_the_deciding_gate`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DryRunReason {
    /// The surface never posts: it hard-codes `allow_posting: false` and/or
    /// `TriggerDecision::ForceDryRun`, regardless of configuration.
    SurfaceNeverPosts,
    /// The surface would post, but the operator configured dry-run
    /// (`PR_INTELLIGENCE_DRY_RUN`).
    ConfiguredDryRun,
}

impl DryRunReason {
    /// The reason as the sentence a health payload renders.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SurfaceNeverPosts => {
                "this surface never posts to GitHub — its reviews always run dry \
                 (allow_posting=false and/or force_dry_run), independent of \
                 PR_INTELLIGENCE_DRY_RUN"
            }
            Self::ConfiguredDryRun => {
                "PR_INTELLIGENCE_DRY_RUN is set — reviews run dry and post nothing"
            }
        }
    }
}

/// The `dry_run` a review invoked through one surface actually executes with.
///
/// Why: #4254 — `review_health` read `config.dry_run` while the review path read
/// [`decide_action`]. Two computations of one fact drift, and this one drifted
/// silently: nothing errored, reviews simply stopped reaching GitHub while the
/// health endpoint kept saying they did. Every health surface now derives its
/// answer from the SAME function, passed the SAME posting posture constants its
/// own review path passes.
/// What: returns the effective dry-run plus, when it is `true`, which gate
/// decided it. `is_github_source: true` is assumed — a health endpoint is asked
/// about the surface, not about one diff's origin, and a local diff can only
/// make a live surface drier, never the reverse.
/// Test: `surface_dry_run_matches_decide_action`,
/// `surface_dry_run_reason_names_the_deciding_gate`.
pub fn surface_dry_run(
    config_dry_run: bool,
    trigger: TriggerDecision,
    allow_posting: bool,
) -> (bool, Option<DryRunReason>) {
    if decide_action(config_dry_run, trigger, allow_posting, true) == FinalizeAction::Post {
        return (false, None);
    }
    // A surface that would post with the config flag cleared is dry only because
    // the operator asked for it; one that stays dry either way never posts.
    let reason = if decide_action(false, trigger, allow_posting, true) == FinalizeAction::Post {
        DryRunReason::ConfiguredDryRun
    } else {
        DryRunReason::SurfaceNeverPosts
    };
    (true, Some(reason))
}

/// Count the findings nothing rendered a judgment on (#4459).
///
/// Why: both canonical exits — `finalize_review` here and `abort_dry` in
/// `runner_helpers` — owe the caller the same number, and two copies of the
/// predicate would drift the moment a `VerifyOutcome` variant is added.
/// What: counts findings whose recorded outcome answers true to
/// `VerifyOutcome::is_unverified`. A finding with no outcome at all is NOT
/// counted — it was never a verification candidate, the same state as
/// `Skipped`.
/// Test: `unverified_count_matches_the_unverified_findings`.
pub(crate) fn count_unverified(findings: &[Finding]) -> usize {
    findings
        .iter()
        .filter(|f| f.verified.as_ref().is_some_and(|v| v.is_unverified()))
        .count()
}

/// Context the runner passes to `finalize_review` for the post path.
///
/// Why: posting needs the PR coordinates, the run mode (to select the auth
/// strategy), and the optional dedup store (to settle the claim); bundling
/// them avoids a long argument list.
/// What: a plain owned bundle; `dedup` is `None` when dedup is disabled.
/// Test: used by the runner; the post path itself is `#[ignore]` integration.
pub struct PostContext<'a> {
    /// GitHub organisation / owner.
    pub owner: &'a str,
    /// Repository name.
    pub repo: &'a str,
    /// Pull request number.
    pub pr: u64,
    /// Head commit SHA (dedup key). Empty when the PR-metadata fetch failed —
    /// `finalize_review` then refuses to post, because an unkeyed claim cannot
    /// be completed and a re-run would duplicate the comment (#6062).
    pub head_sha: &'a str,
    /// Run mode selecting the auth strategy (CLI=PAT/`gh`, Serve=App).
    pub run_mode: RunMode,
    /// Optional dedup store whose claim is settled on a successful post.
    pub dedup: Option<&'a Arc<DedupStore>>,
}

/// Finalise a completed review: post it live, or write a dry-run log.
///
/// Why: the single exit point for `run_review` so every code path applies the
/// same post-or-log policy and the same fail-safe error handling.
/// What: computes the action via `decide_action`, then downgrades `Post` to
/// `LogOnly` when the context carries no head SHA — the dedup claim is keyed on
/// it, so posting unkeyed leaves the run with no defence against a duplicate on
/// re-run (#6062). On `Post`, resolves a token
/// through the auth abstraction and posts a PR review comment (setting
/// `posted=true`, `dry_run=false` and settling the dedup claim on success, see
/// `settle_claim_after_post`); on `LogOnly` (or any post failure) writes the dry-run log. A
/// failed post releases the claim when no comment can exist (#9348).  Prints
/// the result to STDOUT when `print_result` is set.  Never returns an error —
/// failures degrade to a logged dry-run.  Also syncs `findings_count` to
/// `findings.len()` (#1877) so every completed review (unified or map-reduce)
/// carries the authoritative count regardless of exit path.
/// Test: `decide_action_*` cover the branch; the live post is `#[ignore]`;
/// `findings_count_matches_len_on_completed_review`,
/// `finalize_review_does_not_post_without_a_head_sha`,
/// `failed_post_releases_its_claim`, `connect_failure_releases_its_claim`.
pub async fn finalize_review(
    result: ReviewResult,
    config: &ReviewConfig,
    trigger: TriggerDecision,
    allow_posting: bool,
    write_log: bool,
    print_result: bool,
    post_ctx: PostContext<'_>,
) -> ReviewResult {
    finalize_review_at(
        GITHUB_API,
        result,
        config,
        trigger,
        allow_posting,
        write_log,
        print_result,
        post_ctx,
    )
    .await
}

/// [`finalize_review`] posting to the GitHub API root `api` (#9348).
///
/// Why: a test aims `api` at a closed local port to drive a connect failure
/// through the whole finalise path with no network.
/// What: the body of [`finalize_review`]; production passes `GITHUB_API`.
/// Test: `connect_failure_releases_its_claim`.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn finalize_review_at(
    api: &str,
    mut result: ReviewResult,
    config: &ReviewConfig,
    trigger: TriggerDecision,
    allow_posting: bool,
    write_log: bool,
    print_result: bool,
    post_ctx: PostContext<'_>,
) -> ReviewResult {
    // #1877: keep the authoritative findings_count in sync at this canonical
    // completed-review exit point (covers both the unified and map-reduce
    // paths, which both funnel through `finalize_run` → here).
    result.findings_count = result.findings.len();
    // #4459: same rationale one field over — report how many findings nothing
    // verified, so a review whose verifier was unreachable does not read clean.
    // #8904: plus the findings the verifier round withheld unjudged.
    result.unverified_count = count_unverified(&result.findings) + result.withheld_unverified_count;
    // #9188: the typed withheld counts, synced beside `findings_count`.
    crate::pipeline::withheld_contract::sync_withheld_counts(&mut result);
    // #9310: the final severity, once, after every effort demotion.
    crate::pipeline::severity::stamp_severities(&mut result);

    // #4044: the narrative summary was written BEFORE the verification round on
    // both paths, so it can still cite a finding the verifier refuted as a merge
    // blocker.  Prepend the correction here — the one exit both paths funnel
    // through — so the qualifier reaches the posted comment and the returned
    // result alike.  No-op when nothing was refuted.
    result.review_body = crate::pipeline::verification_notice::prepend_verification_notice(
        &result.review_body,
        &result.findings,
    );
    // #11899: name every loaded and skipped repo skill (DOC-93 RS-26); empty without one.
    let skills_notice = crate::pipeline::repo_skills::body_notice(result.repo_skills.as_ref());
    result.review_body.push_str(&skills_notice);

    // Append the metadata footer to review_body BEFORE the post/log branch so
    // the footer is identical in the live GitHub comment (which reads
    // result.review_body via build_review_comment_body) and in the returned
    // ReviewResult (which the MCP wrapper serialises as structured output).
    // This is the single source of truth required by #728 (token/cost) and
    // #732 (grade prefix). build_review_comment_body in posting.rs must NOT
    // generate its own footer — it should render result.review_body which
    // already carries this footer line.
    let footer = format_review_footer(
        result.grade.as_deref(),
        &result.model,
        result.input_tokens,
        result.output_tokens,
        result.cost_estimate_usd,
    );
    result.review_body.push_str(&footer);
    // #9200: mask an ARN model's account id once the footer has read the raw
    // id, so the posted VerdictBlock JSON and every later reader see it masked.
    result.model = crate::llm::bedrock::arn::mask_account_ids(&result.model).into_owned();

    let is_github = !post_ctx.owner.is_empty() && post_ctx.owner != "local";
    let mut action = decide_action(config.dry_run, trigger, allow_posting, is_github);

    // #6062: empty head_sha is fail-closed — no claim, no post
    if action == FinalizeAction::Post && post_ctx.head_sha.is_empty() {
        error!(
            owner = post_ctx.owner,
            repo = post_ctx.repo,
            pr = post_ctx.pr,
            "no head SHA to key the dedup claim — logging instead of posting (#6062)"
        );
        append_error(
            &mut result,
            "not posted: no head SHA, so the dedup claim cannot be completed and a \
             re-run could post a duplicate comment (#6062)",
        );
        action = FinalizeAction::LogOnly;
    }

    match action {
        FinalizeAction::Post => {
            match post_live(api, &mut result, config, &post_ctx).await {
                Ok(()) => {
                    result.posted = true;
                    result.dry_run = false;
                    info!(
                        owner = post_ctx.owner,
                        repo = post_ctx.repo,
                        pr = post_ctx.pr,
                        verdict = %result.verdict,
                        "review posted live to GitHub PR"
                    );
                    settle_claim_after_post(&mut result, &post_ctx).await;
                }
                Err(failure) => {
                    // Fail-safe: posting failed → fall back to a dry-run log so
                    // the review is still inspectable, and surface the error.
                    let e = failure.error();
                    warn!("live post failed (falling back to dry-run log): {e}");
                    result.dry_run = true;
                    append_error(&mut result, &format!("post failed: {e}"));
                    // #9348: release so a retry can run — but only when no
                    // comment can exist; see `PostFailure::may_have_landed`.
                    release_after_failed_post(&failure, &post_ctx).await;
                    write_review_log(&result, &config.log_dir);
                }
            }
        }
        FinalizeAction::LogOnly => {
            result.dry_run = true;
            if write_log {
                write_review_log(&result, &config.log_dir);
            }
        }
    }

    if print_result {
        print_review_result(&result);
    }

    result
}

/// Settle the dedup claim of a review that was just posted (#14413).
///
/// Why: a posted UNKNOWN used to complete the claim, so its commit was never
/// reviewed again.
/// What: a posted UNKNOWN releases the claim until `MAX_UNKNOWN_POSTS` of them
/// were posted for the commit, then completes it. Any other verdict completes
/// it. When the UNKNOWN count cannot be written, the reason is added to
/// `result.error` and the claim stays in progress until it ages out, so nothing
/// posts again at once.
/// Test: `posted_unknown_releases_its_claim_and_a_second_run_reviews`,
/// `repeated_drain_passes_post_unknown_at_most_three_times`,
/// `a_failed_release_after_a_posted_unknown_is_reported`.
async fn settle_claim_after_post(result: &mut ReviewResult, ctx: &PostContext<'_>) {
    let Some(store) = ctx.dedup.filter(|_| !ctx.head_sha.is_empty()) else {
        return;
    };
    let (owner, repo, pr, sha) = (ctx.owner, ctx.repo, ctx.pr, ctx.head_sha);
    if result.verdict == Verdict::Unknown {
        match store.record_unknown_post(owner, repo, pr, sha).await {
            Ok(posts) => info!(owner, repo, pr, posts, "posted UNKNOWN counted"),
            Err(e) => {
                error!("dedup claim not released after a posted UNKNOWN: {e}");
                append_error(
                    result,
                    &format!("posted UNKNOWN, but its dedup claim could not be released: {e}"),
                );
            }
        }
        return;
    }
    // #5064: the comment is already posted, so there is nothing left to fail
    // closed on. The InProgress claim still suppresses redelivery until it ages
    // out, but an operator needs to see this, so it is an error.
    if let Err(e) = store.complete(owner, repo, pr, sha).await {
        error!("dedup complete() failed after a live post: {e}");
    }
}

/// Add `reason` to `result.error`, after any reason already there (#14133).
///
/// Why: a coverage error set before the post hid why the review was not posted.
/// Test: `drain_retries_a_failed_post_behind_an_unread_reply`.
fn append_error(result: &mut ReviewResult, reason: &str) {
    result.error = Some(match result.error.take() {
        Some(earlier) => format!("{earlier}; {reason}"),
        None => reason.to_string(),
    });
}

/// A failed live post, split by whether the review POST was sent (#9348).
///
/// Why: a failed post must release its dedup claim so a retry can run, but
/// only when no comment can exist — releasing after a comment landed lets the
/// retry post a second one (#5113).
/// What: `NotSent` failed before the POST left (client build, token
/// resolution) or in its connect phase (DNS, refused, connect timeout);
/// `Sent` failed after the request may have reached GitHub.
/// Test: `post_failure_releases_only_when_no_comment_can_exist`.
#[derive(Debug)]
enum PostFailure {
    /// No request reached GitHub.
    NotSent(GithubError),
    /// The review POST was sent; GitHub may or may not have created it.
    Sent(GithubError),
}

impl From<ReviewPostError> for PostFailure {
    // #9348: a connect-phase failure reached no one, so it is `NotSent`.
    fn from(failure: ReviewPostError) -> Self {
        if failure.sent {
            Self::Sent(failure.error)
        } else {
            Self::NotSent(failure.error)
        }
    }
}

impl PostFailure {
    /// The underlying GitHub error.
    fn error(&self) -> &GithubError {
        match self {
            Self::NotSent(e) | Self::Sent(e) => e,
        }
    }

    /// Whether GitHub may have created the review despite the error (#9348).
    ///
    /// Why: `post_pr_review` is one POST, so a review exists only if that POST
    /// reached GitHub and GitHub accepted it.
    /// What: `NotSent` → false. A 4xx answer → false: GitHub rejected the
    /// request (bad token, unknown PR, invalid inline line) and the review
    /// endpoint creates nothing on a rejection. Anything else → true: a 5xx
    /// can follow a write that committed, a transport error once connected
    /// can be a timeout on a request GitHub processed, and a body-read or parse
    /// failure follows a 2xx that created the review.
    /// Test: `post_failure_releases_only_when_no_comment_can_exist`.
    fn may_have_landed(&self) -> bool {
        match self {
            Self::NotSent(_) => false,
            Self::Sent(GithubError::Api { status, .. }) => !(400..500).contains(status),
            Self::Sent(_) => true,
        }
    }
}

/// Release the dedup claim after a live post that failed (#9348).
///
/// Why: before #9348 a failed post kept its `InProgress` claim, so a retry of
/// the same head failed with `InProgressElsewhere` for `DEDUP_STALE_SECS`.
/// What: releases when [`PostFailure::may_have_landed`] is false. When it is
/// true the claim stays `InProgress`: a retry inside the stale window reports
/// "not reviewed" rather than risk a duplicate comment, and the claim still
/// ages out, so it never blocks forever. A release error is logged; the
/// record then ages out the same way.
/// Test: `failed_post_releases_its_claim`,
/// `post_failure_releases_only_when_no_comment_can_exist`.
async fn release_after_failed_post(failure: &PostFailure, ctx: &PostContext<'_>) {
    if failure.may_have_landed() {
        warn!("live post may have reached GitHub — keeping the dedup claim until it ages out");
        return;
    }
    if let Some(store) = ctx.dedup
        && !ctx.head_sha.is_empty()
        && let Err(e) = store
            .release(ctx.owner, ctx.repo, ctx.pr, ctx.head_sha)
            .await
    {
        warn!("dedup release() after a failed post failed (non-fatal): {e}");
    }
}

/// Resolve a token via the auth abstraction and post the PR review comment.
///
/// Why: the live side effect, isolated so its `?`-based error flow stays clean
/// while `finalize_review` owns the fail-safe swallowing.
/// What: selects the auth strategy from the run mode, resolves a token for the
/// owner, and POSTs the review comment; on success copies the posted-review
/// HTML URL into the result. A failure says whether the POST was sent (#9348).
/// Test: network-bound; covered by `#[ignore]` integration tests;
/// `failed_post_releases_its_claim` and `connect_failure_releases_its_claim`
/// cover the not-sent failures.
async fn post_live(
    api: &str,
    result: &mut ReviewResult,
    config: &ReviewConfig,
    ctx: &PostContext<'_>,
) -> Result<(), PostFailure> {
    let client = GithubClient::new().map_err(PostFailure::NotSent)?;
    let strategy = AuthStrategy::select(ctx.run_mode, None);
    let token = strategy
        .resolve_token(&client, config, ctx.owner)
        .await
        .map_err(PostFailure::NotSent)?;
    let posted = post_pr_review_at(api, &client, ctx.owner, ctx.repo, ctx.pr, &token, result)
        .await
        .map_err(PostFailure::from)?;
    if !posted.html_url.is_empty() {
        // Stash the posted-review URL on the result for the log / future updates.
        info!(review_url = %posted.html_url, "posted review URL");
    }
    Ok(())
}

// ─── Unit tests ───────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{Effort, VerifyOutcome};

    /// #4459: the count reports every finding nothing rendered a judgment on,
    /// and nothing else — a judged finding and one that was never a candidate
    /// both stay out of it.
    #[test]
    fn unverified_count_matches_the_unverified_findings() {
        let mk = |outcome: Option<VerifyOutcome>| {
            let mut f = Finding::new("src/a.rs", "logic", "a bug", "fix it", 0.9, Effort::Medium);
            f.verified = outcome;
            f
        };
        let findings = vec![
            mk(Some(VerifyOutcome::Confirmed)),
            mk(Some(VerifyOutcome::Refuted)),
            mk(Some(VerifyOutcome::Skipped)),
            mk(None),
            mk(Some(VerifyOutcome::ErrorRefuted {
                error_class: "AccessDenied".to_string(),
            })),
            mk(Some(VerifyOutcome::TruncationRefuted)),
            mk(Some(VerifyOutcome::Unverifiable {
                reason: "unreachable after 3 attempt(s)".to_string(),
            })),
        ];
        assert_eq!(count_unverified(&findings), 3);
        assert_eq!(count_unverified(&[]), 0);
    }

    // ── #6062: an empty head SHA is fail-closed ───────────────────────────────

    /// REGRESSION (#6062): `finalize_review` never posts a review it cannot key
    /// a dedup claim to.
    ///
    /// Why: `decide_action` reads only `is_github`, `allow_posting`, `trigger`
    /// and `dry_run`, so a GitHub run whose PR-metadata fetch failed reached
    /// `FinalizeAction::Post` with an empty `head_sha`; the `complete()` call is
    /// itself gated on `!head_sha.is_empty()`, so the comment posted with the
    /// claim never taken and never completed.
    /// What: a GitHub `PostContext` with an empty `head_sha`, `allow_posting`
    /// true and `dry_run` false — the exact shape that selects `Post`. The
    /// result must stay unposted and say why.
    /// Test: this test. Fails pre-fix: `post_live` ran and the error read
    /// `post failed: …` rather than naming the missing head SHA.
    #[tokio::test]
    async fn finalize_review_does_not_post_without_a_head_sha() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut config = ReviewConfig::load(None);
        config.dry_run = false;
        config.log_dir = dir.path().to_path_buf();

        let result = ReviewResult::new("acme", "backend", 42, "t", "u");
        let out = finalize_review(
            result,
            &config,
            TriggerDecision::None,
            true,
            false,
            false,
            PostContext {
                owner: "acme",
                repo: "backend",
                pr: 42,
                head_sha: "",
                run_mode: RunMode::Serve,
                dedup: None,
            },
        )
        .await;

        assert!(!out.posted, "an unkeyed review must never post");
        assert!(out.dry_run, "the fail-closed path stays dry-run");
        let error = out.error.expect("the downgrade must explain itself");
        assert!(
            error.contains("head SHA"),
            "the error must name the missing dedup key: {error}"
        );
    }

    /// #9348: a failed post releases its claim only when no comment can
    /// exist. Releasing after a comment landed would let the retry post a
    /// second one (#5113), so every sent failure but a 4xx keeps the claim
    /// until it ages out.
    /// Test: this test.
    #[test]
    fn post_failure_releases_only_when_no_comment_can_exist() {
        let api = |status| GithubError::Api {
            status,
            body: String::new(),
        };
        let transport = || GithubError::Transport("timed out".to_string());
        // #9348: what `post_pr_review_at` reports for a refused connection.
        let refused = ReviewPostError {
            error: GithubError::Transport("connection refused".to_string()),
            sent: false,
        };
        let timed_out = ReviewPostError {
            error: transport(),
            sent: true,
        };
        let cases = [
            (PostFailure::from(refused), false),
            (PostFailure::from(timed_out), true),
            (PostFailure::NotSent(GithubError::MissingToken), false),
            (PostFailure::NotSent(transport()), false),
            (PostFailure::Sent(api(401)), false),
            (PostFailure::Sent(api(422)), false),
            (PostFailure::Sent(api(502)), true),
            (PostFailure::Sent(transport()), true),
        ];
        for (failure, landed) in cases {
            assert_eq!(failure.may_have_landed(), landed, "{failure:?}");
        }
    }

    // ── Footer rendering ──────────────────────────────────────────────────────

    /// Exact-string regression for the no-grade form from issue #728.
    ///
    /// Why: the footer format is a user-facing string that must not drift
    /// silently; an exact assertion catches any change to separators, arrows,
    /// or emoji.
    /// What: asserts the full footer line for grade=None,
    ///   model=us.anthropic.claude-sonnet-4-6, in=13499, out=1718, cost=0.066267.
    /// Test: this test itself (no network, no FS).
    #[test]
    fn footer_format_known_tuple() {
        let footer = format_review_footer(
            None,
            "us.anthropic.claude-sonnet-4-6",
            13499,
            1718,
            Some(0.066_267),
        );
        assert_eq!(
            footer,
            "\n---\n🤖 Reviewed by Trusty-Review (`us.anthropic.claude-sonnet-4-6`) · tokens ↑13,499 ↓1,718 · est. $0.066"
        );
    }

    /// Exact-string regression for the grade-prefixed form from issue #732.
    ///
    /// Why: the consolidated footer must prepend the grade when present, using
    /// the same thousands separators and cost rounding as the #728 no-grade form.
    /// Any format drift is caught immediately by this exact assertion.
    /// What: asserts the full footer line for grade=B+,
    ///   model=us.anthropic.claude-sonnet-4-6, in=13499, out=1718, cost=0.066267
    ///   → `Grade: B+ · 🤖 Reviewed by Trusty-Review (\`us.anthropic.claude-sonnet-4-6\`) · tokens ↑13,499 ↓1,718 · est. $0.066`
    /// Test: this test itself (no network, no FS).
    #[test]
    fn footer_format_with_grade() {
        let footer = format_review_footer(
            Some("B+"),
            "us.anthropic.claude-sonnet-4-6",
            13499,
            1718,
            Some(0.066_267),
        );
        assert_eq!(
            footer,
            "\n---\nGrade: B+ · 🤖 Reviewed by Trusty-Review (`us.anthropic.claude-sonnet-4-6`) · tokens ↑13,499 ↓1,718 · est. $0.066"
        );
    }

    /// Verify thousands-separator boundary at exactly 1 000.
    ///
    /// Why: the formatter uses modular arithmetic; 1 000 is the smallest value
    /// that triggers a separator and is easy to verify manually.
    /// What: asserts `1000` → `"1,000"` and `999` → `"999"`.
    /// Test: this test itself.
    #[test]
    fn footer_thousands_separator() {
        assert_eq!(format_with_thousands(1000), "1,000");
        assert_eq!(format_with_thousands(999), "999");
        assert_eq!(format_with_thousands(1_000_000), "1,000,000");
        assert_eq!(format_with_thousands(0), "0");
    }

    /// Empty model slug renders as `(unknown)`.
    ///
    /// Why: early-abort paths (fail-safe APPROVE) may return before the LLM
    /// model field is filled in; the footer must still be well-formed.
    /// What: asserts the footer contains `(unknown)` when model is empty.
    /// Test: this test itself.
    #[test]
    fn footer_empty_model_renders_unknown() {
        let footer = format_review_footer(None, "", 10, 5, Some(0.001));
        assert!(
            footer.contains("`(unknown)`"),
            "empty model must render as (unknown): {footer}"
        );
    }

    /// Zero cost renders as `$0` (not `$0.000`).
    ///
    /// Why: some providers (e.g. local models, tests) report zero cost; the
    /// trailing-zero strip must produce a clean `$0`.
    /// What: asserts cost=0.0 → `$0`.
    /// Test: this test itself.
    #[test]
    fn footer_zero_cost() {
        let footer = format_review_footer(None, "my-model", 1, 1, Some(0.0));
        assert!(
            footer.contains("$0"),
            "zero cost must render as $0: {footer}"
        );
        assert!(
            !footer.contains("$0."),
            "zero cost must not have decimal: {footer}"
        );
    }

    /// #13849: an unpriced cost renders `est. unpriced`, never `$0`.
    ///
    /// Why: a `$0` footer on an unknown model reads as a measured, free review.
    /// What: asserts cost=None on a plain model id → `est. unpriced`, no `$`.
    /// Test: this test itself.
    #[test]
    fn footer_says_unpriced_for_an_unpriced_cost() {
        let footer = format_review_footer(None, "us.example.unknown-1:0", 10, 5, None);
        assert!(footer.ends_with("est. unpriced"), "{footer}");
        assert!(
            !footer.contains('$'),
            "unpriced must show no dollar figure: {footer}"
        );
    }

    // ── Finalisation-action branch selection ──────────────────────────────────

    #[test]
    fn decide_action_live_posts() {
        // config live (dry_run=false), no trigger override, posting allowed,
        // GitHub source → Post.
        assert_eq!(
            decide_action(false, TriggerDecision::None, true, true),
            FinalizeAction::Post
        );
    }

    #[test]
    fn decide_action_force_live_overrides_dry_config() {
        // config dry, but trigger forces live → Post.
        assert_eq!(
            decide_action(true, TriggerDecision::ForceLive, true, true),
            FinalizeAction::Post
        );
    }

    #[test]
    fn decide_action_dry_logs() {
        // config dry, no override → LogOnly even with posting allowed.
        assert_eq!(
            decide_action(true, TriggerDecision::None, true, true),
            FinalizeAction::LogOnly
        );
    }

    #[test]
    fn decide_action_force_dry_run_overrides_live_config() {
        // config live, but trigger forces dry → LogOnly.
        assert_eq!(
            decide_action(false, TriggerDecision::ForceDryRun, true, true),
            FinalizeAction::LogOnly
        );
    }

    /// #4254: the health answer and the review behaviour are the SAME
    /// computation — `surface_dry_run` agrees with `decide_action` on every
    /// combination of the three inputs.
    #[test]
    fn surface_dry_run_matches_decide_action() {
        for config_dry in [false, true] {
            for trigger in [
                TriggerDecision::None,
                TriggerDecision::ForceLive,
                TriggerDecision::ForceDryRun,
            ] {
                for allow in [false, true] {
                    let (dry, _) = surface_dry_run(config_dry, trigger, allow);
                    let posts =
                        decide_action(config_dry, trigger, allow, true) == FinalizeAction::Post;
                    assert_eq!(
                        dry, !posts,
                        "config_dry={config_dry} trigger={trigger:?} allow={allow}"
                    );
                }
            }
        }
    }

    /// #4254: a caller told `dry_run: true` is told which gate decided it — the
    /// surface's own hard-coded posture, or the operator's config flag.
    #[test]
    fn surface_dry_run_reason_names_the_deciding_gate() {
        // The MCP / RPC review surfaces: never post, whatever the config says.
        assert_eq!(
            surface_dry_run(false, TriggerDecision::ForceDryRun, false),
            (true, Some(DryRunReason::SurfaceNeverPosts))
        );
        // A posting surface the operator put in dry-run.
        assert_eq!(
            surface_dry_run(true, TriggerDecision::None, true),
            (true, Some(DryRunReason::ConfiguredDryRun))
        );
        // A posting surface running live carries no reason.
        assert_eq!(
            surface_dry_run(false, TriggerDecision::None, true),
            (false, None)
        );
    }

    #[test]
    fn decide_action_disallowed_logs() {
        // Posting disallowed (compare mode) → LogOnly even when live.
        assert_eq!(
            decide_action(false, TriggerDecision::ForceLive, false, true),
            FinalizeAction::LogOnly
        );
    }

    #[test]
    fn decide_action_local_logs() {
        // Local diff (no GitHub source) can never post → LogOnly.
        assert_eq!(
            decide_action(false, TriggerDecision::ForceLive, true, false),
            FinalizeAction::LogOnly
        );
    }
}
