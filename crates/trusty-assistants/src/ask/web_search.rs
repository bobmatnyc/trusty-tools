//! `web_search`: a read-only live web search on the ask path (#12453).
//!
//! Why: an assistant should answer a simple lookup ("when does the store
//! open", "who won last night") without a research mode. By owner ruling the
//! default is the internal trusty-websearch library, which needs no key; an
//! owner with a paid Brave key gets Brave instead.
//! What: [`WebSearchTool`] takes `query` and an optional `count` (at most
//! [`MAX_COUNT`]) and asks a [`SearchProvider`] for titles, URLs and snippets.
//! [`PickedSearch`], the registered provider, picks at each call: Brave when
//! the `brave` credential resolves, else the internal provider
//! ([`super::web_search_internal::InternalProvider`]). [`BraveSearch`]
//! resolves the `brave` credential by reference through the credential
//! authority at call time; used alone with no key it returns [`NoSearchKey`]
//! before any request. The HTTP call has a [`TIMEOUT`], a [`MAX_BODY_BYTES`]
//! cap and no redirects; any network, status (3xx included) or parse failure
//! is a plain error result. The key is sent only as a sensitive header and is
//! scrubbed from every error message.
//! Test: `super::tests::web_search_tests` — the whole module.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, anyhow, bail};
use async_trait::async_trait;
use reqwest::header::HeaderValue;
use serde::Deserialize;
use serde_json::{Value, json};
use trusty_code::tools::{ToolExecutor, ToolResult};
use trusty_common::credentials::{CredentialRef, Principal, Scope, Secret, ServiceId, authority};

use super::web_search_internal::InternalProvider;
use crate::tools::traits::{SearchProvider, SearchResult};

/// The tool's registered name.
pub const WEB_SEARCH_TOOL_NAME: &str = "web_search";

/// The whole result when no search key is set. No request is made.
pub const NO_SEARCH_KEY: &str = "no search key is set";

/// Results returned when the model does not ask for a number.
const DEFAULT_COUNT: usize = 3;

/// Most results one call returns.
pub const MAX_COUNT: usize = 5;

/// Request timeout, connect included.
pub const TIMEOUT: Duration = Duration::from_secs(10);

/// Largest response body read; a larger one is an error.
pub const MAX_BODY_BYTES: usize = 256 * 1024;

/// Characters kept from one snippet.
pub(crate) const MAX_SNIPPET_CHARS: usize = 300;

/// Brave Search's web endpoint.
const BRAVE_ENDPOINT: &str = "https://api.search.brave.com/res/v1/web/search";

/// The credential registry key Brave's API key is stored under.
const BRAVE_PROVIDER: &str = "brave";

/// The provider has no key. [`WebSearchTool`] answers [`NO_SEARCH_KEY`].
#[derive(Debug, thiserror::Error)]
#[error("no search key is set")]
pub struct NoSearchKey;

/// Where a provider gets its key, at the moment of each call.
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

/// Brave Search over HTTP.
/// Test: `super::tests::web_search_tests::a_200_response_maps_to_cited_results`.
pub struct BraveSearch {
    endpoint: String,
    key: KeySource,
}

impl Default for BraveSearch {
    fn default() -> Self {
        Self::new()
    }
}

impl BraveSearch {
    /// The production provider. Resolves nothing and connects nowhere until
    /// a search runs.
    pub fn new() -> Self {
        Self::with(BRAVE_ENDPOINT, Arc::new(resolve_brave_key))
    }

    /// A provider at `endpoint` taking its key from `key`.
    pub fn with(endpoint: impl Into<String>, key: KeySource) -> Self {
        Self {
            endpoint: endpoint.into(),
            key,
        }
    }

    /// The key, if one resolves now and is not empty.
    fn resolve_key(&self) -> Option<Secret<String>> {
        (self.key)().filter(|key| !key.expose().is_empty())
    }

    /// A search with `key`, every error scrubbed of it.
    async fn search_keyed(
        &self,
        key: &Secret<String>,
        query: &str,
        n: usize,
    ) -> anyhow::Result<Vec<SearchResult>> {
        let key = key.expose();
        // Belt and braces: no error text may carry the key.
        self.fetch(key, query, n)
            .await
            .map_err(|e| anyhow!("{}", e.to_string().replace(key.as_str(), "[redacted]")))
    }

    /// One request with `key`; errors may name anything but the key.
    async fn fetch(&self, key: &str, query: &str, n: usize) -> anyhow::Result<Vec<SearchResult>> {
        let mut token = HeaderValue::from_str(key)
            .map_err(|_| anyhow!("the search key is not a valid header value"))?;
        token.set_sensitive(true);
        // No redirects: a 3xx must not carry the token header elsewhere.
        let client = reqwest::Client::builder()
            .timeout(TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .context("web search client could not be built")?;
        let mut resp = client
            .get(&self.endpoint)
            .query(&[("q", query), ("count", &n.to_string())])
            .header("Accept", "application/json")
            .header("X-Subscription-Token", token)
            .send()
            .await
            .map_err(|e| anyhow!("web search request failed: {}", e.without_url()))?;
        let status = resp.status();
        if !status.is_success() {
            bail!("web search failed: the provider returned HTTP {status}");
        }
        if resp
            .content_length()
            .is_some_and(|len| len > MAX_BODY_BYTES as u64)
        {
            bail!("web search failed: the response is over {MAX_BODY_BYTES} bytes");
        }
        let mut body = Vec::new();
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| anyhow!("web search response could not be read: {}", e.without_url()))?
        {
            if body.len() + chunk.len() > MAX_BODY_BYTES {
                bail!("web search failed: the response is over {MAX_BODY_BYTES} bytes");
            }
            body.extend_from_slice(&chunk);
        }
        let parsed: BraveResponse = serde_json::from_slice(&body)
            .map_err(|e| anyhow!("web search response is not the expected JSON: {e}"))?;
        Ok(parsed
            .web
            .map(|web| web.results)
            .unwrap_or_default()
            .into_iter()
            .take(n)
            .map(|hit| SearchResult {
                title: plain(&hit.title),
                url: hit.url,
                snippet: plain(&hit.description),
            })
            .collect())
    }
}

#[async_trait]
impl SearchProvider for BraveSearch {
    async fn search(&self, query: &str, n: usize) -> anyhow::Result<Vec<SearchResult>> {
        let Some(key) = self.resolve_key() else {
            return Err(NoSearchKey.into());
        };
        self.search_keyed(&key, query, n).await
    }
}

/// The registered provider: Brave when a Brave key resolves, else internal.
/// Test: `super::tests::web_search_tests::the_pick_is_internal_without_a_brave_key_and_brave_with_one`.
pub struct PickedSearch {
    brave: BraveSearch,
    keyless: Arc<dyn SearchProvider>,
}

impl Default for PickedSearch {
    fn default() -> Self {
        Self::new()
    }
}

impl PickedSearch {
    /// The production pick: [`BraveSearch::new`] and
    /// [`InternalProvider::new`]. Resolves nothing until a search runs.
    pub fn new() -> Self {
        Self::with(BraveSearch::new(), Arc::new(InternalProvider::new()))
    }

    /// A pick between `brave` and the keyless provider `keyless`.
    pub fn with(brave: BraveSearch, keyless: Arc<dyn SearchProvider>) -> Self {
        Self { brave, keyless }
    }
}

#[async_trait]
impl SearchProvider for PickedSearch {
    /// Why: the owner's default is the internal search; a paid Brave key is
    /// the owner's opt-in, read at each call so adding or removing it needs
    /// no restart.
    /// What: resolves the Brave key once; with a non-empty key runs Brave with
    /// it, otherwise the internal provider. No fallback between them.
    /// Test: `super::tests::web_search_tests::the_pick_is_internal_without_a_brave_key_and_brave_with_one`.
    async fn search(&self, query: &str, n: usize) -> anyhow::Result<Vec<SearchResult>> {
        match self.brave.resolve_key() {
            Some(key) => self.brave.search_keyed(&key, query, n).await,
            None => self.keyless.search(query, n).await,
        }
    }
}

/// Brave's response, the fields read.
#[derive(Deserialize)]
struct BraveResponse {
    #[serde(default)]
    web: Option<BraveWeb>,
}

#[derive(Deserialize)]
struct BraveWeb {
    #[serde(default)]
    results: Vec<BraveHit>,
}

#[derive(Deserialize)]
struct BraveHit {
    title: String,
    url: String,
    #[serde(default)]
    description: String,
}

/// `text` without HTML tags and common entities, cut to [`MAX_SNIPPET_CHARS`].
fn plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_tag = false;
    for c in text.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    let out = out
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&");
    out.trim().chars().take(MAX_SNIPPET_CHARS).collect()
}

/// The `web_search` tool over one [`SearchProvider`].
/// Test: `super::tests::web_search_tests::no_key_answers_the_exact_text_and_makes_no_request`.
pub struct WebSearchTool {
    provider: Arc<dyn SearchProvider>,
}

impl WebSearchTool {
    /// A tool over `provider`. Touches no network.
    pub fn new(provider: Arc<dyn SearchProvider>) -> Self {
        Self { provider }
    }

    /// The production tool: [`PickedSearch::new`]. Needs no key to register.
    pub fn picked() -> Self {
        Self::new(Arc::new(PickedSearch::new()))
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
    /// provider, and formats each hit as `[n] title`, URL, snippet.
    /// [`NoSearchKey`] becomes exactly [`NO_SEARCH_KEY`]; any other error is
    /// an error result. Logs the query length, count and hit count only.
    /// Test: `super::tests::web_search_tests::a_200_response_maps_to_cited_results`,
    /// `super::tests::web_search_tests::a_failed_or_malformed_response_is_an_error_without_the_key`.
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
        let result = self.provider.search(query, count).await;
        // The query text is the user's; log only its length.
        tracing::debug!(
            query_chars = query.chars().count(),
            count,
            hits = result.as_ref().map_or(0, Vec::len),
            "ask: web_search"
        );
        match result {
            Ok(hits) if hits.is_empty() => ToolResult::ok(format!("no web results for `{query}`")),
            Ok(hits) => ToolResult::ok(format_hits(query, &hits[..hits.len().min(count)])),
            Err(e) if e.downcast_ref::<NoSearchKey>().is_some() => ToolResult::ok(NO_SEARCH_KEY),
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
