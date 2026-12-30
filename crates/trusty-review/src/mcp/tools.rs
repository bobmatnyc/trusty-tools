//! MCP tool definitions and `tools/call` router.
//!
//! Why: Claude Code communicates with MCP servers using JSON-RPC 2.0 over
//! stdio.  This module provides the four trusty-review tools:
//!   - `review_pr`       — review a GitHub PR by owner/repo/number
//!   - `review_diff`     — review a raw unified diff string
//!   - `review_health`   — probe service liveness and configuration
//!   - `console_metrics` — return health/metrics for trusty-console polling
//!
//! What: `tool_descriptors` returns the `tools/list` payload; `call_tool`
//! dispatches a `tools/call` request to the appropriate handler.  Results are
//! wrapped in the MCP content envelope `{content:[{type:"text",text:<json>}]}`.
//!
//! Test: `tools_list_has_three_tools`, `review_health_does_not_require_creds`,
//! and `call_unknown_tool_returns_error`.

use std::io::Write as _;
use std::sync::Arc;

use serde_json::Value;
use tempfile::NamedTempFile;
use tracing::info;

use trusty_common::console_metrics::CONSOLE_METRICS_METHOD;

use crate::{
    config::{
        InvocationSurface, ReviewConfig,
        connector::{BEDROCK_OPT_IN_ENV, GateRefusal, refuse_bedrock_routes},
    },
    integrations::github::RunMode,
    mcp::console_metrics,
    models::{ReviewResult, ReviewStatus},
    pipeline::{
        DiffSource, OptionalContextRequest, ReviewDeps, ReviewInput, ReviewOptions,
        TriggerDecision, run_review_with, withheld_contract::withheld_by_reason,
    },
    service::{
        AppState,
        handlers::{compute_status, probe_deps},
    },
};

// ─── Posting posture (#4254) ─────────────────────────────────────────────────

/// The trigger every MCP review tool runs under.
///
/// Why: `review_health` used to report `state.config.dry_run` while
/// `review_pr` ran with these two constants, so a daemon configured live
/// answered `dry_run: false` and then posted nothing (#4254). Naming the
/// posture once, and reading it from both the review path and the health path,
/// is what stops the two answers from drifting again.
/// Test: `review_health_reports_the_dry_run_the_review_path_executes`.
const MCP_REVIEW_TRIGGER: TriggerDecision = TriggerDecision::ForceDryRun;

/// Whether an MCP review tool may post to GitHub. It may not — see
/// [`MCP_REVIEW_TRIGGER`].
const MCP_REVIEW_ALLOW_POSTING: bool = false;

// ─── Tool definitions ────────────────────────────────────────────────────────

/// Return the `tools/list` payload — one descriptor per exposed tool.
///
/// Why: Claude Code calls `tools/list` at startup to discover what the server
/// can do.  Accurate `inputSchema` JSON Schema lets the LLM construct correct
/// tool calls without guessing.
/// What: returns a serde_json `Value` array with four tool objects (including
/// `console_metrics` for trusty-console polling).
/// Test: `tools_list_has_three_tools` (which now verifies four tools).
pub fn tool_descriptors() -> Value {
    let mut tools = serde_json::json!([
        {
            "name": "review_pr",
            "description": "Review a GitHub pull request. Fetches the PR diff, retrieves \
                           code context from trusty-search, and returns a structured verdict \
                           (APPROVE / APPROVE* / REQUEST_CHANGES / BLOCK / UNKNOWN) with \
                           actionable findings.  Requires GITHUB_TOKEN and AWS Bedrock \
                           credentials (or OPENROUTER_API_KEY for OpenRouter provider). \
                           Dry-run by default (PR_INTELLIGENCE_DRY_RUN=true — no GitHub \
                           comments posted).  Reviews against the trusty-search index \
                           registered for owner/repo; with none registered the tool \
                           returns an error naming the repo and index id.  If \
                           trusty-search is unreachable the review runs \
                           DEGRADED on the diff alone, unless search is required \
                           (TRUSTY_REVIEW_REQUIRE_SEARCH=true).",
            "inputSchema": {
                "type": "object",
                "required": ["owner", "repo", "pr"],
                "properties": {
                    "owner": {
                        "type": "string",
                        "description": "GitHub organisation or user that owns the repository"
                    },
                    "repo": {
                        "type": "string",
                        "description": "GitHub repository name"
                    },
                    "pr": {
                        "type": "integer",
                        "description": "Pull request number"
                    },
                    "reviewer_model": {
                        "type": "string",
                        "description": "Override the reviewer model slug. \
                                       Use `openrouter/<id>` for OpenRouter. A model that runs \
                                       on AWS Bedrock (`bedrock/<id>` or `us.<id>`) is refused \
                                       unless the server is configured for Bedrock. \
                                       Default: the server's configured reviewer model.",
                        "examples": [
                            "openrouter/openai/gpt-5.4-mini-20260317",
                            "bedrock/us.anthropic.claude-sonnet-4-6",
                            "bedrock/us.anthropic.claude-haiku-4-5"
                        ]
                    },
                    // #9192: optional PR context, all off by default.
                    "include_pr_body": {
                        "type": "boolean",
                        "description": "Merge the fetched PR body into the reviewer's PR \
                                       description (capped at 64,000 characters, with a \
                                       visible marker), ahead of any pr_description. \
                                       Default false. The response then carries a \
                                       context_sources ledger."
                    },
                    "pr_description": {
                        "type": "string",
                        "description": "PR description for the reviewer and the verifier \
                                       (capped at 64,000 characters)."
                    },
                    "pr_discussion": {
                        "type": "string",
                        "description": "PR discussion (review and issue comments) for the \
                                       reviewer and the verifier (capped at 64,000 characters)."
                    },
                    "referenced_code": {
                        "type": "string",
                        "description": "Referenced or related code the diff depends on, for \
                                       the reviewer (capped at 64,000 characters)."
                    },
                    // #9197: caller issue docs, off by default.
                    "issue_docs": context_args::issue_docs_schema(),
                    // #9197 B2b: review_pr only; review_diff has no PR body.
                    "fetch_linked_issues": context_args::fetch_linked_issues_schema()
                }
            }
        },
        {
            "name": "review_diff",
            "description": "Review a raw unified diff string without fetching from GitHub. \
                           Useful for reviewing local changes, staged diffs, or patches. \
                           No GitHub credentials required. \
                           Requires AWS Bedrock credentials (or OPENROUTER_API_KEY). \
                           trusty-search is used for code-context retrieval when available.",
            "inputSchema": {
                "type": "object",
                "required": ["diff"],
                "properties": {
                    "diff": {
                        "type": "string",
                        "description": "Unified diff string (output of `git diff` or similar)"
                    },
                    "context": {
                        "type": "string",
                        "description": "Optional human-readable context — e.g. PR title/description, \
                                       ticket number, or a note about what changed and why. \
                                       Passed to the reviewer (and the verifier) as the PR \
                                       description."
                    },
                    "reviewer_model": {
                        "type": "string",
                        "description": "Override the reviewer model slug (same format as review_pr)."
                    },
                    // #9197: caller issue docs, off by default.
                    "issue_docs": context_args::issue_docs_schema()
                }
            }
        },
        {
            "name": "review_health",
            "description": "Probe trusty-review service liveness and configuration. \
                           Returns the current configuration (dry_run mode, reviewer model), \
                           dependency reachability, and finding_yield (posted vs \
                           verifier-refuted finding counts per review, aggregated per \
                           repo and per PR). Safe to call without any credentials.",
            "inputSchema": {
                "type": "object",
                "properties": {}
            }
        }
    ]);
    // Append the console_metrics descriptor so the console poller discovers it.
    if let Some(arr) = tools.as_array_mut() {
        // #9193: `spec_docs` and `claude_md` on both review tools.
        let review = |t: &Value| t["name"] == "review_pr" || t["name"] == "review_diff";
        for tool in arr.iter_mut().filter(|t| review(t)) {
            if let Some(props) = tool.pointer_mut("/inputSchema/properties") {
                for (name, schema) in context_args::doc_flag_schemas() {
                    props[name] = schema;
                }
                // #9194: the context-source ledger, opt-in.
                props[context_args::REPORT_CONTEXT] = context_args::report_context_schema();
                for (name, schema) in context_args::changed_files_schemas() {
                    props[name] = schema; // #9195
                }
                props[context_args::SYMBOL_CONTEXT] = context_args::symbol_context_schema(); // #9196
            }
        }
        arr.push(console_metrics::descriptor());
    }
    tools
}

// ─── Tool errors ─────────────────────────────────────────────────────────────

/// Internal dispatch error for the MCP tool router.
///
/// Why: differentiates protocol-level errors (unknown tool, malformed params —
/// reported as JSON-RPC errors) from tool-execution errors (reported in-band
/// per MCP spec).
/// What: three variants covering the two protocol cases and the catch-all.
/// Test: `call_unknown_tool_returns_error`.
#[derive(Debug)]
pub enum ToolError {
    /// The tool name is not registered.
    UnknownTool,
    /// A required parameter is missing or has the wrong type.
    InvalidParams(String),
}

// ─── Dispatch ────────────────────────────────────────────────────────────────

/// Dispatch a `tools/call` request to the appropriate handler.
///
/// Why: centralises the tool routing logic so `mod.rs`'s dispatch function
/// stays thin and each tool handler can be read independently.
/// What: matches on `tool` name, extracts arguments from `args`, calls the
/// appropriate async handler, and wraps the result in the MCP content envelope.
/// Returns `Err(ToolError)` only for protocol-level errors (unknown tool,
/// missing params); tool-execution failures are returned as `Ok(error_envelope)`.
/// Test: `call_unknown_tool_returns_error`, `review_health_does_not_require_creds`.
pub async fn call_tool(tool: &str, args: &Value, state: &AppState) -> Result<Value, ToolError> {
    match tool {
        "review_pr" => review_pr::call_review_pr(args, state).await,
        "review_diff" => call_review_diff(args, state).await,
        "review_health" => Ok(call_review_health(state).await),
        name if name == CONSOLE_METRICS_METHOD => Ok(wrap_value(
            &console_metrics::handle_console_metrics(state).await,
        )),
        _ => Err(ToolError::UnknownTool),
    }
}

// ─── review_pr ───────────────────────────────────────────────────────────────
// #8649: the handler and its per-call index resolution live in `review_pr.rs`.
#[path = "review_pr.rs"]
mod review_pr;
// #9192: `review_pr`'s optional PR-context parameters.
#[path = "context_args.rs"]
pub(crate) mod context_args;

// ─── review_diff ─────────────────────────────────────────────────────────────

/// Execute the `review_diff` tool.
///
/// Why: lets Claude Code pass a raw diff (e.g. from `git diff`) directly to the
/// review pipeline without requiring a GitHub PR.
/// What: writes the diff to a named temp file, then runs the pipeline with
/// `DiffSource::LocalFile`; a non-empty `context` argument is the
/// `CallerContext::pr_description` (#8654). The temp file is cleaned up when
/// it is dropped (via `NamedTempFile`'s `Drop`). #9197: `issue_docs` is
/// parsed first, and the review runs through `run_review_with` (Architect
/// ruling Q2); with no `issue_docs` the envelope is `wrap_result`'s.
/// #13701: [`reviewer_model_for_call`] picks the model, or refuses the call.
/// Test: `call_tool_review_diff_returns_non_empty_verdict`,
/// `review_diff_refuses_a_bedrock_override_under_another_connector`,
/// `review_diff_context_reaches_the_reviewer_prompt`,
/// `review_diff_issue_docs_reach_the_reviewer_prompt`,
/// `review_diff_without_issue_docs_reports_no_context_sources`.
async fn call_review_diff(args: &Value, state: &AppState) -> Result<Value, ToolError> {
    let diff = require_str(args, "diff")?;
    // #9197: a malformed `issue_docs` is refused before any work.
    let request = context_args::with_issue_docs(OptionalContextRequest::default(), args)?;
    // #9193: accepted, and reported `unavailable`: a raw diff has no head SHA.
    let request = context_args::with_doc_flags(request, args)?;
    let request = context_args::with_report_context_flag(request, args)?; // #9194
    // #9195: accepted, and reported `unavailable`: a raw diff has no head SHA.
    let request = context_args::with_changed_files(request, args)?;
    // #9196 ruling Q8: works without a head SHA, against the configured index.
    let request = context_args::with_symbol_context_flag(request, args)?;
    let context = args.get("context").and_then(Value::as_str).unwrap_or("");
    // #13701: refuses a Bedrock-routed override before any work.
    let reviewer_model = reviewer_model_for_call(args, &state.config)?;

    // Write diff to a temp file so DiffSource::LocalFile can read it.
    let mut tmp = NamedTempFile::new()
        .map_err(|e| ToolError::InvalidParams(format!("failed to create temp file: {e}")))?;

    // #8654: `context` goes to `CallerContext`, never a diff preamble — the
    // parser discarded that preamble as an unattributable section.
    tmp.write_all(diff.as_bytes())
        .map_err(|e| ToolError::InvalidParams(format!("temp file write error: {e}")))?;
    tmp.flush()
        .map_err(|e| ToolError::InvalidParams(format!("temp file flush error: {e}")))?;

    let path = tmp.path().to_path_buf();
    let diff_source = DiffSource::LocalFile { path };

    let deps = deps_from_state(state, &reviewer_model).await?;
    let input = ReviewInput {
        diff_source,
        reviewer_model: reviewer_model.clone(),
        write_log: false,
        print_result: false,
        trigger: MCP_REVIEW_TRIGGER,
        run_mode: mcp_run_mode(&state.config),
        allow_posting: MCP_REVIEW_ALLOW_POSTING,
        // #8654: the reviewer prompt's PR-description section.
        caller_context: crate::pipeline::runner::CallerContext {
            pr_description: (!context.trim().is_empty()).then(|| context.to_string()),
            ..Default::default()
        },
        // See the matching comment in `call_review_pr` — same rationale.
        surface: InvocationSurface::Interactive,
    };

    info!(bytes = diff.len(), reviewer_model, "mcp: review_diff");
    let reported = request.ledger_enabled(); // #9194 amendment 3
    let options = ReviewOptions::new(request); // #9197: ruling Q2
    let outcome = run_review_with(&state.config, input, deps, options).await;
    // `tmp` is dropped here — temp file cleaned up automatically.
    Ok(wrap_outcome(&outcome, reported))
}

// ─── review_health ────────────────────────────────────────────────────────────

/// Execute the `review_health` tool.
///
/// Why: gives Claude Code a quick way to verify that the service is reachable
/// AND that inference is working before issuing a real review (closes #719).
/// MPM uses this to gate `review_pr` calls so it never attempts a full review
/// when the LLM endpoint is down or credentials are expired.  #722 extends the
/// status decision to factor in required-dep reachability so callers that gate
/// on the top-level `status` field get an accurate signal even when only the
/// search dep is down.  #3658 bounds the dep probes so a slow (not down)
/// trusty-search cannot hang this tool call either.
/// What: probes both deps concurrently under a strict internal deadline via
/// the shared `probe_deps` helper (same one the HTTP `/health` handler uses —
/// #3658), and the inference endpoint (via the cached `InferenceProbe`);
/// computes `status` via the shared `compute_status` helper so the HTTP and
/// MCP paths are always consistent; returns a JSON health snapshot with
/// `status` (`"ok"` or `"degraded"`), `inference`, `dry_run`, `dry_run_reason`,
/// `reviewer_model`, and a `deps` object with `reachable` and tri-state
/// `state` (`"ok"`/`"unreachable"`/`"timeout"`) for each dep.  When inference
/// is not `"ok"` OR a required dep is unreachable, `status` becomes
/// `"degraded"`.  #11525 adds `finding_yield`: posted and verifier-refuted
/// finding counts from the review log directory, in total, per repo and per
/// PR (`pipeline::finding_yield::summarize_yield`).
///
/// #4254: `dry_run` is the value a review invoked through THIS surface
/// executes with — computed by `surface_dry_run` from the same
/// [`MCP_REVIEW_TRIGGER`] / [`MCP_REVIEW_ALLOW_POSTING`] the review handlers
/// pass — not the raw `config.dry_run` flag, which the review path overrides
/// and which therefore told callers reviews were being posted when none were.
/// `dry_run_reason` names the gate, so a caller reading `dry_run: true` on a
/// live-configured daemon is told why rather than left to guess.
/// Test: `review_health_inference_ok`, `review_health_inference_auth_error_degraded`,
/// `review_health_required_dep_down_degraded`, `review_health_optional_dep_down_ok`,
/// `review_health_reports_the_dry_run_the_review_path_executes`,
/// `review_health_reports_finding_yield`.
async fn call_review_health(state: &AppState) -> Value {
    let reviewer_model = state.config.role_models.reviewer.model.clone();

    // Bounded, concurrent dep probes (#3658) — shared with the HTTP handler.
    let deps = probe_deps(state).await;

    // Cached inference-reachability probe (#719).
    let inference = state
        .inference_probe
        .probe(&state.llm, &reviewer_model)
        .await;

    // #722: status is "degraded" when inference fails OR any required dep is down.
    let status = compute_status(inference, &deps);

    // #4254: the dry_run the review path executes with, not the config flag.
    let (dry_run, dry_run_reason) = crate::pipeline::surface_dry_run(
        state.config.dry_run,
        MCP_REVIEW_TRIGGER,
        MCP_REVIEW_ALLOW_POSTING,
    );

    // #11525: posted vs verifier-refuted findings, per PR and per repo.
    let finding_yield = match crate::pipeline::finding_yield::summarize_yield(&state.config.log_dir)
    {
        Ok(summary) => serde_json::to_value(summary)
            .unwrap_or_else(|e| serde_json::json!({ "error": e.to_string() })),
        Err(e) => serde_json::json!({ "error": e.to_string() }),
    };

    let result = serde_json::json!({
        "status": status,
        "version": env!("CARGO_PKG_VERSION"),
        "finding_yield": finding_yield,
        "dry_run": dry_run,
        "dry_run_reason": dry_run_reason.map(|r| r.as_str()),
        "reviewer_model": reviewer_model,
        "inference": inference,
        "deps": {
            "trusty_search": {
                "required": deps.trusty_search.required,
                "reachable": deps.trusty_search.reachable,
                "state": deps.trusty_search.state,
                "detail": deps.trusty_search.detail,
            },
            "trusty_analyze": {
                "required": deps.trusty_analyze.required,
                "reachable": deps.trusty_analyze.reachable,
                "state": deps.trusty_analyze.state,
                "detail": deps.trusty_analyze.detail,
            },
        },
    });
    wrap_value(&result)
}

// ─── Helpers ─────────────────────────────────────────────────────────────────

/// Choose the `RunMode` the MCP review path should authenticate under.
///
/// Why: MCP review is typically invoked by a developer's harness (Claude Code,
/// MPM) against *their own* PR, so it should authenticate with their local `gh`
/// login (CLI auth) — not as a GitHub App.  Hardcoding `RunMode::Serve` here
/// selected `AuthStrategy::App`, which demands `GITHUB_APP_ID` /
/// `GITHUB_APP_PRIVATE_KEY`; with no App configured the review failed with
/// "GitHub App credentials … are required in service mode" and returned no
/// verdict (issue #1993).  Local-first: only route through the App (`Serve`)
/// when App credentials are actually present, so hosted-bot deployments (which
/// DO configure the App) are unaffected while local invocations use `gh` auth.
/// What: returns `RunMode::Serve` iff BOTH `github_app_id` and
/// `github_app_private_key` are `Some` and non-empty (after trimming); otherwise
/// `RunMode::Cli`.  The `TRUSTY_REVIEW_AUTH_MODE` override still wins because
/// this value is passed to `AuthStrategy::select`, which applies the override
/// first — this only changes the *default*.
/// Test: `mcp_run_mode_serve_with_app_creds`, `mcp_run_mode_cli_without_app_creds`,
/// `mcp_run_mode_cli_with_empty_app_creds`, `mcp_run_mode_resolves_cli_strategy`
/// (in `tools_tests.rs`).
fn mcp_run_mode(config: &ReviewConfig) -> RunMode {
    let has_app_id = config
        .github_app_id
        .as_deref()
        .is_some_and(|v| !v.trim().is_empty());
    let has_app_key = config
        .github_app_private_key
        .as_deref()
        .is_some_and(|v| !v.trim().is_empty());
    if has_app_id && has_app_key {
        RunMode::Serve
    } else {
        RunMode::Cli
    }
}

/// The reviewer model of one review call, refusing an override that would run
/// on Bedrock when the user did not choose Bedrock (#13701).
///
/// Why: the startup gate checks the configured roles only, so a per-call
/// `reviewer_model` could still send the caller's diff to AWS on ambient
/// credentials. Both review tools read the argument here, before any other work.
/// What: with no `reviewer_model` string, the configured reviewer model,
/// unchecked. Otherwise the override, once [`refuse_bedrock_routes`] accepts it
/// for the configured connector and the reviewer role's provider.
///
/// # Errors
///
/// [`ToolError::InvalidParams`] when the override would run on Bedrock under
/// another connector (the text names the model, the connector and how to
/// proceed), or when no connector is configured.
///
/// Test: `review_diff_refuses_a_bedrock_override_under_another_connector`,
/// `review_pr_refuses_a_bedrock_override_under_another_connector`,
/// `review_pr_still_runs_every_permitted_reviewer_model`
/// (in `tools_model_gate_tests.rs`).
fn reviewer_model_for_call(args: &Value, config: &ReviewConfig) -> Result<String, ToolError> {
    let reviewer = &config.role_models.reviewer;
    let Some(model) = args.get("reviewer_model").and_then(Value::as_str) else {
        return Ok(reviewer.model.clone());
    };
    let gate = config
        .require_connector(None)
        .map_err(GateRefusal::from)
        .and_then(|connector| {
            refuse_bedrock_routes(connector, [("reviewer", model, &reviewer.provider)])
        });
    match gate {
        Ok(()) => Ok(model.to_string()),
        Err(GateRefusal::BedrockNotChosen { connector, .. }) => {
            Err(ToolError::InvalidParams(format!(
                "reviewer_model {model:?} would run on AWS Bedrock, but the configured model \
                 connector is {connector}. No review runs and no model provider is called. To \
                 proceed, pass a reviewer_model that connector serves, omit reviewer_model to \
                 use the configured reviewer, or opt in to AWS Bedrock: set \
                 {BEDROCK_OPT_IN_ENV}=bedrock, with AWS credentials for that account, and \
                 restart the server"
            )))
        }
        Err(refusal @ GateRefusal::NotConfigured(_)) => {
            Err(ToolError::InvalidParams(refusal.to_string()))
        }
    }
}

/// Build `ReviewDeps` from the shared `AppState`, honouring the provider implied
/// by a `reviewer_model` override (closes #1233).
///
/// Why: an MCP caller can pass `reviewer_model: "openrouter/..."` (or
/// `bedrock/...`) to switch backends per-call.  The old implementation ignored
/// the override and always cloned `state.llm` (the *startup* provider), so an
/// `openrouter/...` override silently hit the Bedrock backend (or vice-versa) —
/// the wrong API, wrong credentials, wrong cost.  Resolving the override's
/// provider prefix and building a matching provider when it differs makes the
/// per-call override actually route to the requested backend.
///
/// #1357 item 2 softened the build-failure path: it logged a `warn!`, ran the
/// review on the startup provider anyway, and reported a `reviewer_model_fallback`
/// string. That is still a review of the caller's diff by a model the caller did
/// not ask for, and #6114 rules it out — a request that names a model either runs
/// that model or fails. The fallback plumbing goes with it. #6135 keeps the model
/// and moves only the provider: a prefix the id contradicts routes to the
/// catalogue the id belongs to, or takes that provider's own spelling of the same
/// model, so the caller still never gets a verdict from a model they did not name.
///
/// What: resolves the override's provider via `resolve_provider_and_model`; when
/// it matches the startup provider, cheaply clones `state.llm` (no allocation).
/// When it differs, builds a fresh provider via `build_provider` (async). A
/// resolution or build failure is returned as a `ToolError` and no review runs.
/// The verifier / search / analyze / dedup handles are always cloned from state.
/// No connector check happens here: `reviewer_model` must come from
/// [`reviewer_model_for_call`] (#13701).
///
/// # Errors
///
/// [`ToolError::InvalidParams`] when `reviewer_model` names a provider this build
/// cannot call with no verified equivalent in one it can, or when the resolved
/// provider cannot be built (missing credential, invalid model id).
///
/// Test: `deps_from_state_openrouter_override_switches_provider`,
/// `deps_from_state_no_override_reuses_startup_provider`,
/// `deps_from_state_build_failure_is_an_error`,
/// `deps_from_state_resolves_a_prefix_the_id_contradicts`
/// (in `tools_dispatch_tests.rs`).
async fn deps_from_state(state: &AppState, reviewer_model: &str) -> Result<ReviewDeps, ToolError> {
    let startup_provider = &state.config.role_models.reviewer.provider;
    let (override_provider, _bare) =
        crate::llm::resolve_provider_and_model(reviewer_model, startup_provider).map_err(|e| {
            ToolError::InvalidParams(format!(
                "reviewer_model {reviewer_model:?} cannot be resolved: {e}"
            ))
        })?;

    let llm = if &override_provider == startup_provider {
        // Same backend as startup — reuse the already-built provider (no alloc).
        Arc::clone(&state.llm)
    } else {
        // Different backend — build a provider that matches the override prefix.
        crate::llm::build_provider(reviewer_model, startup_provider, &state.config)
            .await
            .map_err(|e| {
                tracing::warn!(
                    reviewer_model,
                    error = %e,
                    "mcp: failed to build provider for reviewer_model override"
                );
                ToolError::InvalidParams(format!(
                    "failed to build the {override_provider} provider for reviewer_model \
                     {reviewer_model:?}: {e}"
                ))
            })?
    };

    Ok(ReviewDeps {
        llm,
        verifier: state.verifier.clone(),
        search: Arc::clone(&state.search),
        analyze: state.analyze.clone(),
        dedup: state.dedup.clone(),
    })
}

/// Extract a required string field from the tool arguments.
///
/// Why: avoids boilerplate `ok_or_else` chains in every tool handler.
/// What: returns `&str` on success; `ToolError::InvalidParams` on missing/wrong type.
/// Test: `missing_field_returns_invalid_params`.
fn require_str<'a>(args: &'a Value, key: &str) -> Result<&'a str, ToolError> {
    args.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| ToolError::InvalidParams(format!("missing or non-string '{key}'")))
}

/// Machine-readable envelope sentinel signalling that a tool result is NOT a
/// real review verdict — a REQUIRED context dependency was unreachable
/// (search-unreachable semantics fix).
///
/// Why: distinct from any `ReviewStatus` string embedded in the payload text
/// (`"skipped"`/`"degraded"`/`"completed"`) — a caller must not have to parse
/// `content[0].text` and branch on `status` to notice the review never ran.
/// What: the literal value written to the envelope's `mcp_status` field.
/// Test: `wrap_result_infra_unavailable_sets_error_and_sentinel` (tools_tests.rs).
const MCP_STATUS_INFRA_UNAVAILABLE: &str = "infrastructure_unavailable";

/// Machine-readable envelope sentinel signalling that a tool result IS a real
/// verdict but was produced without complete context (issue #4086).
///
/// Why: a degraded review used to be distinguishable from a complete one only
/// by parsing `content[0].text` and reading `status`/`error`, or by noticing a
/// Markdown banner inside `review_body`. Every programmatic consumer that
/// checked the envelope — the only stable, non-prose part of the response — saw
/// a degraded verdict and a fully-contexted verdict as byte-identical. That is
/// the silent downgrade: a reviewer cannot act on a caveat it cannot see.
/// `isError` deliberately stays `false`, because the review DID run and its
/// findings are real; flipping it would make harnesses discard a useful verdict
/// and would collapse "incomplete" back into "failed" — the same conflation
/// #4086 removes on the health side.
/// What: the literal value written to the envelope's `mcp_status` field,
/// alongside a `degraded_reason` string naming what was missing.
/// Test: `wrap_result_degraded_sets_sentinel_and_reason`,
/// `wrap_result_degraded_stays_isError_false` (tools_tests.rs).
const MCP_STATUS_DEGRADED_CONTEXT: &str = "degraded_context";

/// Wrap a `ReviewResult` in the MCP content envelope.
///
/// Why: MCP `tools/call` responses must carry results inside a `content[]` array
/// (per MCP spec) so the LLM can render them correctly.
///
/// #1357 item 2 added a `reviewer_model_fallback` field here, for the case where
/// an override provider failed to build and the review ran on the startup model
/// anyway. #6114 removed that case — `deps_from_state` now returns an error
/// instead of running a model the caller did not ask for — so the field is gone
/// with it rather than left as a value the envelope can never carry.
///
/// Search-unreachable semantics fix: when `result.infra_unavailable` is set (a
/// REQUIRED context dependency was genuinely unreachable — see
/// `ReviewResult::infra_unavailable`), the envelope is made LOUD on purpose:
/// `isError: true` (so any caller that only checks the MCP happy path notices)
/// PLUS a top-level `mcp_status: "infrastructure_unavailable"` sentinel (so a
/// programmatic caller has an unambiguous machine-readable signal that does not
/// require parsing `content[0].text`).  A policy skip (e.g. a future non-infra
/// `Skipped` producer, or the existing dedup/empty-diff short-circuits which
/// never set `infra_unavailable`) and a normal/degraded verdict both keep
/// `isError: false` — only a genuine infra outage gets the loud treatment.
/// What: serialises `ReviewResult` to pretty JSON inside a text content block,
/// then stamps the `mcp_status` sentinel for an infra outage or a degraded
/// verdict. #9188 K: when any finding was withheld, adds `withheld`
/// (`count`, `by_reason`); absent otherwise, and `isError` is unchanged.
/// #9310: adds the result's `verdict_status` (`parsed`, `parse_failed`,
/// `no_reviewer_output`, `all_withheld`, `suppressed_reject`) whenever set.
/// Test: `wrap_result_never_carries_a_reviewer_model_fallback`,
/// `wrap_result_infra_unavailable_sets_error_and_sentinel`,
/// `wrap_result_degraded_stays_isError_false` (in `tools_tests.rs`),
/// `wrap_result_names_the_files_past_a_limit`,
/// `wrap_result_names_a_suppressed_reject_without_is_error`,
/// `wrap_result_names_an_all_withheld_approve`,
/// `wrap_result_names_the_status_of_a_clean_review`.
fn wrap_result(result: &ReviewResult) -> Value {
    let payload = serde_json::to_value(result).unwrap_or(Value::Null);
    let text = serde_json::to_string_pretty(&payload)
        .unwrap_or_else(|_| serde_json::to_string(&payload).unwrap_or_default());

    let infra_unavailable = result.infra_unavailable;

    let mut envelope = serde_json::json!({
        "content": [{ "type": "text", "text": text }],
        "isError": infra_unavailable,
    });
    // #9188 K: withheld findings are named on the envelope with typed counts.
    // `isError` stays false: the review ran (Architect ruling 2026-10-05).
    if !result.withheld_findings.is_empty()
        && let Some(obj) = envelope.as_object_mut()
    {
        let by_reason = withheld_by_reason(&result.withheld_findings);
        obj.insert(
            "withheld".to_string(),
            serde_json::json!({ "count": result.withheld_findings.len(), "by_reason": by_reason }),
        );
    }
    // #9310: every result names its outcome class, withheld or not.
    if let Some(status) = result.verdict_status
        && let Some(obj) = envelope.as_object_mut()
    {
        obj.insert(
            "verdict_status".to_string(),
            Value::String(status.to_string()),
        );
    }
    if infra_unavailable && let Some(obj) = envelope.as_object_mut() {
        obj.insert(
            "mcp_status".to_string(),
            Value::String(MCP_STATUS_INFRA_UNAVAILABLE.to_string()),
        );
    } else if result.status == ReviewStatus::Degraded
        && let Some(obj) = envelope.as_object_mut()
    {
        // #4086: a real verdict, but produced with incomplete context. Both the
        // sentinel and the reason live on the envelope so a caller never has to
        // parse prose to learn the verdict is qualified.
        obj.insert(
            "mcp_status".to_string(),
            Value::String(MCP_STATUS_DEGRADED_CONTEXT.to_string()),
        );
        // #14133: a review only past a limit has no `error`, so name its files.
        let over_limit = &result.over_limit_files;
        let reason = result.error.clone().or_else(|| {
            (!over_limit.is_empty()).then(|| {
                format!(
                    "partial review; past the call or character limit: {}",
                    over_limit.join(", ")
                )
            })
        });
        if let Some(reason) = reason {
            obj.insert("degraded_reason".to_string(), Value::String(reason));
        }
    }
    envelope
}

/// Wrap a `run_review_with` outcome: [`wrap_result`] plus its source ledger.
///
/// Why: #9192 keeps `ReviewResult` unchanged, so the ledger of optional
/// context sources is reported on the envelope, beside `withheld`.
/// What: adds `context_sources` (an array of records) when `reported`, the
/// request's `ledger_enabled()`: #9194 amendment 3, even when the list is
/// empty (a review skipped before its context was gathered), with no row
/// fabricated. A review that asked for nothing carries no such key. The
/// value comes from `run_output::ledger_value`, so a serialisation failure
/// is an `{"error": ...}` object, never `null`.
/// Test: `wrap_outcome_adds_context_sources_only_when_present`,
/// `envelope_status_is_error_and_mcp_status_unchanged_by_the_ledger`,
/// `report_context_null_and_false_keep_the_envelope_plain`.
fn wrap_outcome(outcome: &crate::pipeline::ReviewOutcome, reported: bool) -> Value {
    let mut envelope = wrap_result(&outcome.result);
    if reported && let Some(obj) = envelope.as_object_mut() {
        let sources = crate::run_output::ledger_value(&outcome.context_sources);
        obj.insert("context_sources".to_string(), sources);
    }
    envelope
}

/// Wrap an arbitrary JSON value in the MCP content envelope.
///
/// Why: `review_health` returns a free-form JSON object; the same envelope
/// format applies.
/// What: serialises to pretty JSON string inside a text content block.
/// Test: used by `review_health_does_not_require_creds`.
fn wrap_value(value: &Value) -> Value {
    let text = serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string());
    serde_json::json!({
        "content": [{ "type": "text", "text": text }],
        "isError": false,
    })
}

/// Wrap a tool execution error in the MCP in-band error envelope.
///
/// Why: per MCP spec, tool execution failures use `isError: true` with a text
/// content block rather than a JSON-RPC error object — the protocol error space
/// is reserved for malformed requests / unknown tools.
/// What: wraps the error message in the standard MCP error envelope.
/// Test: `call_unknown_tool_returns_error`.
pub fn wrap_tool_error(msg: &str) -> Value {
    serde_json::json!({
        "content": [{ "type": "text", "text": format!("Error: {msg}") }],
        "isError": true,
    })
}

// ─── Tests ───────────────────────────────────────────────────────────────────
// Split across test modules to keep each file under the 500-line cap.
//  - `tools_tests.rs`          — descriptors, helpers, review_health (#719/#722)
//  - `tools_dispatch_tests.rs` — call_tool dispatch: review_diff / review_pr (#949)
//  - `tools_pr_index_tests.rs` — review_pr's per-call index resolution (#8649),
//    declared from `review_pr.rs`

#[cfg(test)]
#[path = "tools_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "tools_dispatch_tests.rs"]
mod dispatch_tests;

// #13701: the per-call `reviewer_model` connector gate on both review tools.
#[cfg(test)]
#[path = "tools_model_gate_tests.rs"]
mod model_gate_tests;
