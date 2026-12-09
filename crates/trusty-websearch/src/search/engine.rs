//! What every search back end shares: the adapter trait, the hit type, the
//! failure type, the HTTP client and the text helpers.

use std::sync::OnceLock;

use futures::future::BoxFuture;
use primp::Client;
use scraper::{ElementRef, Selector};
use url::Url;

use crate::config::{Engine, MAX_BYTES, REQUEST_TIMEOUT, SAFARI, SAFARI_OS};
use crate::fetch::describe;

/// Why: one shape for every search back end, keyless or keyed, so the
/// fan-out, the engine timeout, the skip table and the merge treat them alike.
/// What: `engine` names the back end and its merge weight; `search` asks it
/// for up to `limit` hits (a keyless scraper may ignore `limit`). A keyed
/// engine holds the key its caller passed in; the trait never sees it.
/// Test: `brave_ranks_first_and_merges_with_keyless`,
/// `a_brave_failure_keeps_the_keyless_results`.
pub(crate) trait Adapter: Send + Sync {
    /// Name and merge weight.
    fn engine(&self) -> Engine;
    /// Up to `limit` hits for `query`, or why there are none.
    fn search<'a>(
        &'a self,
        query: &'a str,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<Hit>, EngineError>>;
}

/// One result as an engine returned it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Hit {
    pub title: String,
    pub url: String,
    pub snippet: String,
}

/// Why an engine gave no results.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EngineError {
    pub reason: String,
    /// The engine refused us (403, 429, CAPTCHA): suspend it for a while.
    pub refused: bool,
}

impl EngineError {
    pub(crate) fn failed(reason: impl Into<String>) -> Self {
        EngineError {
            reason: reason.into(),
            refused: false,
        }
    }

    pub(crate) fn refused(reason: impl Into<String>) -> Self {
        EngineError {
            reason: reason.into(),
            refused: true,
        }
    }
}

/// One Safari-profile client for all engine requests, so connections are
/// reused across searches.
pub(crate) fn client() -> Result<&'static Client, EngineError> {
    static CLIENT: OnceLock<Result<Client, String>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            Client::builder()
                .impersonate(SAFARI)
                .impersonate_os(SAFARI_OS)
                .cookie_store(true)
                .redirect(primp::redirect::Policy::limited(3))
                .connect_timeout(REQUEST_TIMEOUT)
                .read_timeout(REQUEST_TIMEOUT)
                .build()
                .map_err(|e| describe(&e))
        })
        .as_ref()
        .map_err(|reason| EngineError::failed(format!("could not build the HTTP client: {reason}")))
}

/// GETs `url` and returns the body as text; 202 (DuckDuckGo's challenge),
/// 403 and 429 count as refusals.
pub(crate) async fn get_text(url: Url) -> Result<String, EngineError> {
    let mut response = client()?
        .get(url)
        .send()
        .await
        .map_err(|e| EngineError::failed(describe(&e)))?;
    let status = response.status().as_u16();
    if matches!(status, 202 | 403 | 429) {
        return Err(EngineError::refused(format!("HTTP {status}")));
    }
    if status >= 300 {
        return Err(EngineError::failed(format!("HTTP {status}")));
    }
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| EngineError::failed(describe(&e)))?
    {
        body.extend_from_slice(&chunk);
        if body.len() >= MAX_BYTES {
            break;
        }
    }
    Ok(String::from_utf8_lossy(&body).into_owned())
}

/// A constant CSS selector; a parse failure is reported, never a panic.
pub(crate) fn selector(css: &str) -> Result<Selector, EngineError> {
    Selector::parse(css).map_err(|e| EngineError::failed(format!("bad selector {css}: {e}")))
}

/// The element's text with whitespace runs collapsed to one space.
pub(crate) fn text_of(element: ElementRef<'_>) -> String {
    collapse(&element.text().collect::<String>())
}

/// Collapses whitespace runs to one space and trims.
pub(crate) fn collapse(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `base` with `pairs` as its query string.
pub(crate) fn with_query(base: &str, pairs: &[(&str, &str)]) -> Result<Url, EngineError> {
    Url::parse_with_params(base, pairs)
        .map_err(|e| EngineError::failed(format!("bad URL {base}: {e}")))
}

/// Keeps http(s) result URLs only.
pub(crate) fn web_url(candidate: &str) -> Option<String> {
    let url = Url::parse(candidate).ok()?;
    matches!(url.scheme(), "http" | "https").then(|| url.to_string())
}
