//! GET requests for one named account that wait out rate limits. #14482
//!
//! Why: the sent-mail and the Drive import read private data for hours. Both
//! need the same wait on Google's limits, and an error that never holds text
//! from Google, because its bodies can name an address or a file.
//! What: `Reads` over `BaseClient::get_response`: an answer as JSON, or as
//! bytes up to a limit. [`ReadError`] carries a status at most.
//! Test: `rate_limits_are_waited_out`, `a_refusal_is_not_waited_for`,
//! `a_wait_is_bounded_and_obeys_retry_after`,
//! `a_content_over_the_limit_is_not_kept`.

use std::time::Duration;

use chrono::{DateTime, Utc};
use serde_json::Value;

use crate::api::client::BaseClient;

/// The longest pause this side picks by itself; `Retry-After` may ask more.
const MAX_STEP: Duration = Duration::from_secs(64);
/// How long one request may take before it counts as a network failure.
const REQUEST_LIMIT: Duration = Duration::from_secs(120);
/// The reasons of a 403 that mean "too fast", not "not allowed".
const RATE_REASONS: [&str; 3] = [
    "rateLimitExceeded",
    "userRateLimitExceeded",
    "RATE_LIMIT_EXCEEDED",
];
/// The reason of a 403 for a document over Google's limit for an export.
const EXPORT_REASONS: [&str; 1] = ["exportSizeLimitExceeded"];
/// The most of an error body that is looked at.
const ERROR_BODY: usize = 64 * 1024;
/// The most of a JSON answer that is taken: a page of 1,000 files or a mail.
const JSON_BODY: usize = 100 * 1024 * 1024;

/// Why a read failed. No variant carries text from Google.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ReadError {
    /// No usable sign-in for the named account.
    #[error("the sign-in of this account is missing or was refused")]
    SignIn,
    /// Google says this sign-in may not read this (403, not a rate limit).
    #[error("Google refused this read: the sign-in may not read it")]
    Refused,
    /// The item does not exist (404).
    #[error("the item does not exist any more")]
    Missing,
    /// The content is over the limit of the caller or of a Google export.
    #[error("the content is over the size limit")]
    TooLarge,
    /// The rate limit lasted longer than the wait allowed.
    #[error("Google still limits the reads (status {0}) after the longest wait")]
    Limited(u16),
    /// Any other status.
    #[error("Google answered with status {0}")]
    Status(u16),
    /// No answer.
    #[error("Google could not be reached")]
    Network,
    /// An answer that does not have the expected form.
    #[error("Google answered in an unexpected form")]
    BadReply,
}

/// How long one read waits out rate limits.
#[derive(Debug, Clone, Copy)]
pub struct Wait {
    /// The first pause; each further one doubles, up to 64 seconds.
    pub first: Duration,
    /// The most one read waits in all.
    pub total: Duration,
}

impl Default for Wait {
    fn default() -> Self {
        Wait {
            first: Duration::from_secs(1),
            total: Duration::from_secs(600),
        }
    }
}

/// The reads of one account; there is no default account and no write.
pub(crate) struct Reads {
    client: BaseClient,
    pub(crate) account: String,
    wait: Wait,
}

impl Reads {
    pub(crate) fn new(client: BaseClient, account: &str, wait: Wait) -> Reads {
        Reads {
            client,
            account: account.to_string(),
            wait,
        }
    }

    /// The JSON answer of `url`.
    pub(crate) async fn json(&self, url: &str) -> Result<Value, ReadError> {
        let body = self.get(url, JSON_BODY, self.wait.total).await?;
        serde_json::from_slice(&body).map_err(|_| ReadError::BadReply)
    }

    /// The bytes `url` gives, or `TooLarge` when they are more than `limit`.
    ///
    /// Why: one document that Google fails to give (a 5xx on every try) must
    /// not hold a run for the whole wait, so a server error is waited out for
    /// at most `server`; a rate limit still for the whole wait.
    /// Test: `a_content_over_the_limit_is_not_kept`.
    pub(crate) async fn bytes(
        &self,
        url: &str,
        limit: usize,
        server: Duration,
    ) -> Result<Vec<u8>, ReadError> {
        self.get(url, limit, server.min(self.wait.total)).await
    }

    /// GET with the wait on rate limits; `server` bounds the wait on a 5xx.
    async fn get(&self, url: &str, limit: usize, server: Duration) -> Result<Vec<u8>, ReadError> {
        let mut waited = Duration::ZERO;
        let mut step = self.wait.first;
        loop {
            let call = self.client.get_response(url, &self.account);
            let reply = tokio::time::timeout(REQUEST_LIMIT, call)
                .await
                .map_err(|_| ReadError::Network)?
                .map_err(|e| {
                    if e.chain().any(|c| c.is::<reqwest::Error>()) {
                        ReadError::Network
                    } else {
                        ReadError::SignIn
                    }
                })?;
            let status = reply.status().as_u16();
            let good = reply.status().is_success();
            let asked = retry_after(reply.headers(), Utc::now());
            let body = read_body(reply, if good { limit } else { ERROR_BODY });
            let body = tokio::time::timeout(REQUEST_LIMIT, body)
                .await
                .map_err(|_| ReadError::Network)?;
            if good {
                return body;
            }
            let body = match body {
                Ok(body) => body,
                Err(ReadError::TooLarge) => Vec::new(),
                Err(e) => return Err(e),
            };
            let most = match status {
                401 => return Err(ReadError::SignIn),
                404 => return Err(ReadError::Missing),
                429 => self.wait.total,
                500..=599 => server,
                403 if names_reason(&body, &RATE_REASONS) => self.wait.total,
                403 if names_reason(&body, &EXPORT_REASONS) => return Err(ReadError::TooLarge),
                403 => return Err(ReadError::Refused),
                other => return Err(ReadError::Status(other)),
            };
            let pause = asked.unwrap_or_default().max(step);
            if waited.saturating_add(pause) > most {
                return Err(ReadError::Limited(status));
            }
            tokio::time::sleep(pause).await;
            waited += pause;
            step = step.saturating_mul(2).min(MAX_STEP);
        }
    }
}

/// The body of `reply`; it is dropped as soon as it passes `limit`.
async fn read_body(mut reply: reqwest::Response, limit: usize) -> Result<Vec<u8>, ReadError> {
    let mut out = Vec::new();
    while let Some(part) = reply.chunk().await.map_err(|_| ReadError::Network)? {
        if out.len() + part.len() > limit {
            return Err(ReadError::TooLarge);
        }
        out.extend_from_slice(&part);
    }
    Ok(out)
}

/// The pause a `Retry-After` header asks for: seconds, or an HTTP date.
pub(crate) fn retry_after(
    headers: &reqwest::header::HeaderMap,
    now: DateTime<Utc>,
) -> Option<Duration> {
    let value = headers.get(reqwest::header::RETRY_AFTER)?.to_str().ok()?;
    if let Ok(seconds) = value.trim().parse::<u64>() {
        return Some(Duration::from_secs(seconds));
    }
    let until = DateTime::parse_from_rfc2822(value.trim()).ok()?;
    // One second more, because the header drops the fraction.
    let left = (until.with_timezone(&Utc) - now).num_seconds() + 1;
    Some(Duration::from_secs(u64::try_from(left).unwrap_or(0)))
}

/// Whether the body of a 403 names one of `reasons`.
fn names_reason(body: &[u8], reasons: &[&str]) -> bool {
    let Ok(body) = serde_json::from_slice::<Value>(body) else {
        return false;
    };
    ["errors", "details"].iter().any(|list| {
        body["error"][*list].as_array().is_some_and(|all| {
            all.iter()
                .filter_map(|e| e["reason"].as_str())
                .any(|r| reasons.contains(&r))
        })
    })
}
