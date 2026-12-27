//! BaseClient: authenticated HTTP wrapper over Google APIs.
//!
//! Why: Every service module needs the same auth + 401-retry pattern.
//! Centralising avoids drift and lets us add tracing/rate-limiting in
//! one place.
//! What: Wraps `reqwest::Client`, resolves access tokens through
//! `TokenStorage`, refreshes via `OAuthManager` on 401 (once).
//! Test: Logic exercised indirectly via service-level integration tests.

use std::sync::Arc;

use anyhow::{Context, Result, anyhow};
use serde_json::Value;
use tracing::{debug, warn};

use crate::api::auth::oauth::resolve_client_creds_for_profile;
use crate::api::auth::{OAuthManager, StoredToken, TokenStorage};

/// Request body variants understood by [`BaseClient::send_with_retry`].
///
/// Why: The client must speak three wire encodings — no body (GET/DELETE),
/// JSON (`application/json`), and arbitrary raw bytes with a caller-chosen
/// `Content-Type` (Drive multipart upload, Gmail already-encoded payloads).
/// Modelling them as one enum lets the 401-refresh-retry logic live in a
/// single place instead of being duplicated per encoding.
/// What: Borrowed so `send_with_retry` can rebuild the request cheaply for
/// the one retry attempt.
/// Test: Exercised transitively by every `get`/`post`/`post_raw`/`get_bytes`.
enum ReqBody<'a> {
    None,
    Json(&'a Value),
    Raw {
        content_type: &'a str,
        bytes: &'a [u8],
    },
}

impl ReqBody<'_> {
    /// Attach this body to a request builder.
    ///
    /// Why: Both the initial send and the post-refresh retry need identical
    /// body application; centralising avoids drift between the two.
    /// What: Sets JSON body, or raw bytes with an explicit `Content-Type`.
    /// Test: Covered transitively by the raw-body service tests.
    fn apply(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match self {
            ReqBody::None => req,
            ReqBody::Json(v) => req.json(v),
            ReqBody::Raw {
                content_type,
                bytes,
            } => req
                .header(reqwest::header::CONTENT_TYPE, *content_type)
                .body(bytes.to_vec()),
        }
    }
}

/// A non-JSON HTTP response captured as raw bytes plus its `Content-Type`.
///
/// Why: Binary Drive downloads (`alt=media` on images/PDFs/zips) must not be
/// force-decoded as UTF-8; callers need the bytes and the MIME to decide.
/// What: Holds the status, optional `Content-Type` header, and the body bytes.
/// Test: Consumed by `drive::files::get_drive_file_content`; branching logic
/// is unit-tested via `is_textual_mime`.
pub struct RawResponse {
    pub status: reqwest::StatusCode,
    pub content_type: Option<String>,
    pub bytes: Vec<u8>,
}

/// Authenticated Google API client.
///
/// Why: One handle per process; `Arc<TokenStorage>` because tools may run
/// concurrently and we don't want to re-read the file each call.
/// What: Holds an `OAuthManager` — the OAuth CLIENT it refreshes with is no
/// longer fixed at construction time (issue #3518): `get_access_token` /
/// `send_with_retry` each resolve the ACTING profile's own client via
/// [`resolve_client_creds_for_profile`] before calling `refresh`, falling
/// back to read-only token mode (return the stale access token, no error)
/// only when neither a per-profile nor the global client resolves for that
/// profile.
/// Test: Smoke test asserts construction succeeds with no env vars.
pub struct BaseClient {
    http: reqwest::Client,
    pub(crate) storage: Arc<TokenStorage>,
    oauth: OAuthManager,
    /// #10746 S13: a loopback root every Google API URL is sent to instead,
    /// set only by `BaseClient::with_loopback_root` (feature `loopback-seam`
    /// or this crate's own tests).
    api_root: Option<String>,
}

impl BaseClient {
    /// Construct with default token storage and refresh manager.
    pub fn new() -> Result<Self> {
        Self::with_storage(TokenStorage::new())
    }

    /// Construct over exactly `storage` (no project-tier store unless it
    /// names one).
    ///
    /// Why: the trusty-okf import adapters must read their credential only
    /// from the user-tier store under their own `HOME`, never from a
    /// `./.gworkspace-mcp/tokens.json` in whatever directory they were
    /// started in, which [`TokenStorage::new`] also reads and lets win
    /// (#8539 precedence). #10746 S13 fix round.
    /// What: as [`BaseClient::new`], with the caller's store; callers pass
    /// `TokenStorage::with_path(<home>/.gworkspace-mcp/tokens.json)`.
    /// Test: the trusty-connectors conformance suite,
    /// `crates/trusty-connectors/tests/conformance.rs`.
    pub fn with_storage(storage: TokenStorage) -> Result<Self> {
        let storage = Arc::new(storage);
        Ok(Self {
            http: reqwest::Client::builder()
                .user_agent("trusty-gworkspace/0.1")
                .build()
                .context("build reqwest client")?,
            storage,
            oauth: OAuthManager::new(),
            api_root: None,
        })
    }

    /// Send every Google API request to a loopback HTTP server instead.
    ///
    /// Why: the OKF import adapters (`trusty-connectors`, #10746 S13) run
    /// their conformance suite as real binaries against a stubbed Google
    /// HTTP layer; the service functions build their URLs from fixed
    /// constants, so the stub needs one rewrite point.
    /// What: accepts only `http://127.0.0.1:<port>`, `http://localhost:<port>`
    /// or `http://[::1]:<port>`, so a bearer token can never be sent to a
    /// remote host through it. Each `https://<host>/<path>` URL then goes to
    /// `<root>/<host>/<path>`; a URL that is not `https` is refused.
    /// Errors: any other root.
    /// #10746 S13 fix round: it exists only under the non-default feature
    /// `loopback-seam` (and in this crate's own tests), so no default or
    /// release build can send a bearer token over cleartext HTTP.
    /// Test: `loopback_root_rewrites_google_urls_and_refuses_remote_roots`.
    #[cfg(any(test, feature = "loopback-seam"))]
    pub fn with_loopback_root(mut self, root: &str) -> Result<Self> {
        let root = root.trim_end_matches('/');
        let host = root.strip_prefix("http://").unwrap_or_default();
        let name = host.rsplit_once(':').map_or("", |(h, _)| h);
        let port_ok = host
            .rsplit_once(':')
            .is_some_and(|(_, p)| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
        if !(matches!(name, "127.0.0.1" | "localhost" | "[::1]") && port_ok) {
            return Err(anyhow!(
                "api root {root:?} is not a loopback http://host:port root"
            ));
        }
        self.api_root = Some(root.to_string());
        Ok(self)
    }

    /// The URL a request is actually sent to (see `with_loopback_root`).
    fn route(&self, url: &str) -> Result<String> {
        let Some(root) = &self.api_root else {
            return Ok(url.to_string());
        };
        let rest = url
            .strip_prefix("https://")
            .ok_or_else(|| anyhow!("refusing non-https url {url} under a loopback root"))?;
        Ok(format!("{root}/{rest}"))
    }

    /// Expose storage for tools that list profiles.
    pub fn storage(&self) -> &TokenStorage {
        &self.storage
    }

    /// Test-only constructor with injectable storage.
    ///
    /// Why: `services::accounts`' account-management tools (`set_default_account`,
    /// `remove_account`) only ever touch `TokenStorage`, never the network, so
    /// their tests need a `BaseClient` backed by a temp `TokenStorage` without
    /// touching `~/.gworkspace-mcp` or real OAuth credentials.
    /// What: Builds a plain `reqwest::Client` and a stock `OAuthManager`
    /// (never invoked over the network by those tests, since nothing they
    /// exercise calls `get_access_token`'s refresh path).
    /// Test: exercised by `services::accounts::tests`.
    #[cfg(test)]
    pub(crate) fn for_test(storage: TokenStorage) -> Self {
        Self {
            http: reqwest::Client::new(),
            storage: Arc::new(storage),
            oauth: OAuthManager::new(),
            api_root: None,
        }
    }

    /// Test-only client whose single default profile `profile` holds a token
    /// an hour from expiry, backed by a fresh temp token file.
    ///
    /// Why: Service tests that drive a handler against a `wiremock` server need
    /// `get_access_token` to succeed without ever reaching the OAuth refresh
    /// path or the real `~/.gworkspace-mcp` store (shared by Drive and Tasks,
    /// #8629; Calendar and Gmail labels, #8632).
    /// What: Seeds a temp `TokenStorage` with one default profile and returns
    /// a [`BaseClient::for_test`] over it.
    /// Test: exercised by `drive::files::tests`, `tasks::tests`,
    /// `calendar::tests` and `gmail::labels::tests`.
    #[cfg(test)]
    pub(crate) fn for_test_with_token(profile: &str) -> Self {
        use crate::api::auth::models::{OAuthToken, TokenMetadata};
        use chrono::{Duration, Utc};

        let dir = std::env::temp_dir().join(format!("gw-client-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("create temp token dir");
        let client = Self::for_test(TokenStorage::with_path(dir.join("tokens.json")));
        let token = StoredToken {
            version: 1,
            metadata: TokenMetadata {
                service_name: profile.into(),
                provider: "google".into(),
                created_at: Utc::now(),
                last_refreshed: None,
                email: Some(format!("{profile}@example.com")),
                is_default: true,
            },
            token: OAuthToken {
                access_token: "test-access-token".into(),
                refresh_token: Some("r".into()),
                expires_at: Utc::now() + Duration::seconds(3600),
                scopes: vec![],
                token_type: "Bearer".into(),
            },
        };
        let map = std::collections::HashMap::from([(profile.to_string(), token)]);
        client.storage().save(&map).expect("seed token storage");
        client
    }

    /// Resolve a stored token entry, preferring (in order):
    /// 1. The explicit `account` parameter
    /// 2. `GWORKSPACE_ACCOUNT` environment variable
    /// 3. The default profile (`is_default=true` or single entry)
    fn resolve_stored(&self, account: Option<&str>) -> Result<(String, StoredToken)> {
        if let Some(name) = account {
            if let Some(t) = self.storage.get_profile(name)? {
                return Ok((name.to_string(), t));
            }
            return Err(anyhow!("no stored token for account '{name}'"));
        }
        if let Ok(env_name) = std::env::var("GWORKSPACE_ACCOUNT")
            && let Some(t) = self.storage.get_profile(&env_name)?
        {
            return Ok((env_name, t));
        }
        let t = self
            .storage
            .get_default()?
            .ok_or_else(|| anyhow!("no default Google Workspace profile found — run setup"))?;
        let name = t.metadata.service_name.clone();
        Ok((name, t))
    }

    // #10746: ok-T20 read-only scope preset
    /// The acting profile's name and the scopes recorded for its token.
    ///
    /// Why: `scope_guard` refuses a write tool on a read-only profile before
    /// any request, so it needs the same profile `get_access_token` would use.
    /// What: Resolves `account` exactly as a request does; `None` when no
    /// profile resolves (the tool call then fails as it does today).
    /// Test: `server::scope_tests`.
    pub fn recorded_scopes(&self, account: Option<&str>) -> Option<(String, Vec<String>)> {
        self.resolve_stored(account)
            .ok()
            .map(|(profile, stored)| (profile, stored.token.scopes))
    }

    /// Return an access token, refreshing if expired and possible.
    ///
    /// Why: A refresh is only possible when SOME OAuth client resolves for
    /// this profile — its own per-profile client, or (issue #3518) the
    /// global fallback. Checking that up front (rather than letting
    /// `OAuthManager::refresh` fail) keeps the existing graceful
    /// read-only-token degradation distinct from a genuine HTTP/refresh
    /// failure, which must still propagate as an error.
    /// What: Resolves credentials for `profile` via
    /// `resolve_client_creds_for_profile`; on success, refreshes and returns
    /// the new access token (any HTTP/refresh error propagates). When no
    /// client resolves at all, warns and returns the stale access token
    /// instead of failing the call.
    pub async fn get_access_token(&self, account: Option<&str>) -> Result<String> {
        let (profile, stored) = self.resolve_stored(account)?;
        if !stored.token.is_expired() {
            return Ok(stored.token.access_token);
        }
        if resolve_client_creds_for_profile(&profile).is_ok() {
            debug!(profile = %profile, "refreshing expired token");
            let new = self.oauth.refresh(&self.storage, &profile).await?;
            return Ok(new.access_token);
        }
        warn!(
            profile = %profile,
            "token expired and refresh disabled (no OAuth client credentials for this profile); \
             returning stale token"
        );
        Ok(stored.token.access_token)
    }

    /// Returns true for status codes that represent operational, not
    /// programmer, errors. We surface these as JSON `{"error": ...}`
    /// payloads rather than failing the MCP call hard.
    pub fn is_operational_error(status: reqwest::StatusCode) -> bool {
        matches!(
            status,
            reqwest::StatusCode::FORBIDDEN | reqwest::StatusCode::NOT_FOUND
        )
    }

    async fn send_with_retry(
        &self,
        method: reqwest::Method,
        url: &str,
        body: ReqBody<'_>,
        account: Option<&str>,
    ) -> Result<reqwest::Response> {
        // #10746 S13: a loopback root (tests only) rewrites the URL here, the
        // one point every request passes.
        let routed = self.route(url)?;
        let url = routed.as_str();
        let token = self.get_access_token(account).await?;
        let req = body.apply(self.http.request(method.clone(), url).bearer_auth(&token));
        debug!(method = %method, url = %url, "google api request");
        let resp = req
            .send()
            .await
            .with_context(|| format!("{method} {url}"))?;
        if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
            warn!(url = %url, "401 received — forcing refresh and retrying once");
            if let Ok((profile, _)) = self.resolve_stored(account)
                && resolve_client_creds_for_profile(&profile).is_ok()
            {
                let new = self.oauth.refresh(&self.storage, &profile).await?;
                let retry = body.apply(
                    self.http
                        .request(method.clone(), url)
                        .bearer_auth(new.access_token),
                );
                return retry.send().await.context("retry after refresh");
            }
        }
        Ok(resp)
    }

    async fn json_or_error(resp: reqwest::Response) -> Result<Value> {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if status.is_success() {
            if text.is_empty() {
                return Ok(Value::Null);
            }
            return serde_json::from_str(&text)
                .with_context(|| format!("parse response JSON: {text}"));
        }
        if Self::is_operational_error(status) {
            warn!(status = %status, body = %text, "operational error from Google API");
            return Ok(serde_json::json!({
                "error": text,
                "status": status.as_u16(),
            }));
        }
        Err(anyhow!("google api error {status}: {text}"))
    }

    pub async fn get(&self, url: &str, account: Option<&str>) -> Result<Value> {
        let resp = self
            .send_with_retry(reqwest::Method::GET, url, ReqBody::None, account)
            .await?;
        Self::json_or_error(resp).await
    }

    /// GET a URL and return the answer as it is, whatever its status.
    ///
    /// Why: a caller that waits out rate limits needs the status and the
    /// `Retry-After` header, and one that reads private mail must not have an
    /// error body logged or put into an error text, as `get` does. #14391
    /// What: the shared path with its one refresh on 401, for a named account.
    /// Test: `rate_limits_are_waited_out` in `api::sent_mail`.
    pub(crate) async fn get_response(&self, url: &str, account: &str) -> Result<reqwest::Response> {
        self.send_with_retry(reqwest::Method::GET, url, ReqBody::None, Some(account))
            .await
    }

    /// GET a URL and return the raw bytes plus `Content-Type` (no JSON parse).
    ///
    /// Why: Binary Drive downloads (`alt=media` on non-text files) and Drive
    /// attachments must be fetched as bytes; parsing as UTF-8 text corrupts
    /// images, PDFs, and archives.
    /// What: Issues the request through the shared 401-refresh path, then reads
    /// the body as bytes and captures the `Content-Type` header.
    /// Test: Consumed by `drive::files::get_drive_file_content`.
    pub async fn get_bytes(&self, url: &str, account: Option<&str>) -> Result<RawResponse> {
        let resp = self
            .send_with_retry(reqwest::Method::GET, url, ReqBody::None, account)
            .await?;
        let status = resp.status();
        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let bytes = resp.bytes().await.context("read response bytes")?.to_vec();
        Ok(RawResponse {
            status,
            content_type,
            bytes,
        })
    }

    pub async fn post(&self, url: &str, body: Value, account: Option<&str>) -> Result<Value> {
        let resp = self
            .send_with_retry(reqwest::Method::POST, url, ReqBody::Json(&body), account)
            .await?;
        Self::json_or_error(resp).await
    }

    /// POST a raw byte body with an explicit `Content-Type`.
    ///
    /// Why: Drive multipart upload (`multipart/related`) and other non-JSON
    /// wire formats cannot go through the JSON helper.
    /// What: Sends `bytes` verbatim under `content_type` through the shared
    /// 401-refresh path, then parses the JSON response envelope.
    /// Test: Consumed by `drive::files::manage_drive_file` (`upload`); body
    /// shape is unit-tested via `build_multipart_related`.
    pub async fn post_raw(
        &self,
        url: &str,
        content_type: &str,
        bytes: Vec<u8>,
        account: Option<&str>,
    ) -> Result<Value> {
        let resp = self
            .send_with_retry(
                reqwest::Method::POST,
                url,
                ReqBody::Raw {
                    content_type,
                    bytes: &bytes,
                },
                account,
            )
            .await?;
        Self::json_or_error(resp).await
    }

    /// PATCH a raw byte body with an explicit `Content-Type`.
    ///
    /// Why: Drive's media-upload endpoint replaces an existing file's content
    /// with a `PATCH` carrying the new bytes, not JSON — `patch` below would
    /// send `application/json` and Drive would store the JSON envelope as the
    /// file body (#6685).
    /// What: Sends `bytes` verbatim under `content_type` through the shared
    /// 401-refresh path, then parses the JSON response envelope.
    /// Test: `update_patches_media_to_the_existing_file_id` in
    /// `api::services::drive::files`.
    pub async fn patch_raw(
        &self,
        url: &str,
        content_type: &str,
        bytes: Vec<u8>,
        account: Option<&str>,
    ) -> Result<Value> {
        let resp = self
            .send_with_retry(
                reqwest::Method::PATCH,
                url,
                ReqBody::Raw {
                    content_type,
                    bytes: &bytes,
                },
                account,
            )
            .await?;
        Self::json_or_error(resp).await
    }

    pub async fn patch(&self, url: &str, body: Value, account: Option<&str>) -> Result<Value> {
        let resp = self
            .send_with_retry(reqwest::Method::PATCH, url, ReqBody::Json(&body), account)
            .await?;
        Self::json_or_error(resp).await
    }

    pub async fn put(&self, url: &str, body: Value, account: Option<&str>) -> Result<Value> {
        let resp = self
            .send_with_retry(reqwest::Method::PUT, url, ReqBody::Json(&body), account)
            .await?;
        Self::json_or_error(resp).await
    }

    pub async fn delete(&self, url: &str, account: Option<&str>) -> Result<Value> {
        let resp = self
            .send_with_retry(reqwest::Method::DELETE, url, ReqBody::None, account)
            .await?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if status.is_success() {
            return Ok(serde_json::json!({ "deleted": true, "status": status.as_u16() }));
        }
        if Self::is_operational_error(status) {
            return Ok(serde_json::json!({ "error": text, "status": status.as_u16() }));
        }
        Err(anyhow!("google api delete error {status}: {text}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_root_rewrites_google_urls_and_refuses_remote_roots() {
        let c = BaseClient::new()
            .unwrap()
            .with_loopback_root("http://127.0.0.1:4567/")
            .unwrap();
        assert_eq!(
            c.route("https://www.googleapis.com/drive/v3/files")
                .unwrap(),
            "http://127.0.0.1:4567/www.googleapis.com/drive/v3/files"
        );
        assert!(c.route("http://www.googleapis.com/x").is_err());
        assert_eq!(
            BaseClient::new()
                .unwrap()
                .route("https://a.example/x")
                .unwrap(),
            "https://a.example/x"
        );
        for bad in [
            "https://127.0.0.1:1",
            "http://example.com:80",
            "http://127.0.0.1",
            "http://127.0.0.1:x",
            "http://127.0.0.1.evil.com:80",
            "",
        ] {
            assert!(
                BaseClient::new().unwrap().with_loopback_root(bad).is_err(),
                "{bad} accepted"
            );
        }
    }
}
