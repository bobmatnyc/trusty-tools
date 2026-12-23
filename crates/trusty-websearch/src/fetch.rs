//! One page fetch as one identity, with upstream's limits and the address
//! guard on every hop.
//!
//! Why: the request path has to match upstream's `load` (manual redirects,
//! body cap, one deadline) and must never reach a non-public address.
//! What: per hop, the guard resolves and checks the host, and a client pinned
//! to the checked addresses sends the GET; one cookie jar spans the hops.
//! Text comes from `extract`.
//! Test: `refuses_redirect_to_loopback`, `reads_page_from_allowed_server`;
//! network: `tests/bots_spike.rs`.

use std::sync::Arc;

use primp::Client;
use primp::cookie::Jar;
use primp::header::{CONTENT_TYPE, LOCATION};
use tokio::time::Instant;
use url::Url;

use crate::config::{BOT_CHECKS, CHROME, CHROME_OS, MAX_BYTES, MAX_REDIRECTS, REQUEST_TIMEOUT};
use crate::config::{SAFARI, SAFARI_OS};
use crate::config::{SPARSE, SPARSE_LINKS};
use crate::error::FetchError;
use crate::extract::extract;
use crate::guard::{Checked, Guard};

/// Who the client presents itself as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Identity {
    /// primp's Safari profile from `config::SAFARI`: TLS, HTTP/2 and headers.
    Safari,
    /// No impersonation; only the User-Agent header is set.
    Agent(&'static str),
}

/// What one attempt presents: a public [`Identity`], or the Chrome profile
/// that only `reader`'s last fallback uses (#12413).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Profile {
    /// One of the public identities.
    Public(Identity),
    /// primp's profile from `config::CHROME`.
    Chrome,
}

impl From<Identity> for Profile {
    fn from(identity: Identity) -> Self {
        Profile::Public(identity)
    }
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
    /// The body carries a known bot-check marker (`config::BOT_CHECKS`).
    pub bot_check: bool,
}

/// Why: one attempt of the fetch flow; `reader` adds the fallbacks.
/// What: GETs `address` as `identity` through the public-address guard,
/// follows redirects by hand, reads at most `MAX_BYTES`, extracts HTML text.
/// Everything, redirects included, must finish before `deadline`.
/// Test: `safari_only_bot_set` (network, ignored).
pub async fn fetch_page(
    identity: Identity,
    address: &str,
    deadline: Instant,
) -> Result<Page, FetchError> {
    fetch_page_with(&Guard::default(), identity.into(), address, deadline).await
}

pub(crate) async fn fetch_page_with(
    guard: &Guard,
    profile: Profile,
    address: &str,
    deadline: Instant,
) -> Result<Page, FetchError> {
    tokio::time::timeout_at(deadline, load(guard, profile, address))
        .await
        .unwrap_or(Err(FetchError::Timeout))
}

async fn load(guard: &Guard, profile: Profile, address: &str) -> Result<Page, FetchError> {
    let jar = Arc::new(Jar::default());
    let mut url = http_url(address.trim(), None)?;
    let mut response = None;
    for _ in 0..=MAX_REDIRECTS {
        // #12413: every hop is resolved and checked, then pinned to the result.
        let checked = guard.check(&url).await?;
        let client = build_client(profile, &jar, &checked)?;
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
    let texty = kind.starts_with("text/")
        || ["json", "xml", "javascript"]
            .iter()
            .any(|s| kind.ends_with(s));
    if !texty {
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

fn build_client(profile: Profile, jar: &Arc<Jar>, checked: &Checked) -> Result<Client, FetchError> {
    let mut builder = Client::builder()
        .cookie_provider(Arc::clone(jar))
        .redirect(primp::redirect::Policy::none())
        .connect_timeout(REQUEST_TIMEOUT)
        .read_timeout(REQUEST_TIMEOUT);
    if let Some(name) = &checked.name {
        // Overrides win over primp's resolver and hosts file: no second lookup.
        builder = builder.resolve_to_addrs(name, &checked.addresses);
    }
    let builder = match profile {
        Profile::Public(Identity::Safari) => builder.impersonate(SAFARI).impersonate_os(SAFARI_OS),
        Profile::Public(Identity::Agent(agent)) => builder.user_agent(agent),
        // See #12413.
        Profile::Chrome => builder.impersonate(CHROME).impersonate_os(CHROME_OS),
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
pub(crate) fn describe(error: &dyn std::error::Error) -> String {
    let mut message = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        message.push_str(": ");
        message.push_str(&cause.to_string());
        source = cause.source();
    }
    message
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;

    /// A one-shot HTTP/1.1 server on loopback that answers `reply`.
    async fn serve_once(reply: &'static str) -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback");
        let address = listener.local_addr().expect("local address");
        tokio::spawn(async move {
            if let Ok((mut socket, _)) = listener.accept().await {
                let mut request = [0u8; 4096];
                let _ = socket.read(&mut request).await;
                let _ = socket.write_all(reply.as_bytes()).await;
                let _ = socket.shutdown().await;
            }
        });
        address
    }

    fn loopback_guard() -> Guard {
        Guard::allowing(vec![IpAddr::V4(Ipv4Addr::LOCALHOST)])
    }

    fn soon() -> Instant {
        Instant::now() + std::time::Duration::from_secs(10)
    }

    #[tokio::test]
    async fn reads_page_from_allowed_server() {
        let address = serve_once(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 38\r\nConnection: close\r\n\r\n<title>T</title><p>hello from test</p>",
        )
        .await;
        let page = fetch_page_with(
            &loopback_guard(),
            Identity::Agent("test").into(),
            &format!("http://{address}/"),
            soon(),
        )
        .await
        .expect("the allowed server is reachable");
        assert_eq!(
            (page.title.as_str(), page.text.as_str()),
            ("T", "hello from test")
        );
    }

    #[tokio::test]
    async fn refuses_redirect_to_loopback() {
        let address = serve_once(
            "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.2:9/secret\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        )
        .await;
        let refused = fetch_page_with(
            &loopback_guard(),
            Identity::Agent("test").into(),
            &format!("http://{address}/"),
            soon(),
        )
        .await;
        assert_eq!(refused, Err(FetchError::NotPublic("127.0.0.2".into())));
    }
}
