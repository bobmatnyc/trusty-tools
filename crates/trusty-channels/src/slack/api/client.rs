//! BaseClient: authenticated HTTP wrapper over the Slack Web API.
//!
//! Why: Every Slack method (`chat.postMessage`, `conversations.history`, …)
//! needs the same token resolution, bearer-auth, JSON-envelope unwrapping, and
//! rate-limit handling. Centralising it here (mirroring
//! `trusty-gworkspace::api::client::BaseClient`) means each future tool handler
//! only encodes its own request/response shape.
//! What: Holds a `reqwest::Client`, a resolved bearer token (or `None`), and
//! the API base URL. `new()` resolves the token via the shared credential
//! resolver; [`BaseClient::call_method`] performs a hardened request that surfaces
//! auth failures as a typed error (never a silent anonymous retry) and honours
//! `429 Retry-After` with a bounded backoff.
//! Test: `new_succeeds_without_token` (constructor, CI-safe) here;
//! `retry_after_from_headers_*` here; the full request path (200 / 401 /
//! `ok:false` / 429) is covered in `tests/client_http.rs`.

use std::time::Duration;

use anyhow::{Context, Result};
use reqwest::header::{HeaderMap, RETRY_AFTER};
use reqwest::StatusCode;
use serde::Serialize;
use serde_json::Value;

use crate::slack::api::constants::{
    DEFAULT_RETRY_AFTER, MAX_DOWNLOAD_BYTES, MAX_RATE_LIMIT_RETRIES, MAX_RETRY_AFTER,
    SLACK_API_BASE, SLACK_PROVIDER, SLACK_USER_PROVIDER,
};
use crate::slack::api::error::SlackError;

/// Slack `ok:false` error slugs that indicate an authentication failure. These
/// arrive as HTTP 200 bodies (Slack's usual auth-error channel) and must be
/// treated exactly like an HTTP 401 — a clear, non-retryable auth error.
const AUTH_ERROR_SLUGS: &[&str] = &[
    "invalid_auth",
    "not_authed",
    "account_inactive",
    "token_revoked",
    "token_expired",
    "no_permission",
];

/// Read methods sent as `GET` with URL-query parameters and no body; every
/// other method is `POST` + JSON.
///
/// Why: Slack ignores JSON-body arguments on read methods, so a POST/JSON
/// `files.info` fails with `invalid_arguments` and a list call drops its
/// `limit`/`types`. See #7391 (lists) and #9919 (files.info and other reads).
/// What: holds every read method this client calls; write methods
/// (`chat.postMessage`, `canvases.*`, `reactions.add`, …) stay off the list.
/// Test: `tests/slack_list_http.rs::read_methods_send_params_as_get_query`,
/// `::files_info_sends_file_as_get_query`, `::write_method_still_posts_json`,
/// `::search_messages_sends_query_as_get_params`.
const GET_METHODS: &[&str] = &[
    "conversations.list",
    "users.list",
    // #9919: Slack ignores JSON args on these reads and answers invalid_arguments.
    "files.info",
    "conversations.info",
    "conversations.history",
    "conversations.replies",
    "conversations.members",
    "users.info",
    "reactions.get",
    "emoji.list",
    // #12798: user-token read; a POST/JSON body answers invalid_arguments.
    "search.messages",
];

/// Authenticated Slack Web API client (two-token model).
///
/// Why: One handle per process; live request methods send a bearer token on
/// every call and unwrap Slack's `{"ok": bool, ...}` envelope in one place.
/// Slack splits its API across two token *types*: almost every method
/// (`chat.postMessage`, `conversations.*`, `reactions.add`, …) is served by a
/// **bot** token, but `search.messages` is a **user**-scope-only method a bot
/// token cannot call. The client therefore holds both — the bot token is
/// required for normal operation, the user token is optional and only consulted
/// by the user-scope methods (issue #2640).
/// What: Wraps a `reqwest::Client`, the resolved bot token (`None` when
/// unconfigured — construction still succeeds so `tools/list` and the MCP
/// handshake work without secrets), an optional resolved user token, and the
/// API base URL (overridable for tests / enterprise endpoints).
/// Test: `new_succeeds_without_token`; request behaviour in `tests/client_http.rs`.
pub struct BaseClient {
    /// Shared HTTP client / connection pool.
    http: reqwest::Client,
    /// Resolved Slack **bot** bearer token, or `None` when unconfigured. Used by
    /// [`BaseClient::call_method`] for every bot-scope method.
    token: Option<String>,
    /// Resolved Slack **user** bearer token, or `None` when unconfigured. Used
    /// only by [`BaseClient::call_method_user`] for user-scope-only methods
    /// (`search.messages`); never substituted for the bot token.
    user_token: Option<String>,
    /// API root every method path is appended to. Defaults to [`SLACK_API_BASE`].
    base_url: String,
    /// #12453: whether the read tools add per-message permalinks
    /// (`slack-mcp serve --permalinks`). Off unless the flag is passed.
    permalinks: bool,
    /// #12453: the workspace URL from `auth.test`, fetched once on first use.
    /// Read only by the feature-gated read handlers.
    #[cfg_attr(not(feature = "unrouted-slack-mcp"), allow(dead_code))]
    workspace_url: tokio::sync::OnceCell<String>,
    /// #12800: whether the list and read tools add the fields a check needs
    /// (`slack-mcp serve --read-details`). Off unless the flag is passed.
    read_details: bool,
    /// #12800: whether a `429` is returned at once
    /// (`slack-mcp serve --no-rate-limit-retry`). Off unless the flag is passed.
    no_rate_limit_retry: bool,
    /// #12800: `(user_id, bot_id)` from `auth.test`, fetched once on first use.
    #[cfg_attr(not(feature = "unrouted-slack-mcp"), allow(dead_code))]
    identity: tokio::sync::OnceCell<(String, Option<String>)>,
}

impl BaseClient {
    /// Construct with a shared HTTP client and a resolved Slack token.
    ///
    /// Why: The binary builds exactly one client at startup. Keeping it
    /// infallible-on-missing-token (returns `Ok` with `token: None`) means the
    /// server boots for `tools/list` without credentials; the `MissingToken`
    /// error is deferred to the first call that actually needs auth.
    /// What: Builds the `reqwest::Client` and resolves both tokens through
    /// `trusty_common::credentials::resolve_key` — the bot token from
    /// [`SLACK_PROVIDER`] (`SLACK_BOT_TOKEN`) and the optional user token from
    /// [`SLACK_USER_PROVIDER`] (`SLACK_USER_TOKEN`), each via process env →
    /// `.env.local` → secure store. Returns `Err` only if the HTTP client fails
    /// to build.
    /// Test: `new_succeeds_without_token`; env-tier pickup in `tests/client_http.rs`.
    pub fn new() -> Result<Self> {
        let http = build_http_client()?;
        let token = trusty_common::credentials::resolve_key(SLACK_PROVIDER);
        let user_token = trusty_common::credentials::resolve_key(SLACK_USER_PROVIDER);
        Ok(Self {
            http,
            token,
            user_token,
            base_url: SLACK_API_BASE.to_string(),
            permalinks: false,
            workspace_url: tokio::sync::OnceCell::new(),
            read_details: false,
            no_rate_limit_retry: false,
            identity: tokio::sync::OnceCell::new(),
        })
    }

    /// Construct against an explicit base URL and bot token (no user token).
    ///
    /// Why: lets tests point the client at a local mock server, and leaves room
    /// to target an enterprise/Gov Slack endpoint without a code change. Kept
    /// as a bot-token-only shortcut so existing #2638 call sites are unchanged.
    /// What: same as [`BaseClient::with_endpoint_tokens`] with `user_token: None`.
    /// Test: the constructor used by the bot-token cases in `tests/client_http.rs`.
    pub fn with_endpoint(base_url: impl Into<String>, token: Option<String>) -> Result<Self> {
        Self::with_endpoint_tokens(base_url, token, None)
    }

    /// Construct against an explicit base URL with both tokens.
    ///
    /// Why: the two-token analogue of [`BaseClient::with_endpoint`], so tests can
    /// exercise the user-scope search path (present, missing, or bot-only) against
    /// a mock server without touching the real environment.
    /// What: takes the base URL, bot token, and optional user token directly
    /// instead of resolving them.
    /// Test: the search cases in `tests/tools_http.rs`.
    pub fn with_endpoint_tokens(
        base_url: impl Into<String>,
        token: Option<String>,
        user_token: Option<String>,
    ) -> Result<Self> {
        Ok(Self {
            http: build_http_client()?,
            token,
            user_token,
            base_url: base_url.into(),
            permalinks: false,
            workspace_url: tokio::sync::OnceCell::new(),
            read_details: false,
            no_rate_limit_retry: false,
            identity: tokio::sync::OnceCell::new(),
        })
    }

    /// Whether a bot token was resolved (a bot-scope call can be attempted).
    ///
    /// Why: callers and tests need to know if auth is configured without
    /// exposing the secret value itself.
    /// What: `true` iff a non-`None` bot token is held.
    /// Test: `tests/client_http.rs::base_client_new_resolves_env_token`.
    pub fn has_token(&self) -> bool {
        self.token.is_some()
    }

    /// Turn on per-message permalinks for the read tools.
    ///
    /// Why: #12453 — an ask instance cites every Slack message it reads. Other
    /// consumers keep the old output and make no extra `auth.test` call.
    /// What: sets the flag the read handlers check before adding a
    /// `permalink` to each message; `false` (the default) leaves reads as before.
    /// Test: `tests/permalinks_http.rs::read_channel_adds_permalinks_when_enabled`.
    #[must_use]
    pub fn with_permalinks(mut self, on: bool) -> Self {
        self.permalinks = on;
        self
    }

    /// Whether the read tools add permalinks.
    /// Test: `tests/permalinks_http.rs::read_channel_output_unchanged_without_the_flag`.
    pub fn permalinks(&self) -> bool {
        self.permalinks
    }

    /// The cell caching the workspace URL from `auth.test` (#12453).
    #[cfg_attr(not(feature = "unrouted-slack-mcp"), allow(dead_code))]
    pub(crate) fn workspace_url_cell(&self) -> &tokio::sync::OnceCell<String> {
        &self.workspace_url
    }

    /// Turn on the extra fields of the list and read tools (#12800).
    ///
    /// Why: a recurring check must tell its own and service messages, edits and
    /// archived channels apart. Other consumers keep their answers byte for
    /// byte and make no extra `auth.test` call.
    /// Test: `tests/slack_check_reads_http.rs::the_details_come_out_only_when_asked_for`.
    #[must_use]
    pub fn with_read_details(mut self, on: bool) -> Self {
        self.read_details = on;
        self
    }

    /// Whether the list and read tools add the extra fields.
    pub fn read_details(&self) -> bool {
        self.read_details
    }

    /// The cell caching `(user_id, bot_id)` from `auth.test` (#12800).
    #[cfg_attr(not(feature = "unrouted-slack-mcp"), allow(dead_code))]
    pub(crate) fn identity_cell(&self) -> &tokio::sync::OnceCell<(String, Option<String>)> {
        &self.identity
    }

    /// Return a `429` at once instead of waiting it out (#12800).
    ///
    /// Why: a check has less time than the waits of one rate-limited call can
    /// take; it must stop and come back later.
    /// What: with `on`, every method call sends one request, and a `429` is
    /// [`SlackError::RateLimited`] with `retries: 0` and the wait Slack named,
    /// not cut to [`MAX_RETRY_AFTER`] ([`DEFAULT_RETRY_AFTER`] when it named
    /// none). `false`, the default, keeps the bounded retries.
    /// Test: `tests/slack_check_reads_http.rs::a_rate_limit_comes_back_at_once_when_asked`,
    /// `::a_rate_limit_is_waited_out_by_default`.
    #[must_use]
    pub fn with_no_rate_limit_retry(mut self, on: bool) -> Self {
        self.no_rate_limit_retry = on;
        self
    }

    /// Whether a user token was resolved (a user-scope search call can be
    /// attempted).
    ///
    /// Why: the search handler needs to distinguish "no user token configured"
    /// (a clear, actionable typed error) from a live Slack failure, without
    /// exposing the secret value itself.
    /// What: `true` iff a non-`None` user token is held.
    /// Test: `tests/tools_http.rs::search_messages_without_user_token_errors`.
    pub fn has_user_token(&self) -> bool {
        self.user_token.is_some()
    }

    /// Call a Slack Web API `method` with serializable parameters, returning the decoded
    /// response envelope on success.
    ///
    /// Why: the single hardened request primitive every future tool handler
    /// reuses — one place for auth, error classification, and rate-limit
    /// backoff, so no handler re-implements (or forgets) them.
    /// What: GETs the read methods in `GET_METHODS` with query parameters;
    /// other methods POST JSON. Read parameters must serialize as a flat map
    /// of scalar values. Every request carries a bearer token. Maps HTTP 401 and
    /// auth-class `ok:false` bodies to [`SlackError::Auth`] (never retried as
    /// anonymous); honours `429 Retry-After` with a bounded backoff up to
    /// [`MAX_RATE_LIMIT_RETRIES`], then returns [`SlackError::RateLimited`];
    /// returns [`SlackError::Api`] for other `ok:false` bodies and the decoded
    /// `Value` when `ok:true`.
    /// Test: `tests/client_http.rs` (`send_ok`, `auth_401`, `auth_ok_false`,
    /// `rate_limit_retries_then_succeeds`, `rate_limit_exhausted`).
    /// Read transport: `list_channels_sends_limit_and_types_as_get_query`,
    /// `list_users_sends_limit_as_get_query`,
    /// `read_methods_send_params_as_get_query` in `tests/slack_list_http.rs`.
    pub async fn call_method<B>(&self, method: &str, body: &B) -> Result<Value, SlackError>
    where
        B: Serialize + ?Sized,
    {
        let token = self.token.as_deref().ok_or(SlackError::MissingToken)?;
        self.request(token, method, body, MAX_RATE_LIMIT_RETRIES)
            .await
    }

    /// Call a bot-token Slack method once, with no `429` retry.
    ///
    /// Why: an optional follow-up lookup (the bot identity behind a
    /// `channel_not_found`) must not hold the caller's primary error for the
    /// minutes a rate-limit backoff can take.
    /// What: the same request path as [`BaseClient::call_method`], except a
    /// `429` returns [`SlackError::RateLimited`] at once (`retries: 0`). It sets
    /// no timeout of its own; the caller bounds it.
    /// Test: `tests/tools_http.rs::channel_read_not_found_bare_when_identity_rate_limited`.
    pub async fn call_method_once<B>(&self, method: &str, body: &B) -> Result<Value, SlackError>
    where
        B: Serialize + ?Sized,
    {
        let token = self.token.as_deref().ok_or(SlackError::MissingToken)?;
        self.request(token, method, body, 0).await
    }

    /// Call a **user-scope-only** Slack method (`search.messages`) with the user
    /// token, returning the decoded response envelope on success.
    ///
    /// Why: `search.messages` rejects a bot token, so it must select the
    /// separately-resolved user token. When no user token is configured this
    /// fails fast with [`SlackError::MissingUserToken`] — it never falls back to
    /// the bot token, which Slack would reject with a confusing
    /// `not_allowed_token_type` error.
    /// What: identical hardened request path as [`BaseClient::call_method`]
    /// (401/`ok:false` auth mapping, bounded 429 backoff) but authenticated with
    /// the user token.
    /// Test: `tests/tools_http.rs::search_messages_with_user_token_returns_matches`
    /// (happy path) and `::search_messages_without_user_token_errors` (missing).
    pub async fn call_method_user<B>(&self, method: &str, body: &B) -> Result<Value, SlackError>
    where
        B: Serialize + ?Sized,
    {
        let token = self
            .user_token
            .as_deref()
            .ok_or(SlackError::MissingUserToken)?;
        self.request(token, method, body, MAX_RATE_LIMIT_RETRIES)
            .await
    }

    /// Download a private Slack file (or canvas export) via its
    /// `url_private_download` URL, authenticated with the bot token.
    ///
    /// Why: `files.info` only returns metadata (issue #3615); `slack_read_file`
    /// and `slack_read_canvas` (issue #3612 — a canvas's `canvas_id` is a file
    /// id, and Slack has no documented full-content-read method, so both tools
    /// fetch bytes the same way) need the actual bytes. Slack's private file
    /// URLs accept the same bot bearer token as the JSON Web API.
    /// What: GETs `url` with the bot token as a bearer credential; maps HTTP
    /// 401/403 to [`SlackError::Auth`], any other non-2xx status to
    /// [`SlackError::UnexpectedStatus`], and a body over
    /// [`MAX_DOWNLOAD_BYTES`] (checked via `Content-Length` first, then the
    /// actual decoded length) to [`SlackError::DownloadTooLarge`]. Returns the
    /// raw bytes on success — callers decide how to interpret them (UTF-8 text
    /// vs. binary).
    /// Test: `tests/client_http.rs::download_private_file_*`.
    pub async fn download_private_file(&self, url: &str) -> Result<Vec<u8>, SlackError> {
        let token = self.token.as_deref().ok_or(SlackError::MissingToken)?;
        let response = self.http.get(url).bearer_auth(token).send().await?;
        let status = response.status();

        if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
            return Err(SlackError::Auth {
                status: status.as_u16(),
                reason: "unauthorized file download".to_string(),
            });
        }
        if !status.is_success() {
            return Err(SlackError::UnexpectedStatus(status.as_u16()));
        }
        if response
            .content_length()
            .is_some_and(|len| len as usize > MAX_DOWNLOAD_BYTES)
        {
            return Err(SlackError::DownloadTooLarge {
                limit: MAX_DOWNLOAD_BYTES,
            });
        }

        let bytes = response.bytes().await?;
        if bytes.len() > MAX_DOWNLOAD_BYTES {
            return Err(SlackError::DownloadTooLarge {
                limit: MAX_DOWNLOAD_BYTES,
            });
        }
        Ok(bytes.to_vec())
    }

    /// The shared hardened request loop, parameterised by bearer `token`.
    ///
    /// Why: bot-scope and user-scope calls differ only in *which* token they
    /// present; every other concern (auth classification, rate-limit backoff,
    /// envelope decoding) is identical and must not be duplicated.
    /// What: sends [`GET_METHODS`] parameters in the URL query and other
    /// parameters as POST JSON to `{base_url}/{method}`, with `token` as the
    /// bearer credential;
    /// maps 401 / auth-class `ok:false` to [`SlackError::Auth`], honours
    /// `429 Retry-After` up to `max_retries` times, and returns the
    /// decoded `Value` on `ok:true`.
    /// Test: exercised through both public entry points in `tests/tools_http.rs`
    /// and `tests/client_http.rs`.
    async fn request<B>(
        &self,
        token: &str,
        method: &str,
        body: &B,
        max_retries: u32,
    ) -> Result<Value, SlackError>
    where
        B: Serialize + ?Sized,
    {
        let url = format!("{}/{}", self.base_url.trim_end_matches('/'), method);

        let mut retries: u32 = 0;
        loop {
            let request = if GET_METHODS.contains(&method) {
                self.http.get(&url).query(body)
            } else {
                self.http.post(&url).json(body)
            };
            let response = request.bearer_auth(token).send().await?;
            let status = response.status();

            if status == StatusCode::UNAUTHORIZED {
                return Err(SlackError::Auth {
                    status: status.as_u16(),
                    reason: "HTTP 401 Unauthorized".to_string(),
                });
            }

            if status == StatusCode::TOO_MANY_REQUESTS {
                if self.no_rate_limit_retry {
                    // #12800: nobody sleeps it here, so the whole wait is told.
                    return Err(SlackError::RateLimited {
                        retries,
                        retry_after: advertised_wait(response.headers()),
                    });
                }
                let retry_after = retry_after_from_headers(response.headers());
                if retries >= max_retries {
                    return Err(SlackError::RateLimited {
                        retries,
                        retry_after,
                    });
                }
                retries += 1;
                tokio::time::sleep(retry_after).await;
                continue;
            }

            if !status.is_success() {
                return Err(SlackError::UnexpectedStatus(status.as_u16()));
            }

            let value: Value = response
                .json()
                .await
                .map_err(|e| SlackError::Decode(e.to_string()))?;
            return interpret_envelope(status.as_u16(), value);
        }
    }
}

/// Build the shared `reqwest::Client` used by every `BaseClient`.
///
/// Why: one place for the user-agent and (future) timeout/pool tuning.
/// What: sets a versioned user-agent; returns the transport build error as
/// `anyhow` context.
/// Test: covered implicitly by `new_succeeds_without_token`.
fn build_http_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(concat!("trusty-channels-slack/", env!("CARGO_PKG_VERSION")))
        .build()
        .context("build reqwest client")
}

/// Interpret a decoded Slack response envelope.
///
/// Why: Slack signals most failures with HTTP 200 + `{"ok": false, "error":
/// "..."}`, so success is not implied by the status code alone.
/// What: returns `Ok(value)` when `ok` is `true`; maps auth-class error slugs
/// to [`SlackError::Auth`] and every other `ok:false` to [`SlackError::Api`].
/// Test: `auth_ok_false_maps_to_auth_error`, `api_ok_false_maps_to_api_error`.
fn interpret_envelope(status: u16, value: Value) -> Result<Value, SlackError> {
    if value.get("ok").and_then(Value::as_bool) == Some(true) {
        return Ok(value);
    }
    let slug = value
        .get("error")
        .and_then(Value::as_str)
        .unwrap_or("unknown_error")
        .to_string();
    if AUTH_ERROR_SLUGS.contains(&slug.as_str()) {
        return Err(SlackError::Auth {
            status,
            reason: slug,
        });
    }
    Err(SlackError::Api(slug))
}

/// Parse a `Retry-After` header into a bounded delay.
///
/// Why: honour Slack's advertised backoff, but never let a malformed or hostile
/// value force an unbounded (or zero-cost busy-loop) wait.
/// What: reads `Retry-After` as integer seconds, clamps to
/// `[0, MAX_RETRY_AFTER]`, and falls back to [`DEFAULT_RETRY_AFTER`] when the
/// header is missing or unparseable.
/// Test: `retry_after_from_headers_reads_seconds`,
/// `retry_after_from_headers_clamps`, `retry_after_from_headers_defaults`.
fn retry_after_from_headers(headers: &HeaderMap) -> Duration {
    advertised_wait(headers).min(MAX_RETRY_AFTER)
}

/// The wait a `Retry-After` header names in seconds, uncut, else
/// [`DEFAULT_RETRY_AFTER`].
/// Test: `retry_after_from_headers_defaults`,
/// `tests/slack_check_reads_http.rs::a_rate_limit_comes_back_at_once_when_asked`.
fn advertised_wait(headers: &HeaderMap) -> Duration {
    headers
        .get(RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
        .map_or(DEFAULT_RETRY_AFTER, Duration::from_secs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::serial]
    fn new_succeeds_without_token() {
        // Constructing must not require Slack credentials so the MCP handshake
        // and tools/list work in CI without secrets. The sandbox (#9123) hides
        // env, the dotenv file, the file store and the keychain, so "no token" is
        // forced rather than assumed.
        let _sandbox = trusty_common::credentials::test_sandbox::CredentialSandbox::enter();
        let client = BaseClient::new().expect("construct base client");
        assert!(!client.has_token(), "no bot token is configured");
        assert!(!client.has_user_token(), "no user token is configured");
    }

    #[test]
    fn with_endpoint_has_no_user_token() {
        // The bot-token-only shortcut must leave the user token absent.
        let client = BaseClient::with_endpoint("http://127.0.0.1:9", Some("xoxb".into()))
            .expect("construct");
        assert!(client.has_token());
        assert!(!client.has_user_token());
    }

    #[test]
    fn with_endpoint_tokens_reports_both() {
        let client = BaseClient::with_endpoint_tokens(
            "http://127.0.0.1:9",
            Some("xoxb".into()),
            Some("xoxp".into()),
        )
        .expect("construct");
        assert!(client.has_token());
        assert!(client.has_user_token());
    }

    #[tokio::test]
    async fn call_method_user_without_user_token_is_missing_user_token() {
        // No user token → a clear typed error, never a bot-token fallback and
        // never a network call.
        let client =
            BaseClient::with_endpoint_tokens("http://127.0.0.1:9", Some("xoxb".into()), None)
                .expect("construct");
        let err = client
            .call_method_user("search.messages", &serde_json::json!({ "query": "x" }))
            .await
            .expect_err("missing user token must error");
        assert!(matches!(err, SlackError::MissingUserToken));
    }

    #[test]
    fn retry_after_from_headers_reads_seconds() {
        let mut h = HeaderMap::new();
        h.insert(RETRY_AFTER, "2".parse().unwrap());
        assert_eq!(retry_after_from_headers(&h), Duration::from_secs(2));
    }

    #[test]
    fn retry_after_from_headers_clamps() {
        let mut h = HeaderMap::new();
        h.insert(RETRY_AFTER, "99999".parse().unwrap());
        assert_eq!(retry_after_from_headers(&h), MAX_RETRY_AFTER);
    }

    #[test]
    fn retry_after_from_headers_defaults() {
        // Missing header → default; unparseable ("date form") → default.
        assert_eq!(
            retry_after_from_headers(&HeaderMap::new()),
            DEFAULT_RETRY_AFTER
        );
        let mut h = HeaderMap::new();
        h.insert(
            RETRY_AFTER,
            "Wed, 21 Oct 2015 07:28:00 GMT".parse().unwrap(),
        );
        assert_eq!(retry_after_from_headers(&h), DEFAULT_RETRY_AFTER);
    }
}
