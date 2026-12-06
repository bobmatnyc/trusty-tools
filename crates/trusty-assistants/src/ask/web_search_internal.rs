//! The internal `web_search` provider: the trusty-websearch library (#12453).
//!
//! Why: by owner ruling the default web search is the in-house
//! trusty-websearch library, which needs no account and no key. Brave stays
//! for an owner who adds a paid key (see [`super::web_search::PickedSearch`]).
//! What: [`InternalProvider`] runs a [`SearchFn`] (in production
//! [`trusty_websearch::search`]) on its own task and maps each ranked result
//! to a [`SearchResult`]: title, URL, and the snippet cut to
//! [`MAX_SNIPPET_CHARS`]. A search with no results is an empty list. Every
//! other [`SearchError`], and a panic inside the library, is a plain error.
//! The query is never logged here.
//! Test: `super::tests::web_search_tests::internal_results_map_to_cited_hits`,
//! `super::tests::web_search_tests::internal_errors_are_plain_tool_errors`.

use std::sync::Arc;

use anyhow::anyhow;
use async_trait::async_trait;
use futures::future::BoxFuture;
use trusty_websearch::SearchError;

use super::web_search::MAX_SNIPPET_CHARS;
use crate::tools::traits::{SearchProvider, SearchResult};

/// One search: `(query, n)` to ranked results or a typed error.
pub type SearchFn = Arc<
    dyn Fn(
            String,
            usize,
        ) -> BoxFuture<'static, Result<Vec<trusty_websearch::SearchResult>, SearchError>>
        + Send
        + Sync,
>;

/// The trusty-websearch provider. Needs no key.
pub struct InternalProvider {
    search: SearchFn,
}

impl Default for InternalProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl InternalProvider {
    /// The production provider over [`trusty_websearch::search`]. Connects
    /// nowhere until a search runs.
    pub fn new() -> Self {
        Self::with(Arc::new(|query: String, n: usize| {
            Box::pin(async move { trusty_websearch::search(&query, Some(n)).await })
        }))
    }

    /// A provider over `search`.
    pub fn with(search: SearchFn) -> Self {
        Self { search }
    }
}

#[async_trait]
impl SearchProvider for InternalProvider {
    async fn search(&self, query: &str, n: usize) -> anyhow::Result<Vec<SearchResult>> {
        // Its own task: a panic in the library becomes a plain error.
        let run = tokio::spawn((self.search)(query.to_string(), n))
            .await
            .map_err(|_| anyhow!("web search failed: the search stopped unexpectedly"))?;
        match run {
            Ok(hits) => Ok(hits.into_iter().take(n).map(to_hit).collect()),
            // The tool answers "no web results" for an empty list.
            Err(SearchError::NoResults { .. }) => Ok(Vec::new()),
            Err(e) => Err(anyhow!("web search failed: {e}")),
        }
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
