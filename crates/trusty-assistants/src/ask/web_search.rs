//! `web_search`: a read-only live web search on the ask path (#12453).
//!
//! Why: an assistant should answer a simple lookup ("when does the store
//! open", "who won last night") without a research mode. By owner ruling the
//! default is the internal trusty-websearch library, which needs no key; an
//! owner with a paid Brave key gets Brave's results too, ranked first.
//! What: [`WebSearchTool`] takes `query` and an optional `count` (at most
//! [`MAX_COUNT`]) and asks an [`InternalProvider`] for titles, URLs and
//! snippets. The provider resolves the `brave` credential by reference at
//! each call ([`resolve_brave_key`]) and makes one trusty-websearch call; all
//! Brave HTTP code lives in that crate. A Brave failure is one short note
//! after the results, the key redacted; any other failure is a plain error.
//! Test: `super::tests::web_search_tests` — the whole module.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};
use trusty_code::tools::{ToolExecutor, ToolResult};
use trusty_common::credentials::{CredentialRef, Principal, Scope, Secret, ServiceId, authority};

use super::web_search_internal::{Found, InternalProvider};
use crate::tools::traits::SearchResult;

/// The tool's registered name.
pub const WEB_SEARCH_TOOL_NAME: &str = "web_search";

/// Results returned when the model does not ask for a number.
const DEFAULT_COUNT: usize = 3;

/// Most results one call returns.
pub const MAX_COUNT: usize = 5;

/// Characters kept from one snippet.
pub(crate) const MAX_SNIPPET_CHARS: usize = 300;

/// The credential registry key Brave's API key is stored under.
const BRAVE_PROVIDER: &str = "brave";

/// Where the provider gets the Brave key, at the moment of each call.
pub type KeySource = Arc<dyn Fn() -> Option<Secret<String>> + Send + Sync>;

/// The `brave` credential, through the credential authority (env
/// `BRAVE_API_KEY`, the local env file, then the store). Any resolution
/// failure, today only `Missing`, reads as no key. The principal is this
/// crate's service id, as the channel adapters use.
pub(crate) fn resolve_brave_key() -> Option<Secret<String>> {
    let reference = CredentialRef::parse(BRAVE_PROVIDER).ok()?;
    let principal =
        ServiceId::parse(env!("CARGO_PKG_NAME")).map_or(Principal::Operator, Principal::Service);
    authority::resolve(&reference, &principal, &Scope::read()).ok()
}

/// The `web_search` tool over one [`InternalProvider`].
/// Test: `super::tests::web_search_tests::no_key_runs_the_keyless_search_alone`.
pub struct WebSearchTool {
    provider: InternalProvider,
}

impl WebSearchTool {
    /// A tool over `provider`. Touches no network.
    pub fn new(provider: InternalProvider) -> Self {
        Self { provider }
    }

    /// The production tool: [`InternalProvider::new`]. Needs no key to
    /// register.
    pub fn live() -> Self {
        Self::new(InternalProvider::new())
    }
}

#[async_trait]
impl ToolExecutor for WebSearchTool {
    fn name(&self) -> &str {
        WEB_SEARCH_TOOL_NAME
    }

    fn schema(&self) -> Value {
        json!({
            "type": "function",
            "function": {
                "name": WEB_SEARCH_TOOL_NAME,
                "description": "Search the live web for a simple lookup. Returns title, \
                                URL and snippet per result; cite the URL. Read-only.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "query": { "type": "string", "description": "What to look up." },
                        "count": {
                            "type": "integer",
                            "description": "Results to return (default 3, at most 5)."
                        }
                    },
                    "required": ["query"]
                }
            }
        })
    }

    /// Why: the model needs results it can cite, or one plain line saying why
    /// there are none.
    /// What: validates `query`, clamps `count` to 1..=[`MAX_COUNT`], runs the
    /// provider, and formats each hit as `[n] title`, URL, snippet. A Brave
    /// failure adds one note line; any other error is an error result. Logs
    /// the query length, count and hit count only.
    /// Test: `super::tests::web_search_tests::internal_results_map_to_cited_hits`,
    /// `super::tests::web_search_tests::a_brave_failure_is_a_short_note_without_the_key`.
    async fn execute(&self, args: Value) -> ToolResult {
        let query = args
            .get("query")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        if query.is_empty() {
            return ToolResult::err("web_search needs a non-empty `query`");
        }
        let count = args
            .get("count")
            .and_then(Value::as_u64)
            .map_or(DEFAULT_COUNT, |n| (n as usize).clamp(1, MAX_COUNT));
        let result = self.provider.find(query, count).await;
        // The query text is the user's; log only its length.
        tracing::debug!(
            query_chars = query.chars().count(),
            count,
            hits = result.as_ref().map_or(0, |found| found.hits.len()),
            "ask: web_search"
        );
        match result {
            Ok(Found {
                hits,
                brave_failure,
            }) => {
                let mut text = if hits.is_empty() {
                    format!("no web results for `{query}`")
                } else {
                    format_hits(query, &hits[..hits.len().min(count)])
                };
                if let Some(reason) = brave_failure {
                    text.push_str(&format!(
                        "\n(Brave search failed: {reason}; keyless results only)"
                    ));
                }
                ToolResult::ok(text)
            }
            Err(e) => ToolResult::err(e.to_string()),
        }
    }
}

/// The result text: a lead line, then three lines per hit.
fn format_hits(query: &str, hits: &[SearchResult]) -> String {
    let mut out = format!("web results for `{query}` (cite the URL):");
    for (i, hit) in hits.iter().enumerate() {
        out.push_str(&format!(
            "\n[{}] {}\n    {}\n    {}",
            i + 1,
            hit.title,
            hit.url,
            hit.snippet
        ));
    }
    out
}
