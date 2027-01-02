//! The mail look of a check: which messages are new since the last one that
//! was reported (#12800).
//!
//! Why: plain code decides whether there is anything to tell the model, so a
//! quiet mailbox costs no model call. It must miss no message, repeat none
//! that was reported, and leave the mailbox as it is.
//! What: [`MailSource`] has a search and a get and nothing else, so no code
//! here can mark, label, move or send. [`look`] searches the check's labels
//! from [`Position::after`], drops the ids already reported, and reads
//! sender, subject and snippet of the rest, oldest first, until it has
//! [`MAX_ITEMS`] direct messages or has read [`MAX_READS`].
//!
//! Which mail is reported: direct mail only, by the owner's ruling of
//! 2026-12-06 ([`classify_selected`]). A list or promotional message is
//! counted, passed over with the position, and never reaches the model. A
//! message that rule cannot judge is reported, so nothing is lost silently.
//!
//! What "new" means: received at or after the position and not yet reported.
//! The first position is the plan's creation, so an old mailbox is never
//! reported. After a complete look the position is [`OVERLAP`] before the
//! newest message read, with the ids already reported in that hour, so a
//! message the search index shows late is still found. It follows the
//! mailbox's times, not this host's clock: a clock that ran ahead for one look
//! would else hide the mail that arrives until it is corrected. After a resume, mail older than
//! [`RESUME_LOOKBACK`] before the resume is left out.
//! Test: `super::tests::check_mail_tests`.

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};
use serde_json::Value;
use trusty_gworkspace::api::constants::GMAIL_API_BASE;

use super::check::{CheckNote, CheckSpec, Position};
use crate::ask::gw_backend::{
    BackendError, accepted, encode_component, require_account, user_client,
};
use crate::channels::mail_poll::classify::{SkipReason, Verdict, classify_selected};

/// Most direct messages one turn carries; the rest come at the next slot.
pub const MAX_ITEMS: usize = 20;

/// Most messages one look reads, left-out ones included.
///
/// Why: a look that ran out of time would start from the same newsletters
/// again at every slot. This many reads fit well inside the look limit, and
/// what they passed over is recorded, so the next look goes on behind them.
pub const MAX_READS: usize = 200;

/// Messages read at the same time.
const READS_AT_ONCE: usize = 20;

/// How far the position stays behind the newest message read.
pub const OVERLAP: TimeDelta = TimeDelta::hours(1);

/// How far before a resume the first look reaches.
pub const RESUME_LOOKBACK: TimeDelta = TimeDelta::hours(24);

/// Most search pages one look reads; a longer listing fails the look.
const MAX_PAGES: usize = 10;

/// Message ids asked for per search page, Gmail's largest page.
const PAGE_SIZE: usize = 500;

/// Why a listing past [`MAX_PAGES`] fails, and what ends it.
pub const TOO_MANY: &str = "too much new mail to list; pause and resume the check to \
     start again from the last 24 hours";

/// One page of a search: message ids and the next page's token.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MailPage {
    pub ids: Vec<String>,
    pub next: Option<String>,
}

/// One message as far as a check reads it; no body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailItem {
    pub id: String,
    pub received_at: DateTime<Utc>,
    pub from: String,
    pub subject: String,
    pub snippet: String,
    /// Not direct mail: counted, never reported.
    pub left_out: bool,
}

/// A mailbox a check can search and read. It has no other operation, and its
/// errors are fixed texts, so none can carry mail into a log.
#[async_trait]
pub trait MailSource: Send + Sync {
    /// One page of the ids matching `query` in `account`'s mailbox.
    async fn search(
        &self,
        account: &str,
        query: &str,
        page: Option<&str>,
    ) -> Result<MailPage, BackendError>;

    /// Sender, subject, snippet and time of message `id`.
    async fn get(&self, account: &str, id: &str) -> Result<MailItem, BackendError>;
}

/// What one look found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Look {
    /// The new direct messages, oldest first, at most [`MAX_ITEMS`].
    pub items: Vec<MailItem>,
    /// What to record once these items are reported.
    pub note: CheckNote,
}

/// Where the next look starts: `held`, or later after a resume.
/// Test: `super::tests::check_mail_tests::a_resume_looks_back_one_day_at_most`.
pub(super) fn start_of(held: &Position, resumed_at: Option<DateTime<Utc>>) -> Position {
    let floor = resumed_at.map(|at| at - RESUME_LOOKBACK);
    Position {
        after: floor.map_or(held.after, |floor| floor.max(held.after)),
        seen: held.seen.clone(),
    }
}

/// The search text: any of the check's labels outside spam and trash,
/// received since `after`.
///
/// What: one second early, because the search's own bound is not documented
/// as inclusive; [`look`] drops what was received before the position.
pub(super) fn query(spec: &CheckSpec, after: DateTime<Utc>) -> String {
    let labels: Vec<String> = spec
        .selection
        .iter()
        .map(|label| format!("label:{label}"))
        .collect();
    format!(
        "{{{}}} -in:spam -in:trash after:{}",
        labels.join(" "),
        after.timestamp() - 1
    )
}

/// Look for mail that is new since `from`, at `now`.
///
/// What: see the module doc. Any failed call fails the whole look, so a
/// message is never passed over because it could not be read; only a message
/// that no longer exists (HTTP 404) is counted as seen.
/// Test: `super::tests::check_mail_tests` — the whole module.
pub async fn look(
    mail: &dyn MailSource,
    spec: &CheckSpec,
    from: &Position,
    now: DateTime<Utc>,
) -> Result<Look, String> {
    let query = query(spec, from.after);
    let mut found: Vec<String> = Vec::new();
    let mut page: Option<String> = None;
    let mut pages = 0;
    loop {
        if pages == MAX_PAGES {
            return Err(TOO_MANY.to_string());
        }
        let got = mail
            .search(&spec.account, &query, page.as_deref())
            .await
            .map_err(|e| e.to_string())?;
        pages += 1;
        for id in got.ids {
            if !found.contains(&id) {
                found.push(id);
            }
        }
        page = got.next;
        if page.is_none() {
            break;
        }
    }
    // The search lists the newest first; report the oldest first.
    let new: Vec<String> = found
        .iter()
        .rev()
        .filter(|id| !from.seen.contains(id))
        .cloned()
        .collect();
    let mut items = Vec::new();
    let mut left_out: u32 = 0;
    let mut newest: Option<DateTime<Utc>> = None;
    // How many of `new`, from the oldest, this look is done with.
    let mut passed = 0;
    for chunk in new[..new.len().min(MAX_READS)].chunks(READS_AT_ONCE) {
        if items.len() == MAX_ITEMS {
            break;
        }
        let mut reads = Vec::new();
        for id in chunk {
            reads.push(mail.get(&spec.account, id));
        }
        for read in futures::future::join_all(reads).await {
            if items.len() == MAX_ITEMS {
                break;
            }
            if let Ok(item) = &read {
                newest = newest.max(Some(item.received_at));
            }
            match read {
                // `after` was asked one second early.
                Ok(item) if item.received_at.timestamp() < from.after.timestamp() => {}
                Ok(item) if item.left_out => left_out += 1,
                Ok(item) => items.push(item),
                Err(BackendError::Rejected(404)) => {}
                Err(e) => return Err(e.to_string()),
            }
            passed += 1;
        }
    }
    items.sort_by_key(|item| item.received_at);
    let complete = passed == new.len();
    let position = match complete {
        true => Position {
            // Nothing read: nothing says how far the mailbox has come.
            after: newest.map_or(from.after, |at| from.after.max(at.min(now) - OVERLAP)),
            seen: found,
        },
        // More waits: the start stays, and what this look passed is seen.
        false => Position {
            after: from.after,
            seen: from.seen.iter().chain(&new[..passed]).cloned().collect(),
        },
    };
    Ok(Look {
        note: CheckNote {
            items: u32::try_from(items.len()).unwrap_or(u32::MAX),
            left_out,
            position,
            slack: None,
            gap: None,
        },
        items,
    })
}

/// Gmail over the connector's token store. GET requests only.
///
/// Why: it calls the API client directly because the gworkspace service tools
/// also hold sends and label changes, which a check must not reach.
/// Test: `super::tests::check_mail_tests::a_message_is_read_without_its_body`
/// for the parsing; the requests need a live mailbox.
pub struct LiveMail;

impl LiveMail {
    /// GET `path_and_query` under the mailbox of `account`.
    async fn get_json(account: &str, path_and_query: &str) -> Result<Value, BackendError> {
        let account = require_account(account)?;
        let url = format!("{GMAIL_API_BASE}/users/me/{path_and_query}");
        let value = user_client()?
            .get(&url, Some(account))
            .await
            // The client's error can hold a response body; it is dropped.
            .map_err(|_| BackendError::Request)?;
        accepted(value)
    }
}

#[async_trait]
impl MailSource for LiveMail {
    async fn search(
        &self,
        account: &str,
        query: &str,
        page: Option<&str>,
    ) -> Result<MailPage, BackendError> {
        let mut path = format!(
            "messages?maxResults={PAGE_SIZE}&q={}",
            encode_component(query)
        );
        if let Some(token) = page {
            path.push_str(&format!("&pageToken={}", encode_component(token)));
        }
        page_of(&Self::get_json(account, &path).await?)
    }

    async fn get(&self, account: &str, id: &str) -> Result<MailItem, BackendError> {
        item_of(&Self::get_json(account, &item_path(id)).await?)
    }
}

/// The GET path of message `id`: labels, snippet and the headers a check
/// shows or `classify` reads; no body.
/// Test: `super::tests::check_mail_tests::a_message_is_asked_with_the_headers_the_ruling_reads`.
pub(super) fn item_path(id: &str) -> String {
    let mut path = format!("messages/{}?format=metadata", encode_component(id));
    for header in [
        "From",
        "Subject",
        "List-Unsubscribe",
        "List-Id",
        "Precedence",
    ] {
        path.push_str("&metadataHeaders=");
        path.push_str(header);
    }
    path
}

/// The ids and next token of a `messages.list` response; a list without
/// `messages` is an empty one, any other shape is refused.
/// Test: `super::tests::check_mail_tests::an_unexpected_answer_is_an_error_never_no_mail`.
pub(super) fn page_of(value: &Value) -> Result<MailPage, BackendError> {
    let object = value.as_object().ok_or(BackendError::Unexpected)?;
    let ids = match object.get("messages") {
        // Gmail leaves `messages` out only when nothing matches, and then
        // still sends its size estimate.
        None if object.contains_key("resultSizeEstimate") => Vec::new(),
        None => return Err(BackendError::Unexpected),
        Some(list) => list
            .as_array()
            .ok_or(BackendError::Unexpected)?
            .iter()
            .map(|m| m.get("id").and_then(Value::as_str).map(str::to_string))
            .collect::<Option<Vec<String>>>()
            .ok_or(BackendError::Unexpected)?,
    };
    let next = object
        .get("nextPageToken")
        .and_then(Value::as_str)
        .map(str::to_string);
    Ok(MailPage { ids, next })
}

/// The item of a `messages.get` response in `metadata` format.
/// Test: `super::tests::check_mail_tests::a_message_is_read_without_its_body`,
/// `super::tests::check_mail_tests::the_classifier_decides_which_mail_is_left_out`.
pub(super) fn item_of(value: &Value) -> Result<MailItem, BackendError> {
    let text = |key: &str| value.get(key).and_then(Value::as_str);
    let header = |name: &str| {
        value
            .pointer("/payload/headers")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .find(|h| {
                h.get("name")
                    .and_then(Value::as_str)
                    .is_some_and(|n| n.eq_ignore_ascii_case(name))
            })
            .and_then(|h| h.get("value"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let received_at = text("internalDate")
        .and_then(|ms| ms.parse::<i64>().ok())
        .and_then(DateTime::from_timestamp_millis)
        .ok_or(BackendError::Unexpected)?;
    Ok(MailItem {
        id: text("id").ok_or(BackendError::Unexpected)?.to_string(),
        received_at,
        from: header("From"),
        subject: header("Subject"),
        snippet: text("snippet").unwrap_or_default().to_string(),
        // Fail towards the owner: mail the rule cannot judge is reported.
        left_out: !matches!(
            classify_selected(value),
            Verdict::Direct | Verdict::Skipped(SkipReason::Malformed)
        ),
    })
}
