//! Brave Search API, the keyed engine.
//!
//! Why: an owner with a paid Brave key gets Brave's index on top of the
//! keyless engines, which stay the default.
//! What: [`Brave`] holds the key its caller passes in; this crate never reads
//! a key from the environment, a keychain or a config file. One GET to
//! `config::BRAVE_URL` with `q` and `count`, the key only in a sensitive
//! `X-Subscription-Token` header, no redirects, the body capped at
//! `config::MAX_BYTES`. `web.results[]` become hits with tags and entities
//! stripped. Any failure (status, network, size, JSON) is a short
//! [`EngineError`] reason with the key replaced by `[redacted]`; `Debug`
//! shows no key either. 401, 403 and 429 are plain failures, not refusals:
//! a paid key's 429 is a per-second quota, so Brave is not suspended.
//! Test: `parses_results_and_strips_markup`,
//! `failures_are_short_reasons_without_the_key`, `debug_redacts_the_key`,
//! `brave_ranks_first_and_merges_with_keyless`,
//! `a_brave_failure_keeps_the_keyless_results`.

use std::fmt;
use std::sync::OnceLock;

use futures::future::BoxFuture;
use primp::Client;
use primp::header::HeaderValue;
use scraper::Html;
use serde_json::Value;

use super::engine::{Adapter, EngineError, Hit, collapse, web_url, with_query};
use crate::config::{BRAVE, BRAVE_URL, Engine, MAX_BYTES, MAX_REASON, REQUEST_TIMEOUT};
use crate::fetch::describe;

/// What replaces the key in any text this module returns.
const REDACTED: &str = "[redacted]";

/// The Brave Search API engine, built from the caller's key.
#[derive(Clone)]
pub struct Brave {
    key: String,
    endpoint: String,
}

impl Brave {
    /// Brave Search with `key`, the caller's paid API key. Connects nowhere
    /// until a search runs.
    pub fn new(key: impl Into<String>) -> Self {
        Self::at(BRAVE_URL, key)
    }

    /// Brave at `endpoint`, for a loopback fixture.
    pub(crate) fn at(endpoint: impl Into<String>, key: impl Into<String>) -> Self {
        Brave {
            key: key.into(),
            endpoint: endpoint.into(),
        }
    }

    /// One search; every failure reason is cut short and has no key in it.
    async fn ask(&self, query: &str, limit: usize) -> Result<Vec<Hit>, EngineError> {
        self.request(query, limit)
            .await
            .map_err(|error| EngineError::failed(self.redact(&error.reason)))
    }

    async fn request(&self, query: &str, limit: usize) -> Result<Vec<Hit>, EngineError> {
        let mut token = HeaderValue::from_str(&self.key)
            .map_err(|_| EngineError::failed("the key is not a valid header value"))?;
        token.set_sensitive(true);
        let url = with_query(
            &self.endpoint,
            &[("q", query), ("count", &limit.to_string())],
        )?;
        let mut response = client()?
            .get(url)
            .header("Accept", "application/json")
            .header("X-Subscription-Token", token)
            .send()
            .await
            .map_err(|e| EngineError::failed(format!("request failed: {}", describe(&e))))?;
        // The body of a failed reply is never read, so it cannot echo the key.
        let status = response.status().as_u16();
        if status >= 300 {
            return Err(EngineError::failed(format!("HTTP {status}")));
        }
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|e| EngineError::failed(format!("read failed: {}", describe(&e))))?
        {
            if body.len() + chunk.len() > MAX_BYTES {
                return Err(EngineError::failed(format!(
                    "the reply is over {MAX_BYTES} bytes"
                )));
            }
            body.extend_from_slice(&chunk);
        }
        parse(&body)
    }

    /// `reason` with the key replaced and cut to `MAX_REASON` characters.
    fn redact(&self, reason: &str) -> String {
        let clean = if self.key.is_empty() {
            reason.to_owned()
        } else {
            reason.replace(&self.key, REDACTED)
        };
        if clean.chars().count() > MAX_REASON {
            let mut cut: String = clean.chars().take(MAX_REASON).collect();
            cut.push('…');
            cut
        } else {
            clean
        }
    }
}

impl fmt::Debug for Brave {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Brave")
            .field("endpoint", &self.endpoint)
            .field("key", &REDACTED)
            .finish()
    }
}

impl Adapter for Brave {
    fn engine(&self) -> Engine {
        BRAVE
    }

    fn search<'a>(
        &'a self,
        query: &'a str,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<Hit>, EngineError>> {
        Box::pin(self.ask(query, limit))
    }
}

/// One plain client for the API: no browser profile, no redirects (a 3xx
/// must not carry the key header elsewhere).
fn client() -> Result<&'static Client, EngineError> {
    static CLIENT: OnceLock<Result<Client, String>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            Client::builder()
                .user_agent(concat!("trusty-websearch/", env!("CARGO_PKG_VERSION")))
                .redirect(primp::redirect::Policy::none())
                .connect_timeout(REQUEST_TIMEOUT)
                .read_timeout(REQUEST_TIMEOUT)
                .build()
                .map_err(|e| describe(&e))
        })
        .as_ref()
        .map_err(|reason| EngineError::failed(format!("could not build the HTTP client: {reason}")))
}

/// `web.results[]` as hits; an http(s) URL is required, the rest may be empty.
fn parse(body: &[u8]) -> Result<Vec<Hit>, EngineError> {
    let reply: Value = serde_json::from_slice(body)
        .map_err(|e| EngineError::failed(format!("invalid JSON: {e}")))?;
    let field = |item: &Value, key: &str| item.get(key).and_then(Value::as_str).map(plain);
    let results = reply.pointer("/web/results").and_then(Value::as_array);
    Ok(results
        .into_iter()
        .flatten()
        .filter_map(|item| {
            Some(Hit {
                url: web_url(item.get("url")?.as_str()?)?,
                title: field(item, "title").unwrap_or_default(),
                snippet: field(item, "description").unwrap_or_default(),
            })
        })
        .collect())
}

/// `text` without HTML tags, entities decoded, whitespace collapsed.
fn plain(text: &str) -> String {
    let fragment = Html::parse_fragment(text);
    collapse(&fragment.root_element().text().collect::<String>())
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::super::{SearchOptions, search_adapters};
    use super::*;
    use crate::config::DUCKDUCKGO;
    use crate::error::EngineFailure;

    /// A key value that must never reach a result, an error or `Debug`.
    const KEY: &str = "test-brave-key-SENTINEL-7f3a";

    /// A one-shot HTTP/1.1 server on loopback answering `status` and `body`;
    /// returns the endpoint and the request text it read.
    async fn serve(status: &str, body: &str) -> (String, Arc<Mutex<String>>) {
        let reply = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("local address");
        let seen = Arc::new(Mutex::new(String::new()));
        let log = seen.clone();
        tokio::spawn(async move {
            if let Ok((mut socket, _)) = listener.accept().await {
                let mut request = [0u8; 8192];
                let read = socket.read(&mut request).await.unwrap_or(0);
                *log.lock().unwrap() = String::from_utf8_lossy(&request[..read]).into_owned();
                let _ = socket.write_all(reply.as_bytes()).await;
                let _ = socket.shutdown().await;
            }
        });
        (format!("http://{address}/search"), seen)
    }

    /// A server that accepts and never answers.
    async fn silent() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("local address");
        tokio::spawn(async move {
            let held = listener.accept().await;
            std::future::pending::<()>().await;
            drop(held);
        });
        format!("http://{address}/search")
    }

    fn results(items: &[(&str, &str, &str)]) -> String {
        let items: Vec<Value> = items
            .iter()
            .map(|(title, url, description)| {
                serde_json::json!({ "title": title, "url": url, "description": description })
            })
            .collect();
        serde_json::json!({ "web": { "results": items } }).to_string()
    }

    /// An engine that answers `hits` (by URL) without the network.
    struct Stub(Engine, Vec<&'static str>);

    impl Adapter for Stub {
        fn engine(&self) -> Engine {
            self.0
        }

        fn search<'a>(
            &'a self,
            _query: &'a str,
            _limit: usize,
        ) -> BoxFuture<'a, Result<Vec<Hit>, EngineError>> {
            let hits = self
                .1
                .iter()
                .map(|url| Hit {
                    title: format!("T {url}"),
                    url: (*url).to_owned(),
                    snippet: String::new(),
                })
                .collect();
            Box::pin(async move { Ok(hits) })
        }
    }

    fn no_skip() -> SearchOptions {
        SearchOptions {
            limit: None,
            skip_failed_engines: false,
        }
    }

    #[tokio::test]
    async fn parses_results_and_strips_markup() {
        let body = results(&[
            (
                "<strong>Rust</strong> &amp; Cargo",
                "https://example.com/1",
                "The <strong>Rust</strong>  book.",
            ),
            ("Not web", "ftp://example.com/x", ""),
        ]);
        let (url, seen) = serve("200 OK", &body).await;
        let hits = Brave::at(&url, KEY)
            .ask("rust book", 5)
            .await
            .expect("hits");
        assert_eq!(
            hits,
            vec![Hit {
                title: "Rust & Cargo".into(),
                url: "https://example.com/1".into(),
                snippet: "The Rust book.".into(),
            }]
        );
        let request = seen.lock().unwrap().to_ascii_lowercase();
        assert!(
            request.contains(&format!(
                "x-subscription-token: {}",
                KEY.to_ascii_lowercase()
            )),
            "the key goes in the header"
        );
        assert!(request.contains("count=5"), "{request}");
        assert!(request.contains("q=rust+book"), "{request}");
    }

    #[tokio::test]
    async fn failures_are_short_reasons_without_the_key() {
        let echo = format!("{{\"error\":\"bad token {KEY}\"}}");
        let cases = [
            ("401 Unauthorized", echo.as_str(), "HTTP 401"),
            ("429 Too Many Requests", "{}", "HTTP 429"),
            ("500 Internal Server Error", echo.as_str(), "HTTP 500"),
            ("302 Found", "", "HTTP 302"),
            ("200 OK", "not json", "invalid JSON"),
        ];
        for (status, body, expected) in cases {
            let (url, _) = serve(status, body).await;
            let reason = Brave::at(&url, KEY)
                .ask("rust", 5)
                .await
                .expect_err(status)
                .reason;
            assert!(reason.starts_with(expected), "{status}: {reason}");
            assert!(!reason.contains(KEY), "{status}: the key is not in it");
        }
        let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = closed.local_addr().unwrap();
        drop(closed);
        let reason = Brave::at(format!("http://{address}/search"), KEY)
            .ask("rust", 5)
            .await
            .expect_err("nothing listening")
            .reason;
        assert!(reason.starts_with("request failed"), "{reason}");
        assert!(reason.chars().count() <= MAX_REASON + 1, "{reason}");

        let long = format!("{} {KEY}", "x".repeat(400));
        let cut = Brave::at("http://unused", KEY).redact(&long);
        assert!(!cut.contains(KEY));
        assert_eq!(cut.chars().count(), MAX_REASON + 1);
    }

    #[test]
    fn debug_redacts_the_key() {
        let shown = format!("{:?}", Brave::new(KEY));
        assert!(!shown.contains(KEY), "{shown}");
        assert!(shown.contains(REDACTED), "{shown}");
    }

    /// Brave's results come first even when a keyless-only result scores
    /// higher; a URL both returned is one result naming both engines.
    #[tokio::test]
    async fn brave_ranks_first_and_merges_with_keyless() {
        let brave = Stub(
            BRAVE,
            vec!["https://b1.example/", "https://shared.example/"],
        );
        let ddg = Stub(
            DUCKDUCKGO,
            vec![
                "https://k1.example/",
                "https://shared.example/",
                "https://k2.example/",
            ],
        );
        let yahoo = Stub(crate::config::YAHOO, vec!["https://k1.example/"]);
        let report = search_adapters("rust", no_skip(), &[&brave, &ddg, &yahoo])
            .await
            .expect("results");
        let urls: Vec<&str> = report.results.iter().map(|r| r.url.as_str()).collect();
        assert_eq!(
            urls,
            [
                "https://shared.example/",
                "https://b1.example/",
                "https://k1.example/",
                "https://k2.example/",
            ]
        );
        assert_eq!(report.results[0].engines, ["brave", "duckduckgo"]);
        assert_eq!(report.results[0].rank, 1);

        // Without Brave the keyless ranking is unchanged: agreement first.
        let keyless = search_adapters("rust", no_skip(), &[&ddg, &yahoo])
            .await
            .expect("results");
        assert_eq!(keyless.results[0].url, "https://k1.example/");
    }

    /// Every Brave failure arm leaves the keyless results, with Brave listed
    /// in `failed` under a short reason that has no key.
    #[tokio::test]
    async fn a_brave_failure_keeps_the_keyless_results() {
        let echo = format!("token {KEY}");
        let mut endpoints = Vec::new();
        for (status, body) in [
            ("401 Unauthorized", echo.as_str()),
            ("429 Too Many Requests", ""),
            ("200 OK", "{not json"),
        ] {
            endpoints.push(serve(status, body).await.0);
        }
        endpoints.push(silent().await);
        let ddg = Stub(DUCKDUCKGO, vec!["https://k1.example/"]);
        for (endpoint, expected) in
            endpoints
                .iter()
                .zip(["HTTP 401", "HTTP 429", "invalid JSON", "timed out"])
        {
            let brave = Brave::at(endpoint, KEY);
            let report = search_adapters("rust", no_skip(), &[&brave, &ddg])
                .await
                .expect("the keyless results return");
            assert_eq!(report.results.len(), 1, "{expected}");
            assert_eq!(report.results[0].url, "https://k1.example/");
            let [EngineFailure { engine, reason }] = report.failed.as_slice() else {
                panic!("{expected}: {:?}", report.failed);
            };
            assert_eq!(*engine, "brave");
            assert!(reason.starts_with(expected), "{reason}");
            assert!(!reason.contains(KEY), "{reason}");
        }
    }
}
