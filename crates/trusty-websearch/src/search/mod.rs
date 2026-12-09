//! `search(query, limit)`: fan out to every engine, merge, rank.
//!
//! Why: the research agent wants fresh web results with URLs, snippets and,
//! where the snippet carries one, a date; with typed errors, not an empty
//! reply.
//! What: runs every engine in `config::ENGINES` at once, each under
//! `ENGINE_TIMEOUT`; keeps whatever answered (partial results); merges with
//! `merge::merge`; cuts to `limit` (default 8, at most 20); cleans snippets to
//! 500 characters; reads the snippet date. An engine that failed is skipped
//! for a while (`skip`), unless `SearchOptions::skip_failed_engines` is off.
//! [`search_with_brave`] adds the keyed Brave engine to the same fan-out when
//! the caller passes one; its results rank first (`merge`).
//! Test: `resolve_reports_all_failed_and_empty`, `ranks_and_cleans_results`,
//! `skipped_engine_is_not_asked`, `skip_off_asks_a_skipped_engine`,
//! `expired_skip_asks_again`;
//! network: `tests/queries.rs` (`all_queries_return_results`).

mod brave;
mod cse;
pub mod date;
mod duckduckgo;
mod engine;
mod merge;
mod skip;
mod yahoo;

use std::sync::Mutex;

use chrono::{DateTime, NaiveDate, Utc};
use futures::future::BoxFuture;
use tokio::time::Instant;

use crate::config::{
    DEFAULT_LIMIT, DUCKDUCKGO, ENGINE_TIMEOUT, ENGINES, Engine, GOOGLE_CSE, MAX_LIMIT, MAX_SNIPPET,
    YAHOO,
};
use crate::error::{EngineFailure, SearchError};
use engine::{Adapter, EngineError, Hit};
use skip::{Failure, SKIPS, Skips};

pub use brave::Brave;

/// One ranked search result.
#[derive(Debug, Clone, PartialEq)]
pub struct SearchResult {
    /// 1-based rank after the merge.
    pub rank: usize,
    /// Result title; the URL when the engines gave none.
    pub title: String,
    /// Result URL.
    pub url: String,
    /// Snippet, whitespace collapsed, at most 500 characters plus "…".
    pub snippet: String,
    /// Date read from the snippet's start, if it has one.
    pub date: Option<NaiveDate>,
    /// Engines that returned this URL.
    pub engines: Vec<&'static str>,
}

/// Results plus the engines that failed while others answered.
#[derive(Debug, Clone, PartialEq)]
pub struct SearchReport {
    /// Ranked results, at most `limit`.
    pub results: Vec<SearchResult>,
    /// Engines that gave nothing this time (partial results).
    pub failed: Vec<EngineFailure>,
}

/// How one search runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SearchOptions {
    /// Results wanted; `None` means 8, any value is clamped to 1..=20.
    pub limit: Option<usize>,
    /// Skip an engine that recently timed out (60 s) or refused us (600 s).
    /// On by default; turn it off to measure every engine on every call.
    pub skip_failed_engines: bool,
}

impl Default for SearchOptions {
    fn default() -> Self {
        SearchOptions {
            limit: None,
            skip_failed_engines: true,
        }
    }
}

/// Why: the crate's search entry point.
/// What: [`search_report`] without the failed-engine list.
/// Test: `all_queries_return_results` (network, ignored).
pub async fn search(query: &str, limit: Option<usize>) -> Result<Vec<SearchResult>, SearchError> {
    search_report(query, limit)
        .await
        .map(|report| report.results)
}

/// Why: callers that want to know which engines answered.
/// What: see the module docs; `limit` `None` means 8, and any value is
/// clamped to 1..=20.
/// Test: `all_queries_return_results` (network, ignored).
pub async fn search_report(query: &str, limit: Option<usize>) -> Result<SearchReport, SearchError> {
    search_with(
        query,
        SearchOptions {
            limit,
            ..SearchOptions::default()
        },
    )
    .await
}

/// Why: callers that need to set [`SearchOptions`], such as the criterion-1
/// measurement with the engine skip off.
/// What: see the module docs.
/// Test: `all_queries_return_results` (network, ignored).
pub async fn search_with(query: &str, options: SearchOptions) -> Result<SearchReport, SearchError> {
    search_with_brave(query, options, None).await
}

/// Why: an owner with a paid Brave key gets Brave's results on top of the
/// keyless engines, which stay the default.
/// What: [`search_with`], plus `brave` in the same fan-out when it is `Some`.
/// Brave runs under the same timeout and skip rules; its results merge with
/// the others and rank first. A Brave failure is one more entry in
/// [`SearchReport::failed`], so the keyless results still return.
/// Test: `brave_ranks_first_and_merges_with_keyless`,
/// `a_brave_failure_keeps_the_keyless_results`.
pub async fn search_with_brave(
    query: &str,
    options: SearchOptions,
    brave: Option<&Brave>,
) -> Result<SearchReport, SearchError> {
    let keyless = ENGINES.map(Keyless);
    let adapters: Vec<&dyn Adapter> = brave
        .into_iter()
        .map(|brave| brave as &dyn Adapter)
        .chain(keyless.iter().map(|engine| engine as &dyn Adapter))
        .collect();
    search_adapters(query, options, &adapters).await
}

/// Fans `query` out to `adapters`, then merges and ranks.
async fn search_adapters(
    query: &str,
    options: SearchOptions,
    adapters: &[&dyn Adapter],
) -> Result<SearchReport, SearchError> {
    let query = query.trim();
    if query.is_empty() {
        return Err(SearchError::EmptyQuery);
    }
    let limit = options.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    let skips = options.skip_failed_engines.then_some(&SKIPS);
    let answers = futures::future::join_all(
        adapters
            .iter()
            .map(|adapter| run(adapter.engine(), adapter.search(query, limit), skips)),
    )
    .await;
    resolve(answers, limit, Utc::now())
}

/// A keyless engine from `config::ENGINES`, dispatched by name.
struct Keyless(Engine);

impl Adapter for Keyless {
    fn engine(&self) -> Engine {
        self.0
    }

    fn search<'a>(
        &'a self,
        query: &'a str,
        _limit: usize,
    ) -> BoxFuture<'a, Result<Vec<Hit>, EngineError>> {
        match self.0.name {
            name if name == DUCKDUCKGO.name => Box::pin(duckduckgo::search(query)),
            name if name == YAHOO.name => Box::pin(yahoo::search(query)),
            name if name == GOOGLE_CSE.name => Box::pin(cse::search(query)),
            _ => Box::pin(async { Err(EngineError::failed("no client for this engine")) }),
        }
    }
}

type Answer = (Engine, Result<Vec<Hit>, EngineError>);

/// Asks one engine under `ENGINE_TIMEOUT`; with `skips`, an engine still
/// skipped is not asked, and a timeout or refusal starts a skip.
async fn run(
    engine: Engine,
    request: impl Future<Output = Result<Vec<Hit>, EngineError>>,
    skips: Option<&Mutex<Skips>>,
) -> Answer {
    if let Some(table) = skips
        && let Some(left) = lock(table).remaining(engine.name, Instant::now())
    {
        let reason = format!("skipped for {} s after a failure", left.as_secs());
        return (engine, Err(EngineError::failed(reason)));
    }
    let (answer, failure) = match tokio::time::timeout(ENGINE_TIMEOUT, request).await {
        Ok(Err(error)) if error.refused => (Err(error), Some(Failure::Refused)),
        Ok(answer) => (answer, None),
        Err(_) => (
            Err(EngineError::failed("timed out")),
            Some(Failure::Timeout),
        ),
    };
    if let (Some(table), Some(failure)) = (skips, failure) {
        lock(table).record(engine.name, failure, Instant::now());
    }
    (engine, answer)
}

/// The skip table, recovering from a poisoned lock (the table stays valid).
fn lock(table: &Mutex<Skips>) -> std::sync::MutexGuard<'_, Skips> {
    table
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Turns the engines' answers into results or a typed error.
fn resolve(
    answers: Vec<Answer>,
    limit: usize,
    now: DateTime<Utc>,
) -> Result<SearchReport, SearchError> {
    let mut failed = Vec::new();
    let mut lists = Vec::new();
    for (engine, answer) in answers {
        match answer {
            Ok(hits) => lists.push((engine, hits)),
            Err(error) => failed.push(EngineFailure {
                engine: engine.name,
                reason: error.reason,
            }),
        }
    }
    if lists.is_empty() {
        return Err(SearchError::AllFailed(failed));
    }
    let merged = merge::merge(&lists);
    if merged.is_empty() {
        return Err(SearchError::NoResults { failed });
    }
    let results = merged
        .into_iter()
        .take(limit)
        .enumerate()
        .map(|(index, result)| {
            let snippet = clean(&result.snippet);
            SearchResult {
                rank: index + 1,
                title: if result.title.is_empty() {
                    result.url.clone()
                } else {
                    result.title
                },
                date: date::snippet_date(&snippet, now),
                snippet,
                url: result.url,
                engines: result.engines,
            }
        })
        .collect();
    Ok(SearchReport { results, failed })
}

/// Upstream `clean`: whitespace collapsed, cut to `MAX_SNIPPET` characters.
fn clean(text: &str) -> String {
    let line = engine::collapse(text);
    if line.chars().count() > MAX_SNIPPET {
        let mut cut: String = line.chars().take(MAX_SNIPPET).collect();
        cut.push('…');
        cut
    } else {
        line
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn table_with(failure: Failure, at: Instant) -> Mutex<Skips> {
        let mut skips = Skips::default();
        skips.record(YAHOO.name, failure, at);
        Mutex::new(skips)
    }

    async fn answered() -> Result<Vec<Hit>, EngineError> {
        Ok(vec![hit("T", "https://t.example/", "s")])
    }

    #[tokio::test]
    async fn skipped_engine_is_not_asked() {
        let table = table_with(Failure::Timeout, Instant::now());
        let (_, answer) = run(YAHOO, answered(), Some(&table)).await;
        let reason = answer.map_err(|e| e.reason).expect_err("skipped");
        assert!(reason.starts_with("skipped for "), "{reason}");
    }

    #[tokio::test]
    async fn skip_off_asks_a_skipped_engine() {
        let table = table_with(Failure::Refused, Instant::now());
        let (_, answer) = run(YAHOO, answered(), None).await;
        assert_eq!(answer.map(|hits| hits.len()), Ok(1));
        assert!(lock_remaining(&table).is_some(), "the table is untouched");
    }

    #[tokio::test]
    async fn expired_skip_asks_again() {
        let past = Instant::now()
            .checked_sub(Duration::from_secs(61))
            .expect("the monotonic clock is past 61 s");
        let table = table_with(Failure::Timeout, past);
        let (_, answer) = run(YAHOO, answered(), Some(&table)).await;
        assert_eq!(answer.map(|hits| hits.len()), Ok(1));
    }

    fn lock_remaining(table: &Mutex<Skips>) -> Option<Duration> {
        lock(table).remaining(YAHOO.name, Instant::now())
    }

    fn hit(title: &str, url: &str, snippet: &str) -> Hit {
        Hit {
            title: title.into(),
            url: url.into(),
            snippet: snippet.into(),
        }
    }

    #[test]
    fn resolve_reports_all_failed_and_empty() {
        let all_failed = resolve(
            vec![
                (DUCKDUCKGO, Err(EngineError::refused("CAPTCHA"))),
                (YAHOO, Err(EngineError::failed("timed out"))),
            ],
            8,
            Utc::now(),
        );
        assert_eq!(
            all_failed.map_err(|e| e.to_string()),
            Err(
                "No results found. Engines that failed: duckduckgo: CAPTCHA; yahoo: timed out"
                    .into()
            )
        );
        let empty = resolve(
            vec![
                (DUCKDUCKGO, Ok(vec![])),
                (YAHOO, Err(EngineError::failed("HTTP 500"))),
            ],
            8,
            Utc::now(),
        );
        assert!(matches!(empty, Err(SearchError::NoResults { failed }) if failed.len() == 1));
    }

    #[test]
    fn ranks_and_cleans_results() {
        let long = "word ".repeat(200);
        let results = resolve(
            vec![
                (
                    DUCKDUCKGO,
                    Ok(vec![
                        hit("", "https://a.example/", &long),
                        hit("B", "https://b.example/", "Nov 22, 2026 · news"),
                    ]),
                ),
                (YAHOO, Ok(vec![hit("B", "https://b.example/", "x")])),
            ],
            1,
            Utc::now(),
        )
        .expect("results")
        .results;
        assert_eq!(results.len(), 1, "limit applies");
        assert_eq!(results[0].url, "https://b.example/");
        assert_eq!(results[0].date, NaiveDate::from_ymd_opt(2026, 11, 22));
        let first = resolve(
            vec![(DUCKDUCKGO, Ok(vec![hit("", "https://a.example/", &long)]))],
            8,
            Utc::now(),
        )
        .expect("results")
        .results;
        assert_eq!(first[0].title, "https://a.example/");
        assert_eq!(first[0].snippet.chars().count(), MAX_SNIPPET + 1);
        assert!(first[0].snippet.ends_with('…'));
    }
}
