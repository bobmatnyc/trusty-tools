//! The `web_search` provider: the trusty-websearch library (#12453).
//!
//! Why: by owner ruling the default web search is the in-house
//! trusty-websearch library, which needs no account and no key; an owner's
//! paid Brave key adds Brave, whose adapter also lives in that library.
//! What: [`InternalProvider`] resolves the Brave key through its
//! [`KeySource`] at each call; an empty key counts as none. It then makes one
//! [`SearchFn`] call (in production [`trusty_websearch::search_with_brave`])
//! on its own task, with a [`Brave`] only when a key resolved. Each ranked
//! result maps to a [`SearchResult`]: title, URL, and the snippet cut to
//! [`MAX_SNIPPET_CHARS`]. A Brave entry in the report's failed list becomes
//! [`Found::brave_failure`]. A search with no results is an empty list.
//! Every other [`SearchError`], and a panic inside the library, is a plain
//! error. The key is replaced by `[redacted]` in every text returned; the
//! query is never logged here.
//! Test: `super::tests::web_search_tests::internal_results_map_to_cited_hits`,
//! `super::tests::web_search_tests::internal_errors_are_plain_tool_errors`,
//! `super::tests::web_search_tests::a_brave_failure_is_a_short_note_without_the_key`.

use std::sync::Arc;

use anyhow::anyhow;
use futures::future::BoxFuture;
use trusty_common::credentials::Secret;
use trusty_websearch::config::BRAVE;
use trusty_websearch::{Brave, EngineFailure, SearchError, SearchOptions, SearchReport};

use super::web_search::{KeySource, MAX_SNIPPET_CHARS, resolve_brave_key};
use crate::tools::traits::SearchResult;

/// One search: query, options and the Brave engine (when a key resolved) to
/// a ranked report or a typed error.
pub type SearchFn = Arc<
    dyn Fn(
            String,
            SearchOptions,
            Option<Brave>,
        ) -> BoxFuture<'static, Result<SearchReport, SearchError>>
        + Send
        + Sync,
>;

/// What one search found.
#[derive(Debug, Default)]
pub struct Found {
    /// At most `n` hits, best first.
    pub hits: Vec<SearchResult>,
    /// Why Brave gave nothing, the key redacted; `None` when no key was set
    /// or Brave answered.
    pub brave_failure: Option<String>,
}

/// The trusty-websearch provider. Needs no key; uses Brave when one resolves.
pub struct InternalProvider {
    key: KeySource,
    search: SearchFn,
}

impl Default for InternalProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl InternalProvider {
    /// The production provider: the `brave` credential by reference and
    /// [`trusty_websearch::search_with_brave`]. Resolves nothing and connects
    /// nowhere until a search runs.
    pub fn new() -> Self {
        Self::with(
            Arc::new(resolve_brave_key),
            Arc::new(
                |query: String, options: SearchOptions, brave: Option<Brave>| {
                    Box::pin(async move {
                        trusty_websearch::search_with_brave(&query, options, brave.as_ref()).await
                    })
                },
            ),
        )
    }

    /// A provider taking its Brave key from `key` and searching with `search`.
    pub fn with(key: KeySource, search: SearchFn) -> Self {
        Self { key, search }
    }

    /// Why: the one search call the `web_search` tool makes.
    /// What: see the module docs; `n` is both the limit asked and the most
    /// hits returned.
    /// Test: `super::tests::web_search_tests::the_brave_key_is_resolved_by_reference_at_call_time`.
    pub async fn find(&self, query: &str, n: usize) -> anyhow::Result<Found> {
        let key = (self.key)().filter(|key| !key.expose().is_empty());
        let brave = key.as_ref().map(|key| Brave::new(key.expose().as_str()));
        let options = SearchOptions {
            limit: Some(n),
            ..SearchOptions::default()
        };
        // Its own task: a panic in the library becomes a plain error.
        let run = tokio::spawn((self.search)(query.to_string(), options, brave))
            .await
            .map_err(|_| anyhow!("web search failed: the search stopped unexpectedly"))?;
        let redact = |text: &str| redact(text, key.as_ref());
        match run {
            Ok(report) => Ok(Found {
                brave_failure: brave_failure(&report.failed).map(redact),
                hits: report.results.into_iter().take(n).map(to_hit).collect(),
            }),
            // The tool answers "no web results" for an empty list.
            Err(SearchError::NoResults { failed }) => Ok(Found {
                hits: Vec::new(),
                brave_failure: brave_failure(&failed).map(redact),
            }),
            Err(e) => Err(anyhow!("web search failed: {}", redact(&e.to_string()))),
        }
    }
}

/// Brave's reason in `failed`, if Brave is there.
fn brave_failure(failed: &[EngineFailure]) -> Option<&str> {
    failed
        .iter()
        .find(|failure| failure.engine == BRAVE.name)
        .map(|failure| failure.reason.as_str())
}

/// `text` with `key` replaced; the library redacts too, this is the second
/// line of defence.
fn redact(text: &str, key: Option<&Secret<String>>) -> String {
    match key {
        Some(key) => text.replace(key.expose().as_str(), "[redacted]"),
        None => text.to_string(),
    }
}

/// One trusty-websearch result as a tool hit.
fn to_hit(hit: trusty_websearch::SearchResult) -> SearchResult {
    SearchResult {
        title: hit.title.trim().to_string(),
        url: hit.url,
        snippet: hit.snippet.trim().chars().take(MAX_SNIPPET_CHARS).collect(),
    }
}
