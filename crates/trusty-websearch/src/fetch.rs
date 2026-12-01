//! One page fetch through a primp client, with upstream's limits.
//!
//! Why: the #12413 day-1 spike measures whether primp's Safari profile gets
//! through the same bot protection that upstream's curl_cffi Safari session
//! does, so the request path has to match upstream's `load`.
//! What: a fresh client per fetch (cookies kept across hops), manual
//! redirects (at most [`MAX_REDIRECTS`]), a [`MAX_BYTES`] body cap and one
//! deadline for the whole fetch. No public-address guard yet: that is phase 2.
//! Test: `tests/bots_spike.rs` (`safari_only_bot_set`, `fallback_bot_set`).

use std::time::Duration;

use primp::header::{CONTENT_TYPE, LOCATION};
use primp::{Client, Impersonate, ImpersonateOS};
use tokio::time::Instant;
use url::Url;

use crate::error::FetchError;
use crate::extract::extract;

/// Body bytes read before the read stops (upstream `2 << 20`).
pub const MAX_BYTES: usize = 2 << 20;
/// Redirect hops followed by hand.
pub const MAX_REDIRECTS: usize = 5;
/// Deadline for a whole fetch, fallbacks included.
pub const TIMEOUT: Duration = Duration::from_secs(30);
/// Connect and stall limit for one request.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
/// A scripted page with less text than this may be a bot check.
pub const SPARSE: usize = 1000;
/// A scripted page with fewer links than this may be a bot check.
pub const SPARSE_LINKS: usize = 10;

/// The link previews of Slack and iMessage, tried in order after a refusal.
pub const FALLBACK_AGENTS: [&str; 2] = [
    "Slackbot-LinkExpanding 1.0 (+https://api.slack.com/robots)",
    "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_11_1) AppleWebKit/601.2.4 (KHTML, like Gecko) Version/9.0.1 Safari/601.2.4 facebookexternalhit/1.1 Facebot Twitterbot/1.0",
];

/// Body markers of Anubis and Akamai, which answer 200 with a bot check.
pub const BOT_CHECKS: [&[u8]; 2] = [b"id=\"anubis_version\"", b"id=\"sec-if-cpt-container\""];

/// Who the client presents itself as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Identity {
    /// primp's Safari 26.4 on macOS profile: TLS, HTTP/2 and headers.
    Safari,
    /// No impersonation; only the User-Agent header is set.
    Agent(&'static str),
}

/// A fetched page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    /// The final URL after redirects.
    pub url: String,
    /// The HTML title, or empty for a non-HTML page.
    pub title: String,
    /// The extracted text, or the decoded body for a non-HTML page.
    pub text: String,
    /// Scripted, short and nearly link-free: possibly a bot check.
    pub sparse: bool,
    /// The body carries a known bot-check marker ([`BOT_CHECKS`]).
    pub bot_check: bool,
}

/// Why: the spike entry point, and the base of phase 2's `fetch`.
/// What: GETs `address` as `identity`, follows redirects by hand, reads at
/// most [`MAX_BYTES`], and extracts text from HTML. Everything, redirects
/// included, must finish before `deadline`.
/// Test: `safari_only_bot_set` (network, ignored).
pub async fn fetch_page(
    identity: Identity,
    address: &str,
    deadline: Instant,
) -> Result<Page, FetchError> {
    tokio::time::timeout_at(deadline, fetch_inner(identity, address))
        .await
        .unwrap_or(Err(FetchError::Timeout))
}

async fn fetch_inner(identity: Identity, address: &str) -> Result<Page, FetchError> {
    let client = build_client(identity)?;
    let mut url = http_url(address, None)?;
    let mut response = None;
    for _ in 0..=MAX_REDIRECTS {
        let reply = client
            .get(url.clone())
            .send()
            .await
            .map_err(|e| FetchError::Load(describe(&e)))?;
        let redirect = matches!(reply.status().as_u16(), 301 | 302 | 303 | 307 | 308);
        let location = reply
            .headers()
            .get(LOCATION)
            .and_then(|value| value.to_str().ok());
        match location {
            Some(location) if redirect => url = http_url(location, Some(&url))?,
            _ => {
                response = Some(reply);
                break;
            }
        }
    }
    let Some(mut response) = response else {
        return Err(FetchError::TooManyRedirects);
    };

    let status = response.status().as_u16();
    if status >= 400 {
        return Err(FetchError::Status(status));
    }
    let kind = content_kind(
        response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
    );
    if !(kind.starts_with("text/")
        || ["json", "xml", "javascript"]
            .iter()
            .any(|s| kind.ends_with(s)))
    {
        return Err(FetchError::NotText(kind));
    }
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| FetchError::Load(describe(&e)))?
    {
        body.extend_from_slice(&chunk);
        if body.len() >= MAX_BYTES {
            break;
        }
    }
    Ok(page_from(url, &kind, &body))
}

fn page_from(url: Url, kind: &str, body: &[u8]) -> Page {
    let bot_check = BOT_CHECKS.iter().any(|mark| contains(body, mark));
    let decoded = String::from_utf8_lossy(body);
    let html = kind == "text/html" || kind == "application/xhtml+xml";
    if !html || decoded.trim().is_empty() {
        return Page {
            url: url.to_string(),
            title: String::new(),
            text: decoded.into_owned(),
            sparse: false,
            bot_check,
        };
    }
    let page = extract(&decoded, &url);
    let scripted = contains(&body.to_ascii_lowercase(), b"<script");
    let sparse = scripted && page.text.chars().count() < SPARSE && page.links < SPARSE_LINKS;
    Page {
        url: url.to_string(),
        title: page.title,
        text: page.text,
        sparse,
        bot_check,
    }
}

fn build_client(identity: Identity) -> Result<Client, FetchError> {
    let builder = Client::builder()
        .cookie_store(true)
        .redirect(primp::redirect::Policy::none())
        .connect_timeout(REQUEST_TIMEOUT)
        .read_timeout(REQUEST_TIMEOUT);
    let builder = match identity {
        Identity::Safari => builder
            .impersonate(Impersonate::SafariV26_4)
            .impersonate_os(ImpersonateOS::MacOS),
        Identity::Agent(agent) => builder.user_agent(agent),
    };
    builder
        .build()
        .map_err(|e| FetchError::Client(describe(&e)))
}

/// Parses `address`, relative to `base` when given, and keeps http(s) only.
fn http_url(address: &str, base: Option<&Url>) -> Result<Url, FetchError> {
    let parsed = match base {
        Some(base) => base.join(address),
        None => Url::parse(address),
    };
    match parsed {
        Ok(url) if matches!(url.scheme(), "http" | "https") && url.host().is_some() => Ok(url),
        _ => Err(FetchError::NotHttp(address.to_owned())),
    }
}

/// The media type, lower case, with parameters dropped; `text/html` if absent.
fn content_kind(header: Option<&str>) -> String {
    header
        .unwrap_or("text/html")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

/// The error and its source chain on one line; primp's top-level message alone
/// ("error sending request") does not say what failed.
fn describe(error: &dyn std::error::Error) -> String {
    let mut message = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        message.push_str(": ");
        message.push_str(&cause.to_string());
        source = cause.source();
    }
    message
}
