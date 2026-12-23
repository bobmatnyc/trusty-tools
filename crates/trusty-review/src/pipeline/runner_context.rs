//! Context retrieval for the review pipeline.
//!
//! Why: gathering code context from trusty-search and trusty-analyze is a
//! self-contained, latency-sensitive concern; extracting it from `runner.rs`
//! keeps that file under the 500-line cap and lets the retrieval logic be read
//! and tested in isolation.
//! What: exposes `gather_context`, which runs the search query and the analyze
//! probe concurrently and folds both into a `ReviewContext`.  This runs only
//! AFTER the required-context gate (`pipeline::context_gate`, #590) has confirmed
//! the dependencies are reachable (or the operator opted into a degraded run), so
//! a transient per-query error here degrades gracefully to a partial context
//! rather than re-deciding the hard require/skip policy.  #6687 carves out the
//! one error that is NOT a partial context: a `404 unknown index` means the
//! configured index does not exist, so every retrieval returns nothing for a
//! reason the query had nothing to do with.  That propagates as
//! `UnknownIndexError` and the runner refuses to emit a verdict.
//! Test: covered transitively by `runner_tests` (gate + gather paths); the
//! unknown-index split is covered by this module's own tests.

use tracing::{debug, warn};

use crate::{
    config::ReviewConfig,
    integrations::{
        context::{
            ConfluenceSource, ConformanceSource, ContextSource, GithubIssuesSource, JiraSource,
            PrHistorySource, ReviewSubject, orchestrator::gather_external_context_detailed,
            render_sections,
        },
        github::RunMode,
    },
    models::ContextSourceRecord,
    pipeline::optional_context::{
        ExternalSources,
        probes::{AnalyzeProbe, SearchProbe, analyze_row, external_row, search_row},
    },
    pipeline::prompt::ReviewContext,
    pipeline::runner::ReviewDeps,
};

/// An index the trusty-search daemon has never heard of (#6687).
///
/// Why: `gather_context` collapsed every search failure into `Vec::new()`, so a
/// `404 unknown index` was indistinguishable from a query that legitimately
/// matched nothing. A review whose configured index did not exist therefore ran
/// with zero code context and still published a verdict. This type is what makes
/// the two outcomes different at the type level: a query fault stays fail-open
/// and contributes nothing, a missing index propagates and stops the review.
/// What: carries the index id the review tried to query plus the daemon's own
/// error text, so the operator-facing message can name both.
/// Test: `unknown_index_propagates_instead_of_emptying_the_context`,
/// `a_failing_search_against_a_real_index_stays_fail_open`.
#[derive(Debug, thiserror::Error)]
#[error(
    "trusty-search has no index `{index_id}` — the review would have run with no code context \
     at all ({detail})"
)]
pub(crate) struct UnknownIndexError {
    /// The index id the review asked trusty-search for.
    pub(crate) index_id: String,
    /// The daemon's own 404 text.
    pub(crate) detail: String,
}

/// Gather code context from trusty-search and trusty-analyze.
///
/// Why: context retrieval is the most latency-sensitive step; running the
/// search query and the analyze probe in parallel reduces wall-clock time.
/// What: runs the search query (identifier names + PR title) and the analyze
/// probe concurrently. A transport error, a 5xx, or an analyze fault degrades
/// gracefully to a partial context — the required-context gate already decided
/// the hard require/skip policy, so re-deciding it here would double-gate.
///
/// #6687 is the one exception, and it is not a degradation: a `404 unknown
/// index` means every search this review issues returns nothing for a reason
/// that has nothing to do with the query, so it returns
/// `Err(UnknownIndexError)` and the runner refuses to emit a verdict. The
/// distinction is the HTTP status, via `SearchClientError::is_unknown_index`.
///
/// #9194: also returns the `search` and `analyze` ledger rows, built from
/// what these same calls returned (no extra call): zero hits and a failed
/// query are different rows, as are a missing analyze client, an index with
/// no analysis, and a failed hotspot or smells call.
/// Test: `gather_context_degrades_gracefully_on_search_failure` in runner_tests.rs;
/// `gather_context_makes_no_apex_retrieval`,
/// `unknown_index_propagates_instead_of_emptying_the_context`,
/// `a_failing_search_against_a_real_index_stays_fail_open` in this module;
/// `search_failure_is_unavailable_not_absent`, `analyze_smells_error_makes_the_row_unavailable`.
// #4999: APEX retrieval was dropped by owner ruling (0/69 citations at
// ~0.001 relevance); this path issues exactly one search — the code context.
pub(crate) async fn gather_context(
    config: &ReviewConfig,
    deps: &ReviewDeps,
    identifiers: &[String],
    changed_files: &[String],
    pr_title: &str,
    _pr_description: &str,
) -> Result<(ReviewContext, ContextSourceRecord, ContextSourceRecord), UnknownIndexError> {
    // Build a search query from identifiers + changed files.
    let query_parts: Vec<&str> = {
        let mut parts: Vec<&str> = identifiers.iter().map(|s| s.as_str()).collect();
        if !pr_title.is_empty() {
            parts.push(pr_title);
        }
        // Limit to 5 terms to avoid query bloat.
        parts.truncate(5);
        parts
    };
    let query = query_parts.join(" ");

    // #9194: each future also reports what it saw, for the ledger rows.
    let search_fut = async {
        // #8411: an empty index is "no index" — the gate already labelled the review.
        if config.search_index.is_empty() {
            return Ok((Vec::new(), SearchProbe::NoIndex));
        }
        if query.is_empty() {
            return Ok((Vec::new(), SearchProbe::EmptyQuery));
        }
        match deps
            .search
            .search(&config.search_index, &query, Some(8))
            .await
        {
            Ok(results) => {
                debug!(count = results.len(), "search context retrieved");
                let hits = SearchProbe::Hits(results.len());
                Ok((results, hits))
            }
            // #6687: an index that does not exist is not a query that found
            // nothing. Every retrieval this review makes would 404 for the same
            // reason, so there is no partial context to proceed with.
            Err(e) if e.is_unknown_index() => Err(UnknownIndexError {
                index_id: config.search_index.clone(),
                detail: e.to_string(),
            }),
            Err(e) => {
                warn!("trusty-search query failed (proceeding with no code context): {e}");
                Ok((Vec::new(), SearchProbe::Failed(e.to_string())))
            }
        }
    };

    let analyze_fut = async {
        let Some(ref analyze) = deps.analyze else {
            return (Vec::new(), Vec::new(), AnalyzeProbe::NoClient);
        };
        if config.search_index.is_empty() {
            return (Vec::new(), Vec::new(), AnalyzeProbe::NoIndex);
        }
        // #9194: `has_analysis` with its reason; the same single probe.
        if let Err(e) = analyze.analysis_status(&config.search_index).await {
            debug!("trusty-analyze not available or has no index — skipping: {e}");
            return (
                Vec::new(),
                Vec::new(),
                AnalyzeProbe::NotReady(e.to_string()),
            );
        }
        let in_diff = |file: &String| changed_files.iter().any(|f| f == file);
        // Filter hotspots to changed files only. #9194: a failed call is a
        // `warn!` (it was `debug!`), so it shows with the ledger off too.
        let (hotspots, hotspot_probe) = match analyze
            .complexity_hotspots(&config.search_index, Some(10))
            .await
        {
            Ok(h) => {
                let kept: Vec<_> = h.into_iter().filter(|h| in_diff(&h.file)).collect();
                let n = kept.len();
                (kept, Ok(n))
            }
            Err(e) => {
                warn!("complexity_hotspots failed (optional): {e}");
                (Vec::new(), Err(e.to_string()))
            }
        };
        let (smells, smell_probe) = match analyze.smells(&config.search_index).await {
            Ok(s) => {
                let kept: Vec<_> = s.into_iter().filter(|s| in_diff(&s.file)).collect();
                let n = kept.len();
                (kept, Ok(n))
            }
            Err(e) => {
                warn!("smells failed (optional): {e}");
                (Vec::new(), Err(e.to_string()))
            }
        };
        let probe = AnalyzeProbe::Ran {
            hotspots: hotspot_probe,
            smells: smell_probe,
        };
        (hotspots, smells, probe)
    };

    let (search, (complexity_hotspots, smells, analyze_probe)) =
        tokio::join!(search_fut, analyze_fut);
    let (search_results, search_probe) = search?;

    let context = ReviewContext {
        search_results,
        complexity_hotspots,
        smells,
        // Coverage contrib is populated by the runner AFTER context gathering
        // (step 5b), once the diff is available for new-code extraction (#1014).
        coverage_contrib: None,
        // Caller-supplied PR context (#1618) is injected by the runner AFTER
        // context gathering (from `ReviewInput::caller_context`); gather_context
        // has no access to it, so default to None here.
        pr_description: None,
        pr_discussion: None,
        referenced_code: None,
    };
    Ok((
        context,
        search_row(&search_probe),
        analyze_row(&analyze_probe),
    ))
}

/// Gather external enrichment context (JIRA / Confluence / GitHub Issues).
///
/// Why: the runner needs the `## Related <source>` markdown to append to the
/// reviewer prompt, but the source set is best built next to the other context
/// gathering so the runner stays a thin loop.  These sources are best-effort /
/// fail-open enrichment — DISTINCT from the REQUIRED trusty-search/trusty-analyze
/// gate (#590): a source outage logs and contributes nothing, it never blocks
/// or skips the review (#550).
/// What: constructs the enabled context sources from `config.context_sources`
/// (each auto-disabled when its credentials are absent), builds a `ReviewSubject`
/// carrying the PR title + body (#599 Fix 3 — the body is scanned for JIRA ticket
/// keys and folded into each source's query) and the PR number (#1359 — the
/// conformance source threads it into the ISR `IntentQuery::Pr`; `0` in local-diff
/// mode), runs the sources concurrently and
/// fail-open via the orchestrator, and renders the surviving sections to a
/// markdown block.  Returns an empty string when no source contributes.
/// #9194: also returns the `external_sources` ledger row (`probes::external_row`)
/// from the same gather; `seam` replaces the source set in tests.
/// Test: source construction is covered by each source's `from_config` tests;
/// the orchestrator fail-open + ordering + rendering is covered in
/// `integrations::context::orchestrator` tests;
/// `external_row_is_worst_of_its_sources_and_names_the_failed_one`.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn gather_external_context_md(
    config: &ReviewConfig,
    seam: Option<&ExternalSources>,
    owner: &str,
    repo: &str,
    identifiers: &[String],
    changed_files: &[String],
    pr_title: &str,
    pr_body: &str,
    pr_number: u64,
    run_mode: RunMode,
) -> (String, ContextSourceRecord) {
    let cs = &config.context_sources;
    let sources: Vec<Box<dyn ContextSource>> = match seam {
        Some(make) => make(), // #9194: test seam; `None` in production
        None => vec![
            Box::new(JiraSource::from_config(&cs.jira)),
            Box::new(ConfluenceSource::from_config(&cs.confluence)),
            Box::new(GithubIssuesSource::from_config(
                &cs.github_issues,
                run_mode,
                config.clone(),
            )),
            // BACK gate (#1359): surfaces the resolved ticket/spec intent so the LLM
            // can flag explicit method contradictions.  Default DISABLED (needs auth).
            Box::new(ConformanceSource::from_config(
                &cs.conformance,
                run_mode,
                config.clone(),
            )),
            // Prior-PR / file change-history source (T10, #1423).  Default DISABLED.
            Box::new(PrHistorySource::from_config(
                &cs.pr_history,
                run_mode,
                config.clone(),
            )),
        ],
    };

    // Skip the whole fan-out if nothing is enabled (no creds, no explicit opt-in).
    if !sources.iter().any(|s| s.is_enabled()) {
        debug!("no external context sources enabled — skipping enrichment");
        return (String::new(), external_row(&sources, &[], cs, 0));
    }

    let subject = ReviewSubject {
        owner: owner.to_string(),
        repo: repo.to_string(),
        title: pr_title.to_string(),
        body: pr_body.to_string(),
        changed_files: changed_files.to_vec(),
        identifiers: identifiers.to_vec(),
        pr_number,
    };

    let gather = gather_external_context_detailed(&sources, &subject).await;
    let md = render_sections(&gather.sections);
    let row = external_row(&sources, &gather.outcomes, cs, md.chars().count());
    (md, row)
}

// ─── Unit tests ───────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        integrations::{
            analyze_client::{AnalyzeClientError, AnalyzeHealthResponse, ComplexityHotspot, Smell},
            search_client::{
                HealthResponse, IndexInfo, SearchClient, SearchClientError, SearchResult,
            },
        },
        pipeline::runner::ReviewDeps,
    };
    use async_trait::async_trait;
    use std::sync::Arc;

    struct NullAnalyze;
    #[async_trait]
    impl crate::integrations::analyze_client::AnalyzeClient for NullAnalyze {
        async fn health(&self) -> Result<AnalyzeHealthResponse, AnalyzeClientError> {
            Err(AnalyzeClientError::Unavailable("down".into()))
        }
        async fn has_analysis(&self, _: &str) -> bool {
            false
        }
        async fn complexity_hotspots(
            &self,
            _: &str,
            _: Option<u32>,
        ) -> Result<Vec<ComplexityHotspot>, AnalyzeClientError> {
            Ok(vec![])
        }
        async fn smells(&self, _: &str) -> Result<Vec<Smell>, AnalyzeClientError> {
            Ok(vec![])
        }
    }

    use crate::llm::{LlmError, LlmProvider, LlmRequest, LlmResponse};

    struct FakeLlmApprove;
    #[async_trait]
    impl LlmProvider for FakeLlmApprove {
        fn name(&self) -> &str {
            "fake"
        }
        async fn complete(&self, req: LlmRequest) -> Result<LlmResponse, LlmError> {
            Ok(LlmResponse {
                text: r#"{"verdict":"APPROVE","summary":"ok","findings":[]}"#.into(),
                model: req.model,
                input_tokens: 1,
                output_tokens: 1,
                latency_ms: 0,
                cost_usd: Some(0.0),
                finish_reason: None,
                ..Default::default()
            })
        }
    }

    /// Search client that records every `search()` call so a test can prove
    /// exactly which retrievals `gather_context` issues.
    struct RecordingSearch {
        calls: std::sync::Mutex<Vec<(String, String)>>,
    }
    #[async_trait]
    impl SearchClient for RecordingSearch {
        // #6686: the per-index probe the gate decides on. This stand-in reports a
        // fully-ready index so the fake exercises the branch under test, not this one.
        async fn index_status(
            &self,
            index_id: &str,
        ) -> Result<crate::integrations::search_client::IndexStatusResponse, SearchClientError>
        {
            Ok(crate::integrations::search_client::IndexStatusResponse::ready(index_id))
        }

        async fn health(&self) -> Result<HealthResponse, SearchClientError> {
            Err(SearchClientError::Unavailable("unused".into()))
        }
        async fn list_indexes(&self) -> Result<Vec<IndexInfo>, SearchClientError> {
            Err(SearchClientError::Unavailable("unused".into()))
        }
        async fn search(
            &self,
            index_id: &str,
            query: &str,
            _: Option<u32>,
        ) -> Result<Vec<SearchResult>, SearchClientError> {
            self.calls
                .lock()
                .expect("recording mutex not poisoned")
                .push((index_id.to_string(), query.to_string()));
            Ok(Vec::new())
        }
    }

    /// #4999: `gather_context` performs NO APEX retrieval — the only search it
    /// issues is the code-context query against `config.search_index`.
    ///
    /// Why: the owner ruling dropped APEX retrieval (0/69 citations at ~0.001
    /// relevance).  This test is the regression guard: on the pre-fix code a
    /// configured `TRUSTY_SEARCH_APEX_INDEX` drove a SECOND search (the APEX
    /// cross-query built from title+body); after the removal that env var is
    /// ignored, so there must be exactly one search, targeting the code index —
    /// no APEX client is constructed and no APEX call is made.  Setting the env
    /// var is what makes this fail on the parent commit; without it the old code
    /// short-circuited on an empty index and this proved nothing.
    /// What: with `TRUSTY_SEARCH_APEX_INDEX` set to a sentinel, runs
    /// `gather_context` with identifiers + title + body (the inputs that drove
    /// the APEX cross-query) against a call-recording search client; asserts a
    /// single search call whose index is `config.search_index`.
    /// Test: this test; `#[serial_test::serial]` for env isolation, no network.
    #[tokio::test]
    #[serial_test::serial]
    async fn gather_context_makes_no_apex_retrieval() {
        // Would drive a second (APEX) search on the pre-#4999 code path.
        unsafe {
            std::env::set_var("TRUSTY_SEARCH_APEX_INDEX", "apex-sentinel-#4999");
        }
        let search = Arc::new(RecordingSearch {
            calls: std::sync::Mutex::new(Vec::new()),
        });
        let deps = ReviewDeps {
            llm: Arc::new(FakeLlmApprove),
            verifier: None,
            search: search.clone(),
            analyze: Some(Arc::new(NullAnalyze)),
            dedup: None,
        };
        let config = ReviewConfig::load(None);
        let _ctx = gather_context(
            &config,
            &deps,
            &["foo".to_string()],
            &["src/a.rs".to_string()],
            "PR title",
            "PR body",
        )
        .await;
        unsafe {
            std::env::remove_var("TRUSTY_SEARCH_APEX_INDEX");
        }
        let calls = search.calls.lock().expect("recording mutex not poisoned");
        assert_eq!(
            calls.len(),
            1,
            "exactly one search (code context) must run — no APEX retrieval: {calls:?}"
        );
        assert_eq!(
            calls[0].0, config.search_index,
            "the sole search must target the code-context index, not an APEX index"
        );
    }

    // ── Unknown index vs. failing query (#6687) ──────────────────────────────

    /// Search client whose `search()` always fails with a caller-chosen HTTP
    /// status, so a test can pin which statuses are fail-open and which are not.
    struct FailingSearch {
        status: u16,
    }
    #[async_trait]
    impl SearchClient for FailingSearch {
        async fn health(&self) -> Result<HealthResponse, SearchClientError> {
            Err(SearchClientError::Unavailable("unused".into()))
        }
        async fn list_indexes(&self) -> Result<Vec<IndexInfo>, SearchClientError> {
            Err(SearchClientError::Unavailable("unused".into()))
        }
        async fn index_status(
            &self,
            index_id: &str,
        ) -> Result<crate::integrations::search_client::IndexStatusResponse, SearchClientError>
        {
            Ok(crate::integrations::search_client::IndexStatusResponse::ready(index_id))
        }
        async fn search(
            &self,
            _: &str,
            _: &str,
            _: Option<u32>,
        ) -> Result<Vec<SearchResult>, SearchClientError> {
            Err(SearchClientError::Api {
                status: self.status,
                body: r#"{"error":"unknown index: main"}"#.to_string(),
            })
        }
    }

    fn deps_with(search: Arc<dyn SearchClient>) -> ReviewDeps {
        ReviewDeps {
            llm: Arc::new(FakeLlmApprove),
            verifier: None,
            search,
            analyze: Some(Arc::new(NullAnalyze)),
            dedup: None,
        }
    }

    /// REGRESSION (#6687): a `404 unknown index` must stop the review, not
    /// become an empty result set.
    ///
    /// Why: `gather_context` matched every `Err` into `Vec::new()`, so a review
    /// against an index trusty-search had never heard of returned zero search
    /// hits and nothing downstream could tell that apart from a query that
    /// genuinely matched nothing. The review then ran the LLM over a diff with
    /// no project context and published a verdict.
    /// What: a search client that answers every query with `404`; asserts
    /// `gather_context` returns `Err` and that the message names the index.
    /// Test: this IS the test.
    #[tokio::test]
    async fn unknown_index_propagates_instead_of_emptying_the_context() {
        let config = ReviewConfig::load(None);
        let deps = deps_with(Arc::new(FailingSearch { status: 404 }));
        let err = gather_context(
            &config,
            &deps,
            &["foo".to_string()],
            &["src/a.rs".to_string()],
            "PR title",
            "PR body",
        )
        .await
        .expect_err("#6687: a missing index must not degrade to an empty context");
        let msg = err.to_string();
        assert_eq!(err.index_id, config.search_index);
        assert!(
            msg.contains(&config.search_index) && msg.contains("no code context"),
            "the error must name the index and say the review would have had no context; \
             got: {msg}"
        );
    }

    /// The other half of the split: a query that fails against an index that
    /// EXISTS stays fail-open.
    ///
    /// Why: #6687 must not turn every transient search fault into a refused
    /// review. The gate already decided the require/skip policy; a 5xx here is
    /// a partial context, and the review proceeds with what it has.
    /// What: the same client answering `500`; asserts `Ok` with no results.
    /// Test: this IS the test.
    #[tokio::test]
    async fn a_failing_search_against_a_real_index_stays_fail_open() {
        let config = ReviewConfig::load(None);
        let deps = deps_with(Arc::new(FailingSearch { status: 500 }));
        let (ctx, ..) = gather_context(
            &config,
            &deps,
            &["foo".to_string()],
            &["src/a.rs".to_string()],
            "PR title",
            "PR body",
        )
        .await
        .expect("a 5xx against an existing index must degrade, not refuse");
        assert!(
            ctx.search_results.is_empty(),
            "a failed query contributes nothing, but the review still runs"
        );
    }
}
