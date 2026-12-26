//! Reads the sent mail of one named account: which mailbox it is, one page
//! of the listing, one message. #14391
//!
//! Why: the sent-mail import needs three things the shared calls in `bulk`
//! do not give: a wait on Google's rate limits, an error that never holds
//! text from Google (their bodies can name an address), and a query the
//! caller cannot widen past sent mail.
//! What: [`SentMailReader`] over [`BaseClient::get_response`]. Every request
//! is a GET. [`ReadError`] carries a status at most.
//! Test: `rate_limits_are_waited_out`, `a_refusal_is_not_waited_for`,
//! `a_wait_is_bounded_and_obeys_retry_after`,
//! `the_reader_only_gets_and_lists_only_sent_mail`.

use std::time::Duration;

use chrono::{DateTime, Utc};
use serde_json::Value;

use self::bodies::Bodies;
use crate::api::bulk::{GmailPage, gmail_page_of, pct_encode};
use crate::api::client::BaseClient;
use crate::api::constants::GMAIL_API_BASE;

mod bodies;

/// Mails per listing page: the most Gmail allows.
const PAGE: usize = 500;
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

/// Why a read failed. No variant carries text from Google.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ReadError {
    /// No usable sign-in for the named account.
    #[error("the sign-in of this account is missing or was refused")]
    SignIn,
    /// Google says this sign-in may not read mail (403, not a rate limit).
    #[error("Google refused this read: the sign-in may not read mail")]
    Refused,
    /// The message does not exist (404).
    #[error("the mail does not exist any more")]
    Missing,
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

/// One mail as Google holds it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FullMail {
    /// The Gmail message id.
    pub id: String,
    /// Whether Google labels it as sent.
    pub sent: bool,
    /// When it was sent, in Unix milliseconds.
    pub at_ms: i64,
    /// The `Subject` header.
    pub subject: String,
    /// The `From` header.
    pub from: String,
    /// The values of every `To` and `Cc` header, `To` first.
    pub recipients: Vec<String>,
    /// The first plain text body, attached mails left out.
    pub plain: Option<String>,
    /// The first HTML body, attached mails left out.
    pub html: Option<String>,
    /// Whether the mail has a text that could not be read and no other one:
    /// both bodies above are then missing or empty for that reason.
    pub undecoded: bool,
}

/// Reads the sent mail of one account.
///
/// Test: `the_reader_only_gets_and_lists_only_sent_mail`.
pub struct SentMailReader {
    client: BaseClient,
    account: String,
    wait: Wait,
}

impl SentMailReader {
    /// A reader for exactly the profile `account`; there is no default.
    pub fn new(client: BaseClient, account: &str, wait: Wait) -> SentMailReader {
        SentMailReader {
            client,
            account: account.to_string(),
            wait,
        }
    }

    /// The address of the mailbox this sign-in opens, in lower case.
    ///
    /// # Errors
    /// [`ReadError`]; `BadReply` when the profile names no address.
    pub async fn mailbox(&self) -> Result<String, ReadError> {
        let profile = self
            .get(&format!("{GMAIL_API_BASE}/users/me/profile"))
            .await?;
        profile
            .get("emailAddress")
            .and_then(Value::as_str)
            .map(|a| a.trim().to_lowercase())
            .filter(|a| !a.is_empty())
            .ok_or(ReadError::BadReply)
    }

    /// One page of the mails sent from `after` to before `before`.
    ///
    /// What: the query is fixed here, so no caller can list other mail.
    /// Unix seconds, because Gmail reads a plain date in the mailbox's zone.
    ///
    /// # Errors
    /// [`ReadError`]; `BadReply` for an answer that is not surely a page.
    pub async fn list(
        &self,
        after: DateTime<Utc>,
        before: DateTime<Utc>,
        page: Option<&str>,
    ) -> Result<GmailPage, ReadError> {
        // `after:` is exclusive at the second, hence the one second less.
        let query = format!(
            "in:sent after:{} before:{}",
            after.timestamp() - 1,
            before.timestamp()
        );
        let mut url = format!(
            "{GMAIL_API_BASE}/users/me/messages?q={}&maxResults={PAGE}",
            pct_encode(&query)
        );
        if let Some(token) = page {
            url.push_str(&format!("&pageToken={}", pct_encode(token)));
        }
        let reply = self.get(&url).await?;
        page_of(&reply, page.is_none()).ok_or(ReadError::BadReply)
    }

    /// One whole mail.
    ///
    /// # Errors
    /// [`ReadError`]; `BadReply` for an id that is not plain letters and
    /// digits, or an answer for another mail.
    pub async fn message(&self, id: &str) -> Result<FullMail, ReadError> {
        if !is_mail_id(id) {
            return Err(ReadError::BadReply);
        }
        let reply = self
            .get(&format!(
                "{GMAIL_API_BASE}/users/me/messages/{id}?format=full"
            ))
            .await?;
        mail_of(&reply)
            .filter(|m| m.id == id)
            .ok_or(ReadError::BadReply)
    }

    /// GET with the wait on rate limits.
    async fn get(&self, url: &str) -> Result<Value, ReadError> {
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
            let asked = retry_after(reply.headers(), Utc::now());
            let body = tokio::time::timeout(REQUEST_LIMIT, reply.text())
                .await
                .map_err(|_| ReadError::Network)?
                .map_err(|_| ReadError::Network)?;
            match status {
                200..=299 => return serde_json::from_str(&body).map_err(|_| ReadError::BadReply),
                401 => return Err(ReadError::SignIn),
                404 => return Err(ReadError::Missing),
                429 | 500..=599 => {}
                403 if is_rate_reason(&body) => {}
                403 => return Err(ReadError::Refused),
                other => return Err(ReadError::Status(other)),
            }
            let pause = asked.unwrap_or_default().max(step);
            if waited.saturating_add(pause) > self.wait.total {
                return Err(ReadError::Limited(status));
            }
            tokio::time::sleep(pause).await;
            waited += pause;
            step = step.saturating_mul(2).min(MAX_STEP);
        }
    }
}

/// Whether `id` has the form of a Gmail message id.
///
/// Why: the id becomes part of a URL here and of a file name in the tree.
/// Test: `the_reader_only_gets_and_lists_only_sent_mail`.
pub fn is_mail_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// The pause a `Retry-After` header asks for: seconds, or an HTTP date.
fn retry_after(headers: &reqwest::header::HeaderMap, now: DateTime<Utc>) -> Option<Duration> {
    let value = headers.get(reqwest::header::RETRY_AFTER)?.to_str().ok()?;
    if let Ok(seconds) = value.trim().parse::<u64>() {
        return Some(Duration::from_secs(seconds));
    }
    let until = DateTime::parse_from_rfc2822(value.trim()).ok()?;
    // One second more, because the header drops the fraction.
    let left = (until.with_timezone(&Utc) - now).num_seconds() + 1;
    Some(Duration::from_secs(u64::try_from(left).unwrap_or(0)))
}

/// Whether the body of a 403 names a rate limit.
fn is_rate_reason(body: &str) -> bool {
    let Ok(body) = serde_json::from_str::<Value>(body) else {
        return false;
    };
    ["errors", "details"].iter().any(|list| {
        body["error"][*list].as_array().is_some_and(|all| {
            all.iter()
                .filter_map(|e| e["reason"].as_str())
                .any(|r| RATE_REASONS.contains(&r))
        })
    })
}

/// The page in a listing answer; `None` when it is not one.
///
/// Why: a wrong answer read as an empty month would lose its mails without
/// a word.
/// What: a page without mails must have `resultSizeEstimate`. On the `first`
/// page of a listing that must be 0, with no page after it; a later page can
/// be empty while the estimate still counts the mails before it.
/// Test: `an_answer_that_is_no_page_is_refused`,
/// `an_empty_last_page_ends_a_listing`.
fn page_of(reply: &Value, first: bool) -> Option<GmailPage> {
    let next = reply.get("nextPageToken");
    let empty = match reply.get("messages") {
        Some(Value::Array(rows)) if rows.iter().all(|r| r["id"].is_string()) => rows.is_empty(),
        Some(_) => return None,
        None => true,
    };
    let whole = match reply["resultSizeEstimate"].as_u64() {
        _ if !empty => true,
        Some(estimate) => !first || (estimate == 0 && next.is_none()),
        None => false,
    };
    (whole && next.is_none_or(Value::is_string)).then(|| gmail_page_of(reply))
}

/// The mail in a `format=full` answer; `None` without an id or a time.
fn mail_of(reply: &Value) -> Option<FullMail> {
    let id = reply.get("id")?.as_str()?.to_string();
    let at_ms = match reply.get("internalDate")? {
        Value::String(s) => s.parse().ok()?,
        other => other.as_i64()?,
    };
    let sent = reply["labelIds"]
        .as_array()
        .is_some_and(|l| l.iter().any(|v| v == "SENT"));
    let headers = |name: &str| -> Vec<String> {
        reply["payload"]["headers"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default()
            .iter()
            .filter(|h| {
                h["name"]
                    .as_str()
                    .is_some_and(|n| n.eq_ignore_ascii_case(name))
            })
            .filter_map(|h| h["value"].as_str().map(String::from))
            .collect()
    };
    let first = |name: &str| headers(name).into_iter().next().unwrap_or_default();
    let bodies = Bodies::of(&reply["payload"]);
    let mut recipients = headers("To");
    recipients.extend(headers("Cc"));
    Some(FullMail {
        id,
        sent,
        at_ms,
        subject: first("Subject"),
        from: first("From"),
        recipients,
        undecoded: bodies.undecoded(),
        plain: bodies.plain,
        html: bodies.html,
    })
}

#[cfg(test)]
#[path = "sent_mail_tests.rs"]
mod tests;
