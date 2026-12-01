//! `search(query, limit)`: fan out to every engine, merge, rank.
//!
//! Why: the research agent wants fresh web results with URLs, snippets and,
//! where the snippet carries one, a date; with typed errors, not an empty
//! reply.
//! What: runs every engine in `config::ENGINES` at once, each under
//! `ENGINE_TIMEOUT`; keeps whatever answered (partial results); merges with
//! `merge::merge`; cuts to `limit` (default 8, at most 20); cleans snippets to
//! 500 characters; reads the snippet date. An engine that refused us is
//! skipped for `ENGINE_SUSPENSION`, one that timed out for
//! `TIMEOUT_SUSPENSION`, so a blocked engine does not cost every search its
//! full timeout.
//! Test: `resolve_reports_all_failed_and_empty`, `ranks_and_cleans_results`;
//! network: `tests/queries.rs` (`all_queries_return_results`).

mod cse;
pub mod date;
mod duckduckgo;
mod engine;
mod merge;
mod yahoo;

use std::sync::Mutex;

use chrono::{DateTime, NaiveDate, Utc};
use tokio::time::Instant;

use crate::config::{
    DEFAULT_LIMIT, DUCKDUCKGO, ENGINE_SUSPENSION, ENGINE_TIMEOUT, ENGINES, Engine, GOOGLE_CSE,
    MAX_LIMIT, MAX_SNIPPET, TIMEOUT_SUSPENSION, YAHOO,
};
use crate::error::{EngineFailure, SearchError};
use engine::{EngineError, Hit};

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
    let query = query.trim();
    if query.is_empty() {
        return Err(SearchError::EmptyQuery);
    }
    let limit = limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    let answers = futures::future::join_all(ENGINES.iter().map(|engine| ask(*engine, query))).await;
    resolve(answers, limit, Utc::now())
}

/// Sends `query` to one engine from `config::ENGINES`.
async fn ask(engine: Engine, query: &str) -> Answer {
    match engine.name {
        name if name == DUCKDUCKGO.name => run(engine, duckduckgo::search(query)).await,
        name if name == YAHOO.name => run(engine, yahoo::search(query)).await,
        name if name == GOOGLE_CSE.name => run(engine, cse::search(query)).await,
        _ => (
            engine,
            Err(EngineError::failed("no client for this engine")),
        ),
    }
}

type Answer = (Engine, Result<Vec<Hit>, EngineError>);

static SUSPENDED: Mutex<Vec<(&'static str, Instant)>> = Mutex::new(Vec::new());

async fn run(
    engine: Engine,
    request: impl Future<Output = Result<Vec<Hit>, EngineError>>,
) -> Answer {
    if let Some(left) = suspended_for(engine.name) {
        let reason = format!("skipped for {} s after a failure", left.as_secs());
        return (engine, Err(EngineError::failed(reason)));
    }
    let (answer, pause) = match tokio::time::timeout(ENGINE_TIMEOUT, request).await {
        Ok(Err(error)) if error.refused => (Err(error), Some(ENGINE_SUSPENSION)),
        Ok(answer) => (answer, None),
        Err(_) => (
            Err(EngineError::failed("timed out")),
            Some(TIMEOUT_SUSPENSION),
        ),
    };
    if let Some(pause) = pause {
        let mut suspended = SUSPENDED.lock().unwrap_or_else(|p| p.into_inner());
        suspended.retain(|(name, _)| *name != engine.name);
        suspended.push((engine.name, Instant::now() + pause));
    }
    (engine, answer)
}

fn suspended_for(name: &str) -> Option<std::time::Duration> {
    let suspended = SUSPENDED.lock().unwrap_or_else(|p| p.into_inner());
    let (_, until) = suspended.iter().find(|(n, _)| *n == name)?;
    until.checked_duration_since(Instant::now())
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
    use super::*;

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
