//! Review pipeline runner — top-level orchestration loop.
//!
//! Why: single entry point for CLI `run`/`compare` and the webhook service.
//! What: diff → context gate (#590) → context → LLM → parse → grade (#732)
//! → verify (#583) → post-or-log (#582).  Returns a `ReviewResult` on all paths.
//!
//! Deferred: suppression (#584), issue upsert (#585), multi-pass enrichment.
//!
//! Test: `run_review_with_fake_provider_approves`,
//! `run_review_fail_safe_on_llm_error`,
//! `run_review_local_diff_skips_github`,
//! `run_review_dedup_skips_completed`.

use std::sync::Arc;

use tracing::{debug, error, info, warn};

use super::runner_coverage::load_coverage_contrib;
#[path = "runner_truncation.rs"]
mod truncation;
use super::author_intent::with_intent_section; // #10758
#[cfg(test)]
use super::runner_helpers::{ClaimGate, classify_claim}; // #8904: moved for SLOC headroom
use super::runner_helpers::{
    DedupClaim, abort_dry, apply_grade_and_floor, attach_inline_comments, build_author_rationale,
    claim_slot, content_or_abort, finalize_run, ground_parsed_findings, mark_no_head_sha_abort,
    pr_url_of, resolve_diff_token, subject_of,
};
#[cfg(test)]
use crate::store::{ClaimOutcome, DedupError};
use crate::{
    config::{
        DiffStats, InvocationSurface, MapReduceConfig, ReviewConfig, ReviewPath, select_review_mode,
    },
    coverage::{CoverageVerdictContrib, apply_coverage_floor},
    integrations::{analyze_client::AnalyzeClient, github::RunMode, search_client::SearchClient},
    llm::LlmProvider,
    models::{ReviewResult, ReviewStatus, Verdict},
    pipeline::{
        caller_preamble::consume_context_preamble,
        context_gate::{GateOutcome, degraded_banner, preflight_context_detailed},
        diff::{
            DiffSource, diff_was_truncated, extract_changed_files, extract_identifiers,
            truncate_diff,
        },
        diff_analyzer::DiffAnalyzer, // noise filter (Stages A+B); #624
        optional_context::{
            ReviewOptions,
            ReviewOutcome,
            assemble::{PrBody, apply_caller_context, refs_for_review}, // #9188 D, #9192, #9197
            docs::{DocsCall, apply_docs},                              // #9193
            files::{FilesCall, apply_files},                           // #9195
            ledger::ContextLedger,
            linked_issues::{LinkedIssuesCall, apply_linked_issues}, // #9197 B2b
            probes::ContextRows,                                    // #9194
            seams::{PrHead, load_diff_via, pr_meta_via},
            symbols_apply::{SymbolsCall, apply_symbols}, // #9196
        },
        parser::parse_review_reply, // #9310: tool-call replies parse their input only
        post::{FinalizeAction, decide_action},
        prompt::{ReviewPrMeta, build_review_prompt_with_sections}, // #9197
        reasoning::reviewer_call,                                  // #13849
        runner_context::{gather_context, gather_external_context_md},
        runner_mapreduce::{MapReduceRun, run_mapreduce_branch},
        trigger::TriggerDecision,
        verdict_status::judged_review, // #9310: verdict and ruling-50 grade floor
        verify_posted::{GateInputs, gate_then_verify},
        withheld_contract::regrade_from_survivors, // #9188 J
    },
    store::DedupStore,
};
pub(super) use truncation::is_truncated; // #14133: shared with the map stage
#[cfg(test)]
use truncation::{
    DEFAULT_TRUNCATION_TOKEN_RATIO, TRUNCATION_TOKEN_RATIO_ENV, truncation_token_ratio,
};

// ─── Pipeline input ───────────────────────────────────────────────────────────

/// Optional caller-supplied PR context (#1618).
///
/// Why: a caller (CI, editor, MCP) often has richer context than the bare diff —
/// the PR description prose, the human review/issue discussion (author rationale),
/// and any related/referenced source the diff depends on.  On the local-diff path
/// there is NO GitHub fetch, so the caller is the ONLY source of this context.
/// Threading it lets the reviewer see the author's intent and lets the adversarial
/// verifier refute a finding the author has already empirically addressed.
/// What: three optional prose blocks, all `None` by default so every existing
/// construction site is a one-line `caller_context: CallerContext::default()`.
/// The reviewer renders all three as labelled sections; the verifier receives the
/// description + discussion as author rationale.  Provider-agnostic — no
/// integration-specific shape, just free-form caller prose.
/// Test: `prompt_includes_caller_context`, `verify_request_includes_author_rationale`.
#[derive(Debug, Default, Clone)]
pub struct CallerContext {
    /// PR body/description prose.
    pub pr_description: Option<String>,
    /// Concatenated human review/issue comments — author rationale.
    pub pr_discussion: Option<String>,
    /// Caller-supplied referenced/related code or domain context.
    pub referenced_code: Option<String>,
    /// Free-text author intent, e.g. "as-is legacy migration" (#10758).
    pub author_intent: Option<String>,
}

/// All inputs for a single review run.
///
/// Why: grouping the inputs into a struct avoids long function signatures and
/// makes the `compare` subcommand easy to implement (same input, multiple
/// models).
/// What: contains the diff source, config reference, model override, and
/// injected service clients.
/// Test: used directly by all runner tests.
pub struct ReviewInput {
    /// Where to obtain the diff (GitHub PR or local file).
    pub diff_source: DiffSource,
    /// Reviewer model id (may differ from config default in `compare` mode).
    pub reviewer_model: String,
    /// Whether to actually write the log file (false in `compare` mode to
    /// avoid cluttering the log dir with partial results).
    pub write_log: bool,
    /// Print the result to STDOUT after the run.
    pub print_result: bool,
    /// Trigger override deciding live-post vs dry-run (Phase 1, #582 / REV-703).
    ///
    /// `None` (the default) means "defer to the global `config.dry_run` flag";
    /// the webhook handler sets `ForceLive`/`ForceDryRun` from the requested
    /// reviewer.  CLI `run`/`compare` leave this `None` (and `compare` stays
    /// dry-run because it never enables posting).
    pub trigger: TriggerDecision,
    /// Run mode that selects the GitHub auth strategy (CLI=PAT/`gh`, Serve=App).
    ///
    /// Determines how the runner resolves a token for posting / metadata fetch.
    pub run_mode: RunMode,
    /// Whether the runner is allowed to post live at all.
    ///
    /// Why: a safety belt independent of the trigger — `compare` and
    /// `--local-diff` set this `false` so they can never post even if a trigger
    /// or config somehow forces live.  `run`/`serve` set it `true`.
    pub allow_posting: bool,
    /// Optional caller-supplied PR context (#1618): description, discussion, and
    /// referenced code.  `CallerContext::default()` (all `None`) for callers that
    /// have no extra context — unaffected behaviour.
    pub caller_context: CallerContext,
    /// Which kind of caller triggered this review (search-unreachable semantics
    /// fix) — decides the safe DEFAULT for `require_search` when the operator
    /// has not set an explicit override.
    ///
    /// `InvocationSurface::Hosted` (the type's `#[default]`) is the SAFE choice
    /// for any call site that is not explicitly known to be interactive: the
    /// webhook bot and CLI GitHub-PR runs, which CAN post to a real PR, must
    /// never silently degrade.  `InvocationSurface::Interactive` is set
    /// explicitly by the MCP tool handlers (`mcp::tools`) and by `run
    /// --local-diff`/`--base`/`--source-root` local reviews — surfaces that can
    /// never post to a real PR, so a diff-only DEGRADED review is safe and
    /// still useful when search is down.
    pub surface: InvocationSurface,
}

/// Injected service dependencies (trait objects for testability).
///
/// Why: the pipeline calls trusty-search and trusty-analyze via trait objects
/// so tests can inject fakes without a running daemon.
/// What: all fields are `Arc<dyn Trait>` for cheap cloning in `compare` mode.
/// Test: `run_review_with_fake_provider_approves`.
#[derive(Clone)]
pub struct ReviewDeps {
    /// LLM provider for the reviewer role.
    pub llm: Arc<dyn LlmProvider>,
    /// LLM provider for the verifier role (Phase 2, #583).  `None` disables the
    /// verification round (e.g. tests that don't exercise it, or when
    /// `config.verification.enabled` is false the caller passes `None`).
    pub verifier: Option<Arc<dyn LlmProvider>>,
    /// Code search client.  REQUIRED by default (#590): the required-context
    /// gate (`preflight_context`) skips the review when search is unreachable
    /// unless the operator opted out via `config.context.require_search = false`.
    pub search: Arc<dyn SearchClient>,
    /// Static analysis client.  REQUIRED by default (#590): the gate skips the
    /// review when analyze is unreachable/absent unless the operator opted out
    /// via `config.context.require_analyze = false`.  `None` is treated as
    /// "analyze unavailable" by the gate (a hard skip when required).
    pub analyze: Option<Arc<dyn AnalyzeClient>>,
    /// SHA-keyed dedup store (Phase 1, #582).  `None` disables dedup (e.g.
    /// `compare`, `--local-diff`, or tests that don't exercise it).  Store
    /// errors are fail-safe: logged, never fatal.
    pub dedup: Option<Arc<DedupStore>>,
}

// ─── Main runner ──────────────────────────────────────────────────────────────

/// Run the MVP review pipeline for a single PR / diff.
///
/// Why: the single entry point used by both the CLI `run` and `compare`
/// subcommands; ensures both take the same code path.
/// What: loads the diff, runs the required-context gate (#590), gathers context,
/// builds the prompt, calls the LLM, parses the response, and writes the log.
/// When a required context dependency is unavailable the review is SKIPPED (no
/// LLM call, `status = Skipped`).  Returns a `ReviewResult` even on pipeline
/// errors (fail-safe: verdict = APPROVE with an `error` field set).
/// Test: `run_review_with_fake_provider_approves`, `run_review_fail_safe_on_llm_error`,
/// `run_review_search_down_skips_when_required`,
/// `run_review_search_down_degraded_when_optout`,
/// `run_review_posting_without_dedup_store_fails_closed`,
/// `run_review_empty_head_sha_fails_closed_before_posting`.
pub async fn run_review(
    config: &ReviewConfig,
    input: ReviewInput,
    deps: ReviewDeps,
) -> ReviewResult {
    run_review_with(config, input, deps, ReviewOptions::default())
        .await
        .result
}

/// Run the review with the optional inputs in `options` (#9192).
///
/// Why: the owner ruled the library source-compatible, so new inputs arrive
/// through a new entry point rather than new fields on `CallerContext` or
/// `ReviewDeps`; [`run_review`] is this with `ReviewOptions::default()`.
/// What: runs the same pipeline as [`run_review`], plus each input
/// `options.request` turns on, and returns the result with the ledger of
/// sources those inputs used (empty unless one is on).
/// Test: `off_is_byte_identical_unified`, `off_is_byte_identical_mapreduce`,
/// `off_makes_no_extra_calls`.
pub async fn run_review_with(
    config: &ReviewConfig,
    input: ReviewInput,
    deps: ReviewDeps,
    options: ReviewOptions,
) -> ReviewOutcome {
    let mut ledger = ContextLedger::new(options.request.ledger_enabled());
    let result = run_pipeline(config, input, deps, &options, &mut ledger).await;
    ReviewOutcome {
        result,
        context_sources: ledger.into_records(),
    }
}

/// The review pipeline behind [`run_review_with`].
async fn run_pipeline(
    config: &ReviewConfig,
    mut input: ReviewInput,
    deps: ReviewDeps,
    options: &ReviewOptions,
    ledger: &mut ContextLedger,
) -> ReviewResult {
    // ── Step 1: determine owner/repo/pr from diff source ──────────────────
    // A non-GitHub source gets owner `LOCAL_OWNER`, the never-post sentinel.
    let (owner, repo, pr_number, is_local) = subject_of(&input.diff_source);

    let pr_url = pr_url_of(&owner, &repo, pr_number, is_local); // #11899: moved for SLOC headroom
    // #9015: no reviewer prompts (or configured voice), no review — before any
    // claim, fetch or model call.
    let subject = (owner.as_str(), repo.as_str(), pr_number, pr_url.as_str());
    let supplied = options.prompts.as_ref();
    let (prompts, voice_config) =
        match content_or_abort(supplied, subject, config, &input, &deps).await {
            std::ops::ControlFlow::Continue(content) => content,
            std::ops::ControlFlow::Break(aborted) => return aborted,
        };

    // ── Step 1b: posting requires the claim gate (#5113) ──────────────────
    // The dedup contract makes a live post idempotent, so a run that can reach
    // the post path without a store has no defence against a duplicate comment
    // on a re-run. `decide_action` is the single place that decides whether the
    // post path is reachable, so ask it rather than re-deriving the rule. This
    // runs before the PR-metadata fetch so an unguarded run costs nothing.
    if !is_local
        && deps.dedup.is_none()
        && decide_action(config.dry_run, input.trigger, input.allow_posting, true)
            == FinalizeAction::Post
    {
        error!(
            owner = %owner,
            repo = %repo,
            pr = pr_number,
            "posting is enabled with no dedup claim store — aborting without posting (#5113)"
        );
        let mut result = ReviewResult::new(
            owner.clone(),
            repo.clone(),
            pr_number,
            format!("PR #{pr_number}"),
            pr_url.clone(),
        );
        result.verdict = Verdict::Unknown;
        result.error = Some(
            "not reviewed: posting is enabled but no dedup claim store is configured, so a \
             re-run could post a duplicate comment (#5113)"
                .to_string(),
        );
        // NotHeld — no claim was ever attempted, let alone acquired.
        return abort_dry(result, config, &input, &deps, DedupClaim::NotHeld).await;
    }

    // ── Step 2: fetch PR metadata (skip for local-diff mode) ──────────────
    // #6062: the fetch failure's own reason travels with the empty head SHA —
    // the guard below reports both the consequence and the cause, so a run that
    // stops for a missing SHA still names the config an operator has to fix.
    // #9193: `head` also says whether the head is in a fork.
    let (pr_meta, head, meta_error): (ReviewPrMeta, PrHead, Option<String>) = if is_local {
        (ReviewPrMeta::default(), PrHead::default(), None)
    } else {
        let source = options.pr_source.as_deref(); // #9192: test seam; None in production
        match pr_meta_via(source, config, &owner, &repo, pr_number, input.run_mode).await {
            Ok((m, head)) => (m, head, None),
            Err(e) => {
                warn!("failed to fetch PR metadata: {e} — using empty metadata");
                (
                    ReviewPrMeta {
                        title: format!("PR #{pr_number}"),
                        body: String::new(),
                        author: String::new(),
                        url: pr_url.clone(),
                    },
                    PrHead::default(),
                    Some(e.to_string()),
                )
            }
        }
    };

    // Build a result skeleton with the PR identity filled in.
    let mut result = ReviewResult::new(
        owner.clone(),
        repo.clone(),
        pr_number,
        pr_meta.title.clone(),
        pr_url,
    );
    result.head_sha = head.sha.clone();

    // ── Step 2a: no head SHA, no post (#6062) ─────────────────────────────
    // The claim below and `finalize_review`'s `complete()` both key on the head
    // SHA, and `decide_action` never reads it — so a failed metadata fetch used
    // to review and post with the claim never taken and never completed, and a
    // retry after the same failure posted a duplicate. Ask `decide_action`
    // whether the post path is reachable, exactly as the #5113 guard does.
    if !is_local
        && head.sha.is_empty()
        && decide_action(config.dry_run, input.trigger, input.allow_posting, true)
            == FinalizeAction::Post
    {
        // #6062: empty head_sha is fail-closed — no claim, no post
        mark_no_head_sha_abort(&mut result, meta_error.as_deref());
        // NotHeld — no claim was ever attempted, let alone acquired.
        return abort_dry(result, config, &input, &deps, DedupClaim::NotHeld).await;
    }

    // ── Step 2b: dedup claim (Phase 1, #582) ──────────────────────────────
    // A completed claim for the same head SHA short-circuits the pipeline.
    let mut result = match claim_slot(config, &input, &deps, result, is_local).await {
        std::ops::ControlFlow::Break(done) => return done,
        std::ops::ControlFlow::Continue(result) => result,
    };

    // ── Step 2c: resolve the GitHub token for the diff fetch (#1880) ──────
    // `DiffSource::Github` may carry an empty placeholder token (service-path
    // callers defer resolution here); resolve it now via the run-mode's
    // `AuthStrategy` rather than letting `load_diff` send an empty bearer
    // token and surface an opaque 401 from GitHub.
    let diff_source = match resolve_diff_token(&input.diff_source, config, input.run_mode).await {
        Ok(source) => source,
        Err(e) => {
            warn!("failed to resolve GitHub token for diff fetch: {e}");
            result.error = Some(format!("GitHub token resolution failed: {e}"));
            return abort_dry(result, config, &input, &deps, DedupClaim::Held).await;
        }
    };

    // ── Step 3: load, filter (DiffAnalyzer Stages A+B), and truncate diff ─
    // truncate_diff is the final safety net after noise filtering (REV-209).
    let raw_diff = match load_diff_via(options.pr_source.as_deref(), &diff_source).await {
        Ok(d) => d,
        Err(e) => {
            warn!("failed to load diff: {e}");
            result.error = Some(format!("diff load failed: {e}"));
            return abort_dry(result, config, &input, &deps, DedupClaim::Held).await;
        }
    };
    // #8654: a `# Context:` preamble is caller context, never an unparsed section.
    let raw_diff = consume_context_preamble(raw_diff, &mut input.caller_context);
    let filtered = DiffAnalyzer::default().analyze(&raw_diff).await;
    let max = crate::config::constants::MAX_DIFF_CHARS;
    // #1660: render ONCE, bounded to `max`, for the actual prompt/served text
    // — NOT a second, unbounded render at `usize::MAX` just to learn a
    // length.  The exact untruncated length the selector needs comes from
    // `total_rendered_len` (arithmetic over segment lengths, no second string
    // materialized): `render_for_prompt`'s own truncation-marker decision is
    // deliberately conservative (it reserves headroom for the marker+suffix
    // before placing each segment), so a diff whose true length sits just
    // under `max` can still trip that marker — the marker alone is NOT a
    // reliable proxy for "untruncated length > MAX_DIFF_CHARS" (follow-up to
    // #1660's original fix). `would_truncate` below answers a different,
    // still-valid question — "was the text actually SERVED to the reviewer
    // cut" — which Step 3b's fail-closed guard needs and which the marker DOES
    // answer correctly.
    let diff = truncate_diff(&filtered.render_for_prompt(max));
    let would_truncate = diff_was_truncated(&diff);
    let diff_chars = filtered.total_rendered_len();
    debug!(orig = raw_diff.len(), filt = diff.len(), "diff filtered");

    // ── Step 3a: select review path (unified vs map-reduce) (#1643 / #680) ─
    // The selector decides per the `TRUSTY_REVIEW_MAP_MODE` heuristic: `auto`
    // routes to map-reduce when the unified render WOULD truncate (rendered
    // chars > MAX_DIFF_CHARS) OR the file count exceeds the threshold; `always`
    // forces map-reduce; `never` forces the unified path (today's behaviour).
    let mr_config = MapReduceConfig::from_env();
    let stats = DiffStats {
        diff_chars,
        file_count: filtered.files.len(),
    };
    let review_path = select_review_mode(stats, &mr_config);
    debug!(
        mode = %mr_config.mode,
        diff_chars = stats.diff_chars,
        file_count = stats.file_count,
        path = ?review_path,
        "review path selected"
    );

    // ── Step 3b: diff-truncation guard (#1638) — UNIFIED PATH ONLY ─────────
    // Only the unified path can truncate; the map-reduce path reviews per-file
    // with no truncation, so the fail-closed guard is now a backstop scoped to
    // the unified path (and to the pathological all-failed map-reduce case,
    // handled in `run_mapreduce_branch`).
    // The unified path renders the (noise-filtered) diff bounded to MAX_DIFF_CHARS;
    // for an over-cap diff `render_for_prompt` drops whole files at the END of the
    // diff (and `truncate_diff` cuts trailing hunks).  A changed function/method
    // signature in a dropped/cut region is then INVISIBLE to the reviewer — the
    // live symptom that motivated this fix (a `build(…, null)` signature cut off so
    // the reviewer could not see it).  Reviewing a partial diff yields a wrong /
    // incomplete verdict, so we fail CLOSED to UNKNOWN (consistent with the #1241
    // truncated-output guard and the #590 required-context gate) rather than
    // silently reviewing only the visible portion.  The map-reduce path (#680) will
    // later review over-cap diffs per-file with no truncation; until that fan-out
    // lands, fail-closed is the safe behaviour.
    if review_path == ReviewPath::Unified && would_truncate {
        warn!(
            orig_chars = raw_diff.len(),
            rendered_chars = diff.len(),
            max_chars = max,
            "diff exceeded MAX_DIFF_CHARS and was truncated — failing CLOSED to UNKNOWN \
             so the reviewer never silently reviews a partial diff (#1638)"
        );
        result.verdict = Verdict::Unknown;
        result.error = Some(format!(
            "diff too large to review in full ({orig} chars > {max} cap) — content was \
             truncated before the reviewer, so changed code (e.g. function signatures) \
             may be invisible; could not review",
            orig = raw_diff.len(),
        ));
        return abort_dry(result, config, &input, &deps, DedupClaim::Held).await;
    }

    // ── Step 4: extract identifiers for context retrieval ─────────────────
    let identifiers = extract_identifiers(&diff, 8);
    let changed_files = extract_changed_files(&diff);
    debug!(ids = ?identifiers, files = changed_files.len(), "extracted identifiers from diff");

    // ── Step 4b: required-context gate (#590) ─────────────────────────────
    // trusty-search AND trusty-analyze are REQUIRED by default.  If either is
    // unreachable, SKIP the review loudly (no LLM call, no post) instead of
    // producing a context-free, false-confidence verdict.  An operator who
    // explicitly opted a dependency out gets a DEGRADED, non-authoritative run.
    // #9194: `facts` names the dependency a Degraded outcome is about.
    let (gate, facts) = preflight_context_detailed(config, &deps, input.surface).await;
    let degraded_reason: Option<String> = match gate {
        GateOutcome::Proceed => None,
        GateOutcome::Skip(reason) => {
            warn!("required-context gate: skipping review — {reason}");
            // Search-unreachable semantics fix: every producer of
            // ReviewStatus::Skipped is a genuine infra fault, never a policy
            // skip — `mark_infra_skip` sets the loudness flag with it so the
            // MCP layer never has to guess from `status` alone. #6687 added
            // the second producer, at the context-gathering step below.
            result.mark_infra_skip(reason);
            // Return WITHOUT finalize_review so a skipped review is never posted.
            // Release any dedup claim so a retry (once the dep recovers) can re-run.
            return abort_dry(result, config, &input, &deps, DedupClaim::Held).await;
        }
        GateOutcome::Degraded(reason) => {
            warn!("required-context gate: proceeding DEGRADED (non-authoritative) — {reason}");
            result.status = ReviewStatus::Degraded;
            Some(reason)
        }
    };

    // ── Step 5: gather context in parallel (search/analyze + external) ──
    // All sources are FAIL-OPEN: errors contribute nothing, never block the review
    // (distinct from the #590 required gate above).
    // #4999: APEX retrieval was dropped by owner ruling (0/69 citations).
    let title = &pr_meta.title;
    let body = &pr_meta.body;
    let (context_result, (external_context, external)) = tokio::join!(
        gather_context(config, &deps, &identifiers, &changed_files, title, body),
        gather_external_context_md(
            config,
            options.external_sources.as_ref(), // #9194: test seam
            &owner,
            &repo,
            &identifiers,
            &changed_files,
            title,
            body,
            pr_number,
            input.run_mode,
        ),
    );

    // #6687: the ONE context failure that is not fail-open. A `404 unknown
    // index` means every retrieval this review issues returns nothing because
    // the index does not exist — so there is no partial context to proceed
    // with, and a verdict produced here would have seen none of the project.
    // Same treatment as a required-dependency outage: no LLM call, no post.
    let (mut context, search, analyze) = match context_result {
        Ok(found) => found,
        Err(e) => {
            warn!("required-context gate: skipping review — {e}");
            result.mark_infra_skip(e.to_string());
            return abort_dry(result, config, &input, &deps, DedupClaim::Held).await;
        }
    };

    // ── Step 5b: load coverage data and build coverage verdict contrib (#1014) ──
    // Coverage is FAIL-OPEN and OFF by default.  When `config.coverage.enabled`
    // is false (the default), `load_coverage_contrib` returns None and the entire
    // coverage pipeline is skipped.  Failures (e.g. LCOV file missing) produce a
    // warning and None — never an error that blocks the review.
    let coverage_contrib: Option<CoverageVerdictContrib> =
        load_coverage_contrib(config, &diff).await;

    // Inject the coverage contrib into the context struct for prompt assembly.
    context.coverage_contrib = coverage_contrib.clone();

    // Inject caller-supplied PR context (#1618) for the reviewer prompt.  These
    // render as labelled sections only when present; on the local-diff path they
    // are the sole source of PR description / discussion / referenced code (no
    // GitHub fetch happened).  Cloned because the verifier also needs the
    // description + discussion as author rationale below.
    // #8654: one per-field cap, marked, before either prompt sees the text.
    // #9192: the requested PR body merges in here, ahead of the caller's text.
    let body = PrBody::of(is_local, meta_error.as_deref(), &pr_meta.body);
    // #9197: `applied` also carries the issue section for both prompts and the refs.
    let mut applied =
        apply_caller_context(&mut input.caller_context, &options.request, body, ledger);
    // #9193: ADR/spec/SLD docs and CLAUDE.md read at the head SHA, when asked for.
    let docs = DocsCall::new(config, &deps, options, &diff_source, &pr_meta, &filtered);
    apply_docs(&mut applied, docs.at(&head), ledger).await;
    // #9197 B2b: the issues the raw PR body links, fetched after any supplied docs.
    let linked = LinkedIssuesCall::new(options, &diff_source, body);
    apply_linked_issues(&mut applied, linked, ledger).await;
    // #9195: the changed files, whole, at the head SHA, when asked for.
    let paths = (review_path, &mr_config);
    let files = FilesCall::new(options, &diff_source, &filtered, &raw_diff, paths);
    apply_files(&mut applied, files.at(&head), ledger).await;
    // #9196: each changed symbol's callers, callees and tests, when asked for.
    let symbols = SymbolsCall::new(options, &deps, config, &facts, &filtered, &raw_diff, paths);
    apply_symbols(&mut applied, symbols, ledger).await;
    // #9194: every row, once, before either review path (unified, map-reduce).
    let rows = ContextRows {
        search,
        analyze,
        external,
    };
    ledger.finish(&options.request, rows, &facts);
    context.pr_description = input.caller_context.pr_description.clone();
    context.pr_discussion = input.caller_context.pr_discussion.clone();
    context.referenced_code = input.caller_context.referenced_code.clone();
    // #11899: repo-named review skills, read at the base commit, after the template.
    let skills = super::repo_skills::SkillsCall::new(options, &diff_source, &head, &raw_diff);
    let voice_config = skills.resolve(voice_config, &mut result).await; // #11899: hosted reads are async

    // ── Step 5c: MAP-REDUCE branch (#1643 / #680) ─────────────────────────
    // When the selector chose the per-file path, delegate to the map-reduce
    // branch: split the (untruncated) filtered diff into per-file units, review
    // EACH with its own LLM call (bounded fan-out), and reduce the per-chunk
    // verdicts/findings into one ReviewResult.  No file is ever truncated away,
    // so a changed signature near the END of a large diff is still reviewed.
    if review_path == ReviewPath::MapReduce {
        let run = MapReduceRun {
            filtered,
            raw_diff,
            pr_meta,
            context,
            external_context,
            coverage_contrib,
            degraded_reason,
            applied,
            prompts, // #9015
            voice_config,
        };
        return run_mapreduce_branch(config, &input, &deps, &mr_config, result, run).await;
    }

    // ── Step 6: build prompt and call LLM (UNIFIED PATH) ──────────────────
    // #9015: the 3-layer VoiceConfig was built with the prompts, before any fetch.
    let llm_req = build_review_prompt_with_sections(
        &prompts, // #9015
        &owner,
        &repo,
        &pr_meta,
        &diff,
        &context,
        &external_context,
        &input.reviewer_model,
        &voice_config,
        config.coverage.enabled,
        // #9193, #9195: issues, docs, then changed files; #10758: intent first.
        &with_intent_section(
            input.caller_context.author_intent.as_deref(),
            applied.prompt_sections(),
        ),
        &config.role_models.reviewer_output_caps, // #13226, #13849
    );
    debug!(model = %input.reviewer_model, "calling LLM reviewer");

    // Capture the requested output ceiling BEFORE the request is moved into
    // `complete`; truncation detection (#1241) compares the produced
    // `output_tokens` against this ceiling.
    let requested_max_tokens = llm_req.max_tokens;

    let llm_resp = match reviewer_call(&deps.llm, llm_req, config, &input.reviewer_model).await {
        Ok(resp) => resp,
        Err(e) => {
            // Fail-CLOSED (#1241 supersedes spec REV-130): an LLM/transport error
            // means the review never happened — never silently APPROVE.  UNKNOWN
            // surfaces a clear "could not review" state and posts no green check.
            warn!("LLM call failed: {e} — applying fail-safe UNKNOWN (fail-closed, #1241)");
            result.verdict = Verdict::Unknown;
            result.error = Some(format!("LLM error: {e}"));
            return abort_dry(result, config, &input, &deps, DedupClaim::Held).await;
        }
    };

    info!(
        // #9200: never log an ARN model's account id.
        model = %crate::llm::bedrock::arn::mask_account_ids(&llm_resp.model),
        input_tokens = llm_resp.input_tokens,
        output_tokens = llm_resp.output_tokens,
        cost_usd = ?llm_resp.cost_usd,
        latency_ms = llm_resp.latency_ms,
        "LLM reviewer call complete"
    );
    result.apply_llm_response(&llm_resp);
    // #4999: `apply_llm_response` copies the response text verbatim, and under
    // forced structured output that text IS the JSON payload. Render it to prose
    // here — before the banner, the truncation guard, and every abort path — so
    // no consumer can ever read the wire payload as the review.
    result.review_body = crate::pipeline::body_render::render_review_body(&result.review_body);
    let narrative = result.review_body.clone(); // #9188 C: the model's own prose

    // ── Degraded labelling (#590) ─────────────────────────────────────────
    // When an operator opted out of a required dependency, the review still ran
    // but MUST be loudly labelled non-authoritative: prepend a banner to the
    // rendered body and set the `error` reason so no consumer mistakes it for an
    // authoritative verdict.  `status` was already set to Degraded by the gate.
    if let Some(reason) = degraded_reason.as_ref() {
        result.review_body = format!("{}{}", degraded_banner(reason), result.review_body);
        if result.error.is_none() {
            result.error = Some(format!("degraded (non-authoritative): {reason}"));
        }
    }

    // ── Step 6b: truncation guard (#1241) ─────────────────────────────────
    // If the reviewer hit (or nearly hit) the output-token ceiling, its JSON is
    // very likely cut off mid-object.  Parsing such output and treating it as a
    // verdict risks a silent (and wrong) APPROVE.  Fail CLOSED to UNKNOWN instead
    // of parse-and-trust.
    if is_truncated(
        llm_resp.finish_reason.as_deref(),
        llm_resp.output_tokens,
        requested_max_tokens,
    ) {
        warn!(
            output_tokens = llm_resp.output_tokens,
            max_tokens = requested_max_tokens,
            "LLM output hit the token ceiling — treating as truncated → UNKNOWN (fail-closed, #1241)"
        );
        // #13226: a named partial result (Degraded), never `no_reviewer_output`.
        truncation::mark_truncated_partial(
            &mut result,
            llm_resp.output_tokens,
            requested_max_tokens,
        );
        return abort_dry(result, config, &input, &deps, DedupClaim::Held).await;
    }

    // ── Step 7: parse verdict + findings ──────────────────────────────────
    let mut parsed = parse_review_reply(&llm_resp);
    // #9310: the reviewer's own verdict and grade, read before grounding edits them.
    let (model_verdict, model_grade) = (parsed.verdict.clone(), parsed.grade.clone());
    if parsed.is_fail_safe {
        result.verdict_status = Some(super::verdict_status::unparsed_status(&llm_resp.text));
        // #9310: record what the unparsed reply looked like; the raw text is not kept.
        let shape = crate::pipeline::reply_shape::describe_reply(&llm_resp);
        warn!(
            reason = ?parsed.fail_safe_reason,
            %shape,
            "verdict parsing fell back to fail-safe UNKNOWN (fail-closed, #1241)"
        );
        // #4491: carry the reason into the rendered result and the JSON log, so a
        // parse failure never reads as a clean review with "Findings: none".
        let reason = parsed
            .fail_safe_reason
            .clone()
            .unwrap_or_else(|| "unparseable LLM response".to_string());
        result.error = Some(format!("review not parsed — {reason}; {shape}"));
    }

    // ── Step 7-hyg/cite/absent/relax: output hygiene + grounding ──────────
    // Self-negated findings, ungrounded citations, refuted diff-absence claims,
    // and a self-reported verdict left resting on findings this run removed —
    // all four run before grading. See `ground_parsed_findings`. #4044: each
    // drop is recorded in the review record, never posted.
    let intent = input.caller_context.author_intent.as_deref(); // #10758
    let (withheld, wiped_model_verdict) =
        ground_parsed_findings(&mut parsed, &filtered, intent, &raw_diff);
    result.withheld_findings.extend(withheld);

    // ── Step 7b–7e: grade derivation, coverage floor, verification, reconcile ─
    // `original_llm_grade` is the pre-floor LLM grade; it is held separately so
    // that after verification potentially RELAXES the verdict (e.g. BLOCK → APPROVE
    // because the only blocking finding was refuted), the envelope grade can be
    // re-clamped from the original LLM grade rather than the floor-escalated grade.
    // Without this, a floor that escalated B- → F would not recover to B- when
    // verification refutes the escalating finding (closes #1486).
    let (final_verdict, final_grade, original_llm_grade) = apply_grade_and_floor(&parsed);
    info!(
        verdict = %final_verdict,
        // `final_grade` is None for an un-reviewable UNKNOWN verdict (#1474).
        grade = final_grade.map(|g| g.to_string()).unwrap_or_else(|| "none".to_string()),
        findings_count = parsed.findings.len(),
        "final verdict + grade after severity-anchored floor"
    );

    // 7b-post: apply coverage floor AFTER severity derivation (#1014).
    // Coverage can only TIGHTEN (REQUEST_CHANGES) — never soften a BLOCK.
    // This is a no-op when coverage gating is disabled (the default).
    // Note: the coverage-adjusted grade (_cov_grade) is intentionally not used as
    // the source for step 7d's grade derivation — see the #1486 fix comment below
    // for why the original_llm_grade is the correct basis for the post-verification
    // grade clamp.  The coverage floor only shifts the verdict; the grade is
    // re-clamped from original_llm_grade to the final post-verification verdict.
    let (final_verdict, _cov_grade) = if let Some(ref cov) = coverage_contrib {
        let before = final_verdict.clone();
        let (cv, cg) = apply_coverage_floor(final_verdict, final_grade, cov);
        if cv != before {
            info!(
                before = %before,
                after = %cv,
                reason = %cov.summary,
                "coverage floor tightened verdict"
            );
        }
        (cv, cg)
    } else {
        (final_verdict, final_grade)
    };

    // 7c: citation gate (#8905), then verification of every surviving finding
    // (#8904). Author rationale (#1618) lets the verifier REFUTE a finding the
    // author already addressed; `None` leaves the verifier prompt unchanged.
    result.verdict = final_verdict;
    result.findings = parsed.findings;
    result.questions = parsed.questions; // #10782: never graded or gated
    let author_rationale = build_author_rationale(
        input.caller_context.pr_description.as_deref(),
        input.caller_context.pr_discussion.as_deref(),
    );
    // #9197: `context` holds the capped caller fields; `applied` the issue section.
    let refs = refs_for_review(&pr_meta, &external_context, &context, &applied);
    let inputs = GateInputs {
        filtered: &filtered,
        diff: &diff,
        per_file: false,
        author_rationale: author_rationale.as_deref(),
        refs: &refs,
        docs: &applied.docs, // #9193
        narrative: &narrative,
        wiped_model_verdict,
        judged: judged_review(
            model_verdict,
            model_grade.as_deref(),
            coverage_contrib.as_ref(),
        ),
    };
    gate_then_verify(config, deps.verifier.as_ref(), &mut result, &inputs).await;

    // 7d: derive the envelope grade from the post-verification verdict (closes #1486),
    // suppressing the letter grade entirely for an un-reviewable UNKNOWN (#1474).
    //
    // #1486: we clamp the ORIGINAL LLM grade (pre-floor) to the post-verification
    // verdict — NOT the floor-escalated `final_grade`.  When verification RELAXES the
    // verdict (e.g. BLOCK → APPROVE because the only blocking finding was refuted),
    // clamping the floor-escalated grade (F) would be a no-op (F implies BLOCK, already
    // stricter than APPROVE), leaving a stale F/APPROVE.  Clamping the original grade
    // (B-) instead correctly recovers B-/APPROVE; if the blocking finding survives
    // (verdict stays BLOCK), `clamp_grade_to_verdict(B-, BLOCK)` = F — consistent.
    //
    // #1474: `original_llm_grade` is `None` for an un-reviewable UNKNOWN verdict, so
    // the envelope grade stays `None` (output field omitted) — never an "F".  UNKNOWN
    // means "could not review", which must never collapse into "reviewed → critical
    // failure".  `.map` cleanly threads both behaviours: None ⇒ no grade; Some(grade)
    // ⇒ clamp to the (real, non-UNKNOWN) post-verification verdict.
    //
    // Coverage-floor tightening (step 7b-post above) only drives REQUEST_CHANGES (not
    // BLOCK), and the original LLM grade for REQUEST_CHANGES is already at the D-band,
    // so the clamp is correct in the common case.
    //
    // #4044: `clamp_grade_to_verdict` only moves a grade that is too OPTIMISTIC
    // for the verdict; a grade that is too SEVERE passes through untouched. So
    // when verification refuted the blocking findings and the verdict relaxed,
    // the model's own "F" survived verbatim next to an APPROVE — the grade was
    // still resting on evidence the pipeline had already discarded.
    // `reconcile_grade_with_verdict` moves it in both directions; `grade.rs`
    // already switched to it for the #PR84 case and this call site was missed.
    // #8905: a withheld review (UNKNOWN) carries no grade, as #1474 requires.
    let original_llm_grade = original_llm_grade.filter(|_| result.verdict != Verdict::Unknown);
    result.grade = original_llm_grade.map(|g| {
        crate::pipeline::letter_grade::reconcile_grade_with_verdict(g, &result.verdict).to_string()
    });
    regrade_from_survivors(&mut result); // #9188 J: withheld findings never shape it

    // 7d-post: flag a suspiciously "shallow" clean review (#1877) — a
    // zero-findings APPROVE on a large diff whose output-token spend looks too
    // small for a substantive pass (e.g. `pricerator#637`: A+/0-findings in
    // 2.6s/$0.011 on a 300+-line PR) — and cap its grade so it never reads as
    // top-quality on trust alone.  Uses the RENDERED, possibly-truncated `diff`
    // actually sent to the reviewer (not `raw_diff`) since that is what the
    // model's token spend is proportional to.  This does not touch the
    // fail-CLOSED paths above (LLM/transport error, truncated output, oversized
    // diff) — those already correctly resolve to UNKNOWN, not APPROVE.
    result.shallow_clean_review = crate::pipeline::letter_grade::is_shallow_clean_review(
        &result.verdict,
        result.findings.is_empty(),
        diff.len(),
        result.output_tokens,
    );
    if result.shallow_clean_review {
        warn!(
            verdict = %result.verdict,
            diff_len = diff.len(),
            output_tokens = result.output_tokens,
            cost_usd = ?result.cost_estimate_usd,
            latency_ms = result.latency_ms,
            "flagged shallow clean review — zero findings with implausibly low \
             token spend for this diff size (#1877); grade capped at B-"
        );
        if let Some(g) = result
            .grade
            .as_deref()
            .and_then(|s| s.parse::<crate::pipeline::letter_grade::Grade>().ok())
        {
            result.grade =
                Some(crate::pipeline::letter_grade::cap_shallow_review_grade(g).to_string());
        }
    }

    // 7d-reconcile: mirror the final top-level grade into the raw `review_body`
    // JSON so the embedded self-grade the model reported can never disagree with
    // the authoritative post-floor/post-cap grade (issue #1886).  This runs AFTER
    // every grade adjustment above (severity floor, #1486 clamp, #1877 shallow cap)
    // and BEFORE the footer is appended in `finalize_review`, so both observable
    // copies of the grade are settled to the single source of truth.
    result.review_body = crate::pipeline::grade_reconcile::reconcile_review_body_grade(
        &result.review_body,
        result.grade.as_deref(),
    );

    // #1902: the verdict embedded in the same raw JSON is stale for the same
    // reason the grade was — it is the model's pre-floor lean, not the value
    // the severity floor, coverage floor, and verification round settled on.
    // A merge gate reading the top-level BLOCK while a human read an embedded
    // APPROVE is the reported harm.
    result.review_body = crate::pipeline::grade_reconcile::reconcile_review_body_verdict(
        &result.review_body,
        &result.verdict,
    );

    // 7e: build inline per-line comments from the RAW diff (#1414).  Using the
    // pre-filter `raw_diff` (not the noise-filtered `diff` sent to the LLM) means
    // anchors map to the actual PR diff lines GitHub will accept; findings that do
    // not map to a diff line fall back to the summary body.
    attach_inline_comments(&mut result, &raw_diff);

    finalize_run(result, config, &input, deps.dedup.as_ref()).await
}

#[cfg(test)]
#[path = "runner_tests.rs"]
mod tests;
