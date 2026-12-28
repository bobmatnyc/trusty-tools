//! Driving a held webhook delivery through the review pipeline (#5192).
//!
//! Why: #5182 gave `trusty-review` a UDS listener that takes durable ownership
//! of a relayed delivery and acknowledges it. The ack is what lets
//! `trusty-console` delete its only copy, so from that moment the delivery is
//! this crate's responsibility — and nothing here discharged it. A
//! `review_requested` event reached a JSON file under
//! `~/…/trusty-review/webhook-inbox/` and stopped: no review, no comment, and a
//! console health signal that read green because the hand-off had succeeded.
//!
//! What: [`ReviewProcessor`] is the [`DeliveryProcessor`] the listener drains
//! into. [`classify_review_event`] is the only copy of the action filter — it
//! was shared with the legacy HTTP route until #5181 retired that route, and it
//! now decides for the one remaining path. [`ConfiguredReviewPipeline`] builds the LLM,
//! verifier, search, analyze and dedup dependencies **lazily**, on the first
//! actionable delivery — a listener that is spawned and never given work must
//! not pay for a Bedrock liveness probe.
//!
//! 🔴 Two decisions carry the correctness of this module.
//!
//! * **`DedupNeed::Required`.** The drain runs with `allow_posting: true`, so
//!   without the durable claim gate a redelivery — which the relay contract
//!   explicitly permits ([`RelayDelivery::attempts`]) — posts a second review
//!   comment on the same PR. A locked or unopenable store is therefore a
//!   retryable failure, never a downgrade to `dedup: None` (#5064).
//! * **The retryable/permanent split.** A body that is not decodable JSON can
//!   never succeed, so it is quarantined at once rather than retried against
//!   bytes that will not change. Everything reachable over the network — the
//!   provider, GitHub, trusty-search — is retryable, so a delivery is kept while
//!   the world is temporarily broken.
//!
//! 🔴 **`closed` and `merged` deliveries are not acted on by anything, on
//! purpose (#5181).** They reach [`classify_review_event`], come back
//! [`ReviewEventVerdict::Ignored`], and are recorded as
//! [`Disposition::Ignored`] with the reason — the drain writes them to its
//! processed ledger before unlinking the entry, so the delivery is accounted
//! for rather than dropped. Nothing runs afterwards.
//!
//! That is a deletion, not a relocation. The outcome poll those deliveries used
//! to schedule slept for an hour, which a console-supervised process that exits
//! on SIGTERM cannot honour; the owner ruled it deleted along with the legacy
//! HTTP route that was its only trigger. Do not read `Ignored` here as "ignored
//! pending a handler elsewhere" — there is no handler, here or elsewhere, and
//! reinstating one is new work with a durable design of its own. ADR-0034 §5.
//!
//! Test: `webhook_drain_tests.rs`.

use std::future::Future;
use std::sync::Arc;

use anyhow::{Context as _, Result};
use base64::Engine as _;
use trusty_common::webhook_relay::{DeliveryProcessor, Disposition, ProcessFailure, RelayDelivery};

use crate::config::{InvocationSurface, ReviewConfig};
use crate::integrations::github::RunMode;
use crate::models::{ReviewResult, Verdict};
use crate::pipeline::post::{FinalizeAction, decide_action};
use crate::pipeline::pr_index::{IndexPin, resolve_pr_index};
use crate::pipeline::{
    DiffSource, ReviewDeps, ReviewInput, ReviewOptions, classify_review_request,
    enforce_verifier_liveness, run_review_with,
};
use crate::store::DedupNeed;

/// GitHub event this crate acts on.
pub const PR_EVENT: &str = "pull_request";

/// The only action that dispatches a review (spec REV-702).
pub const REVIEW_ACTION: &str = "review_requested";

/// The PR one actionable delivery points at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewTarget {
    /// Repository owner login.
    pub owner: String,
    /// Repository name.
    pub repo: String,
    /// Pull request number.
    pub pr: u64,
    /// Head commit SHA, empty when the payload omits it.
    pub head_sha: String,
    /// Requested reviewer login, which decides force-live vs force-dry-run
    /// (REV-703).
    pub requested_reviewer: Option<String>,
}

/// What one webhook payload turned out to be.
///
/// Test: `classify_accepts_a_review_request`,
/// `classify_ignores_a_non_pull_request_event`,
/// `classify_ignores_an_action_that_is_not_review_requested`,
/// `classify_reports_a_payload_with_no_pr_number_as_malformed`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReviewEventVerdict {
    /// Review this PR.
    Actionable(ReviewTarget),
    /// Nothing to do, and that is the correct outcome.
    Ignored(String),
    /// The payload cannot be acted on and never will be.
    Malformed(String),
}

/// Decide what a `{event, body}` pair asks for.
///
/// Why: the single copy of the filter. `service::webhook` called it too until
/// [#5181] retired that route, which removed a transport and not a policy.
///
/// A `closed` (merged or not) delivery lands in
/// [`ReviewEventVerdict::Ignored`] here and nothing acts on it afterwards —
/// see the module docs for why that is a deletion rather than a gap.
///
/// [#5181]: https://github.com/bobmatnyc/trusty-tools/issues/5181
///
/// Test: the four `classify_*` cases, plus
/// `classify_ignores_a_merged_pull_request` and
/// `drain_records_a_merged_delivery_as_ignored_rather_than_dropping_it`.
pub fn classify_review_event(event: &str, body: &[u8]) -> ReviewEventVerdict {
    if event != PR_EVENT {
        return ReviewEventVerdict::Ignored(format!("event {event:?} is not {PR_EVENT:?}"));
    }
    let payload: serde_json::Value = match serde_json::from_slice(body) {
        Ok(v) => v,
        Err(e) => return ReviewEventVerdict::Malformed(format!("body is not valid JSON: {e}")),
    };
    let action = payload.get("action").and_then(|v| v.as_str()).unwrap_or("");
    if action != REVIEW_ACTION {
        return ReviewEventVerdict::Ignored(format!("action {action:?} is not {REVIEW_ACTION:?}"));
    }

    let pr = payload
        .get("pull_request")
        .and_then(|p| p.get("number"))
        .and_then(serde_json::Value::as_u64);
    let owner = payload
        .get("repository")
        .and_then(|r| r.get("owner"))
        .and_then(|o| o.get("login"))
        .and_then(serde_json::Value::as_str);
    let repo = payload
        .get("repository")
        .and_then(|r| r.get("name"))
        .and_then(serde_json::Value::as_str);

    let (Some(pr), Some(owner), Some(repo)) = (pr, owner, repo) else {
        return ReviewEventVerdict::Malformed(
            "payload is missing pull_request.number or repository owner/name".to_string(),
        );
    };
    ReviewEventVerdict::Actionable(ReviewTarget {
        owner: owner.to_string(),
        repo: repo.to_string(),
        pr,
        head_sha: payload
            .get("pull_request")
            .and_then(|p| p.get("head"))
            .and_then(|h| h.get("sha"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string(),
        requested_reviewer: payload
            .get("requested_reviewer")
            .and_then(|r| r.get("login"))
            .and_then(serde_json::Value::as_str)
            .map(str::to_string),
    })
}

/// A review that did not run because a finished one covers the commit (#14413).
///
/// Why: [`ReviewPipeline::review`] is public and returns `Result<()>`, so the
/// outcome travels as an error type that [`ReviewProcessor`] downcasts. It never
/// reads the message.
/// Test: `drain_ignores_a_duplicate_of_a_finished_review`.
#[derive(Debug, thiserror::Error)]
#[error("a finished review already covers this commit")]
struct FinishedDuplicate;

/// The review one actionable delivery causes.
///
/// Why: the seam a test needs. "A delivery whose pipeline fails is kept, not
/// counted and not lost" is unprovable against a processor whose only failure
/// mode is a network call, because whether that call fails depends on the
/// machine the suite runs on.
/// Test: `processor_reports_a_failed_pipeline_as_retryable`.
#[async_trait::async_trait]
pub trait ReviewPipeline: Send + Sync + 'static {
    /// Review `target`, or say why it could not be reviewed.
    async fn review(&self, target: &ReviewTarget) -> Result<()>;
}

/// The real pipeline, with its dependencies built on first use.
///
/// Why lazy: console spawns this process on a delivery and keeps it warm; a
/// spawn that never sees actionable work must not pay for a provider build and
/// a verifier liveness probe. Why `OnceCell` rather than rebuilding per
/// delivery: the dedup store takes an exclusive lock, so a second open inside
/// one process would fail.
pub struct ConfiguredReviewPipeline {
    config: ReviewConfig,
    built: tokio::sync::OnceCell<Built>,
}

/// The config the deps were built from, plus those deps. `config.search_index`
/// is only the pin: each target resolves its own index (#8651).
struct Built {
    config: ReviewConfig,
    deps: ReviewDeps,
}

impl ConfiguredReviewPipeline {
    /// Build a pipeline that will resolve its dependencies on first use.
    pub fn new(config: ReviewConfig) -> Self {
        Self {
            config,
            built: tokio::sync::OnceCell::new(),
        }
    }

    /// Resolve the dependencies, once.
    ///
    /// # Errors
    ///
    /// A provider build failure, a failed verifier liveness gate, or a dedup
    /// store that cannot be opened. Each leaves the delivery held and retried.
    async fn built(&self) -> Result<&Built> {
        self.built
            .get_or_try_init(|| build_deps(self.config.clone()))
            .await
    }
}

/// Build everything `run_review` needs, the way `serve` builds it.
///
/// Mirrors `commands::serve::build_app_state` deliberately: the drain runs the
/// same pipeline the HTTP webhook route ran, so it must not run it with weaker
/// dependencies. In particular `DedupNeed::Required` — see the module docs.
async fn build_deps(mut config: ReviewConfig) -> Result<Built> {
    let reviewer_model = config.role_models.reviewer.model.clone();
    let default_provider = config.role_models.reviewer.provider.clone();
    let llm = crate::llm::build_provider(&reviewer_model, &default_provider, &config)
        .await
        .map_err(|e| anyhow::anyhow!("build the reviewer LLM provider: {e}"))?;

    let verifier = crate::llm::build_verifier_required(&config).await?;
    enforce_verifier_liveness(&mut config, verifier.as_ref())
        .await
        .map_err(|reason| anyhow::anyhow!(reason))?;

    let search = crate::integrations::search_client::HttpSearchClient::from_config(&config)
        .map_err(|e| anyhow::anyhow!("build the search client: {e}"))?;
    // #8651: no build-time `resolve_index` — each target resolves its own repo's
    // index in `review_target_with`, so one cached index never serves every repo.
    let analyze =
        crate::integrations::subprocess_analyze_client::SubprocessAnalyzeClient::from_config(
            &config,
        )
        .map_err(|e| anyhow::anyhow!("build the analyze client: {e}"))?;

    // #5064 / #5192: the drain posts, so the claim gate is mandatory. A store
    // that cannot be opened is an error here and is retried, never a silent
    // `dedup: None` that lets a redelivery comment twice.
    let dedup = crate::store::open_dedup_for(&config.log_dir, DedupNeed::Required)
        .context("open the dedup store for the webhook drain")?;

    Ok(Built {
        config,
        deps: ReviewDeps {
            llm,
            verifier,
            search: Arc::new(search),
            analyze: Some(Arc::new(analyze)),
            dedup,
        },
    })
}

#[async_trait::async_trait]
impl ReviewPipeline for ConfiguredReviewPipeline {
    async fn review(&self, target: &ReviewTarget) -> Result<()> {
        let built = self.built().await?;
        review_target_with(
            &built.config,
            built.deps.clone(),
            target,
            |config, input, deps| async move {
                // #11899 step 2: repo skills read through the Contents API.
                run_review_with(&config, input, deps, hosted_review_options())
                    .await
                    .result
            },
        )
        .await
    }
}

/// The options every hosted webhook review runs with (#11899).
///
/// Why: the hosted path has no checkout, so the repo's review skills are read
/// at the PR base SHA through the Contents API (DOC-93 RS-38).
/// What: default options plus [`ReviewOptions::with_hosted_repo_skills`].
/// Test: `hosted_review_options_read_through_the_contents_api`.
pub(crate) fn hosted_review_options() -> ReviewOptions {
    ReviewOptions::default().with_hosted_repo_skills()
}

/// Review one target under its own repo's index, with the review step injected.
///
/// Why: the drain reused the index resolved when the pipeline was first built
/// for every `ReviewTarget`, so a PR in any other repo was reviewed — and the
/// review posted — against the wrong index (#8651). Taking the runner as a
/// parameter lets a test see the config each target's review receives.
/// What: resolves the index per `target.owner`/`target.repo` on the `Hosted`
/// surface (`base.search_index` is only the pin), applies it to a clone of
/// `base` and to `deps`, builds the posting `ReviewInput`, and runs `run`. An
/// unresolvable index — no index for the repo, or an unreadable registry while
/// search is required — is an `Err`, so the delivery is kept and retried.
///
/// # Errors
///
/// The index resolution failure, the [`retry_reason`] of the review, or
/// [`FinishedDuplicate`] when the commit already has a finished review.
///
/// Test: `drain_reviews_each_repo_against_its_own_index`,
/// `drain_keeps_a_delivery_whose_index_cannot_be_resolved`.
pub(crate) async fn review_target_with<R, F>(
    base: &ReviewConfig,
    deps: ReviewDeps,
    target: &ReviewTarget,
    run: R,
) -> Result<()>
where
    R: FnOnce(ReviewConfig, ReviewInput, ReviewDeps) -> F,
    F: Future<Output = ReviewResult>,
{
    // #8651: the target repo's own index, never the build-time cached one.
    let index = resolve_pr_index(
        deps.search.as_ref(),
        base,
        InvocationSurface::Hosted,
        &target.owner,
        &target.repo,
        // #8651: unattended — the startup index is a hint, never a pin.
        IndexPin::Prefer,
    )
    .await?;
    let (config, deps) = index.apply(base, deps);
    let trigger = classify_review_request(&config, target.requested_reviewer.as_deref());
    let input = ReviewInput {
        diff_source: DiffSource::Github {
            owner: target.owner.clone(),
            repo: target.repo.clone(),
            pr: target.pr,
            // Resolved by `run_review` via `resolve_diff_token` (#1880).
            token: String::new(),
        },
        reviewer_model: config.role_models.reviewer.model.clone(),
        write_log: true,
        print_result: false,
        trigger,
        run_mode: RunMode::Serve,
        allow_posting: true,
        caller_context: crate::pipeline::runner::CallerContext::default(),
        // The hosted webhook bot CAN post to a real PR, so it keeps the
        // strict `Hosted` default and never silently degrades (REV-011).
        surface: InvocationSurface::Hosted,
    };

    // #14133: the same question `finalize_review` asks, so the drain knows
    // whether an unposted review was ever going to be posted.
    let posts =
        decide_action(config.dry_run, trigger, input.allow_posting, true) == FinalizeAction::Post;

    let result = run(config, input, deps).await;
    // #14413: a retry cannot change this outcome.
    if result.duplicate_of_finished {
        return Err(FinishedDuplicate.into());
    }
    if let Some(reason) = retry_reason(&result, posts) {
        anyhow::bail!(reason);
    }
    tracing::info!(
        pr = target.pr,
        verdict = %result.verdict,
        posted = result.posted,
        findings = result.findings.len(),
        "webhook drain review complete"
    );
    Ok(())
}

/// Why a finished review's delivery must be retried; `None` accepts it (#14133).
///
/// Why: `error` also names the files a usable review could not read. Retrying on
/// it paid for the same dry run on every attempt, and sent the delivery of a
/// review that had been posted to quarantine.
/// What: with `posts` (this run was meant to post):
///
/// - a posted review is accepted, whatever its `error`, which includes a posted
///   UNKNOWN whose claim could not be released (#14413);
/// - an UNKNOWN verdict is retried only when it carries an `error`; without one
///   the model itself answered UNKNOWN;
/// - a review that was meant to post and carries an `error` is retried, which
///   covers a failed post and a duplicate of an unfinished review (a duplicate
///   of a finished one never gets here, #14413);
/// - anything else is accepted.
///
/// Test: `retry_reason_covers_every_outcome`,
/// `drain_accepts_a_posted_review_with_an_unread_reply`,
/// `drain_retries_a_failed_post_behind_an_unread_reply`.
fn retry_reason(result: &ReviewResult, posts: bool) -> Option<String> {
    if result.posted {
        return None;
    }
    result
        .error
        .clone()
        .filter(|_| posts || result.verdict == Verdict::Unknown)
}

/// The drain's view of this crate's pipeline.
///
/// Test: `webhook_drain_tests.rs` — `processor_*`.
#[derive(Clone)]
pub struct ReviewProcessor {
    pipeline: Arc<dyn ReviewPipeline>,
}

impl std::fmt::Debug for ReviewProcessor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReviewProcessor").finish_non_exhaustive()
    }
}

impl ReviewProcessor {
    /// Build a processor that runs the real pipeline against `config`.
    pub fn new(config: ReviewConfig) -> Self {
        Self::with_pipeline(Arc::new(ConfiguredReviewPipeline::new(config)))
    }

    /// Build a processor over a supplied pipeline.
    pub fn with_pipeline(pipeline: Arc<dyn ReviewPipeline>) -> Self {
        Self { pipeline }
    }
}

#[async_trait::async_trait]
impl DeliveryProcessor for ReviewProcessor {
    /// Map a pipeline outcome onto a drain disposition — which is what decides
    /// whether the delivery is removed, retried, or quarantined.
    ///
    /// Test: `processor_ignores_a_non_review_request`,
    /// `processor_reports_an_undecodable_body_as_permanent`,
    /// `processor_reports_a_failed_pipeline_as_retryable`,
    /// `processor_runs_the_pipeline_for_a_review_request`,
    /// `drain_ignores_a_duplicate_of_a_finished_review`.
    async fn process(&self, delivery: &RelayDelivery) -> Result<Disposition, ProcessFailure> {
        let body = base64::engine::general_purpose::STANDARD
            .decode(&delivery.body_b64)
            .map_err(|e| {
                ProcessFailure::permanent(format!("relayed body is not valid base64: {e}"))
            })?;

        match classify_review_event(&delivery.event, &body) {
            ReviewEventVerdict::Ignored(reason) => Ok(Disposition::Ignored { reason }),
            ReviewEventVerdict::Malformed(reason) => Err(ProcessFailure::permanent(reason)),
            ReviewEventVerdict::Actionable(target) => match self.pipeline.review(&target).await {
                Ok(()) => Ok(Disposition::Processed),
                // #14413: the work this delivery asks for is already done.
                Err(e) if e.is::<FinishedDuplicate>() => Ok(Disposition::Ignored {
                    reason: format!("{}/{}#{}: {e}", target.owner, target.repo, target.pr),
                }),
                Err(e) => Err(ProcessFailure::retryable(format!(
                    "reviewing {}/{}#{} failed: {e:#}",
                    target.owner, target.repo, target.pr
                ))),
            },
        }
    }
}

#[cfg(test)]
#[path = "webhook_drain_tests.rs"]
mod tests;
