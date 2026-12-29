//! `mpm.channels.result.send`: one labeled result DM to the owner, for the
//! proven `ta ask-daemon` only (#13316 S1).
//!
//! Why: a finished `ta` task reports to its owner over Slack, yet `ta` holds
//! no Slack token and the model that wrote the result must not choose who
//! reads it. The daemon holds the bot token, the route policy and the
//! ledger, so it alone posts, to one destination its own policy fixes. This
//! is a Fail-Open Check site: every refusal sends nothing, and no failure
//! arm records `posted`.
//! What: [`result_send`] runs the decision over a [`ResultEnv`], in order:
//! the proven caller; the closed [`ResultSendRequest`] schema (no recipient,
//! channel or audience field exists); key, label and body limits; the final
//! text (fixed [`HEADER`], the key's [`marker`], then label and body with
//! every `&`, `<`, `>` escaped, so no `<@U..>`, `<!channel>`, `<!here>`,
//! `<!subteam^..>` or `<url|text>` span survives) of at most
//! [`MAX_TEXT_BYTES`]; the post-read caller recheck; the locked ledger
//! (any row with other content: `key_conflict`; any `posted` row:
//! `already_posted`; an unresolved attempt: `send_outcome_unknown`, never a
//! blind repost — the DM-history read that resolves it is S2; see
//! `result_ledger::settle`); the one
//! Slack route listing `result` ([`pick_destination`]); the bot ref and
//! token; a synced `pending` row; the post (unfurls off); the outcome row.
//! Each refusal writes one channel audit line and returns a [`ResultError`]
//! whose [`ResultError::code`] is in the closed [`ERROR_CODES`] set.
//!
//! Guarantee: the caller proof (`daemon::services::ta_caller_proof`) shows
//! which program held the connecting pid, at the check and at the recheck.
//! It does not prove that program wrote the request bytes. That gap is
//! accepted (#13316); the destination is fixed and the text neutralised, so
//! a forged request can at most post one labeled DM to the owner.
//! Ledger guarantee (#13316 D80 (a)): a same-user write to the ledger may
//! cause at most a duplicate of the caller's own same-key, same-content
//! result to the same destination; never a redirect, never new content.
//! Truncating or unlinking `results.jsonl` allows one such duplicate on
//! retry; sealing it is a follow-up.
//! Blocking: the daemon runs it on the blocking pool.
//! Test: `result_send_tests.rs`.

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use trusty_channels::policy::{Channel, MessageKind, Route};
use trusty_common::credentials::Secret;
use trusty_common::slack_format::mrkdwn_escape;

use crate::channels::result_ledger::{
    KeyState, LEDGER_VERSION, LedgerRow, LedgerSession, RowState, now, settle,
};
use crate::channels::slack_bot::{Posted, SendFailure};

/// The JSON-RPC method; socket only, no HTTP route (#13316 ruling).
pub const RESULT_SEND_METHOD: &str = "mpm.channels.result.send";

/// The kind every result sends.
pub const RESULT_KIND: MessageKind = MessageKind::Result;

/// The longest key, label and body accepted, in bytes.
pub const MAX_KEY_BYTES: usize = 128;
/// See [`MAX_KEY_BYTES`].
pub const MAX_LABEL_BYTES: usize = 80;
/// See [`MAX_KEY_BYTES`].
pub const MAX_BODY_BYTES: usize = 3500;
/// The longest final text, measured after escaping; never truncated.
pub const MAX_TEXT_BYTES: usize = 4000;

/// The fixed first line of every result post.
pub const HEADER: &str = "Result from ta (sent by the tm daemon)";

/// The audit `to` before the destination is resolved.
const UNRESOLVED_TO: &str = "owner_dm_unresolved";

/// Every `data.error` name this method can return; a closed set.
pub const ERROR_CODES: [&str; 9] = [
    "caller_unproven",
    "invalid_params",
    "key_conflict",
    "policy_refused",
    "no_bot_ref",
    "token_unavailable",
    "ledger_unavailable",
    "send_rejected",
    "send_outcome_unknown",
];

/// One result to send. A closed schema: no recipient, channel or audience.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResultSendRequest {
    /// The caller's idempotency key, `1..=128` bytes, no control character.
    pub key: String,
    /// A one-line label, `1..=80` bytes, no control character.
    pub label: String,
    /// The result text, `1..=3500` bytes.
    pub body: String,
}

/// Whether the result was posted now or by an earlier call with this key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SentState {
    /// Posted by this call.
    Posted,
    /// Posted by an earlier call with the same key and content.
    AlreadyPosted,
}

/// A posted result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResultSent {
    /// The caller's key.
    pub key: String,
    /// `posted` or `already_posted`.
    pub state: SentState,
    /// The route that allowed the send.
    pub route: String,
    /// The DM channel the result was posted in.
    pub channel_id: String,
    /// The message `ts`.
    pub ts: String,
}

/// Why a result was refused or failed; [`Self::code`] names the rule.
///
/// Test: `every_error_code_is_in_the_closed_set`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ResultError {
    /// The caller is not the proven `ta ask-daemon`.
    #[error("caller_unproven: {0}")]
    CallerUnproven(String),
    /// The params break the schema or a limit; `reason` is content-free.
    #[error("invalid_params ({reason}): {detail}")]
    InvalidParams {
        /// `schema`, `key_invalid`, `label_invalid`, `body_invalid` or
        /// `text_too_long`.
        reason: &'static str,
        /// What failed.
        detail: String,
    },
    /// The key was already used for other content; nothing is posted.
    #[error("key_conflict: key {0:?} was used for a different label or body")]
    KeyConflict(String),
    /// The route policy or bot ref refused the send.
    #[error("policy_refused ({0}): the channel policy refused the send")]
    PolicyRefused(String),
    /// No Slack bot ref is configured.
    #[error("no_bot_ref: {0}")]
    NoBotRef(String),
    /// The bot token could not be resolved.
    #[error("token_unavailable: {0}")]
    TokenUnavailable(String),
    /// The ledger could not be read or written; nothing was posted.
    #[error("ledger_unavailable: {0}")]
    LedgerUnavailable(String),
    /// Nothing was posted.
    #[error("send_rejected: the result was not posted ({code})")]
    SendRejected {
        /// Slack's or the transport's content-free code.
        code: String,
        /// Seconds to wait before a retry, for a Slack 429.
        retry_after_s: Option<u64>,
    },
    /// It may have been posted; a retry with the same key never reposts
    /// blind.
    #[error("send_outcome_unknown: the result may have been posted ({0})")]
    SendOutcomeUnknown(String),
}

impl ResultError {
    /// The `data.error` name, one of [`ERROR_CODES`].
    pub fn code(&self) -> &'static str {
        match self {
            Self::CallerUnproven(_) => "caller_unproven",
            Self::InvalidParams { .. } => "invalid_params",
            Self::KeyConflict(_) => "key_conflict",
            Self::PolicyRefused(_) => "policy_refused",
            Self::NoBotRef(_) => "no_bot_ref",
            Self::TokenUnavailable(_) => "token_unavailable",
            Self::LedgerUnavailable(_) => "ledger_unavailable",
            Self::SendRejected { .. } => "send_rejected",
            Self::SendOutcomeUnknown(_) => "send_outcome_unknown",
        }
    }

    /// The HTTP-equivalent status the socket code derives from.
    pub fn status(&self) -> u16 {
        match self {
            Self::CallerUnproven(_) | Self::PolicyRefused(_) => 403,
            Self::InvalidParams { .. } => 400,
            Self::KeyConflict(_) => 409,
            Self::NoBotRef(_) | Self::TokenUnavailable(_) | Self::LedgerUnavailable(_) => 503,
            Self::SendRejected { .. } | Self::SendOutcomeUnknown(_) => 502,
        }
    }

    /// The JSON-RPC `data` member: `error`, `retryable` and the arm's detail.
    ///
    /// What: retryable for the 503 arms, `send_outcome_unknown` and a 429
    /// `send_rejected` (which adds `retry_after_s`); `invalid_params` adds
    /// `reason`; `send_rejected` adds `slack_error`.
    /// Test: `error_data_names_the_rule_and_retry_advice`.
    pub fn data(&self) -> serde_json::Value {
        let retryable = match self {
            Self::NoBotRef(_)
            | Self::TokenUnavailable(_)
            | Self::LedgerUnavailable(_)
            | Self::SendOutcomeUnknown(_) => true,
            Self::SendRejected { retry_after_s, .. } => retry_after_s.is_some(),
            _ => false,
        };
        let mut data = serde_json::json!({ "error": self.code(), "retryable": retryable });
        match self {
            Self::InvalidParams { reason, .. } => data["reason"] = (*reason).into(),
            Self::PolicyRefused(reason) => data["reason"] = reason.as_str().into(),
            Self::SendRejected {
                code,
                retry_after_s,
            } => {
                data["slack_error"] = code.as_str().into();
                if let Some(secs) = retry_after_s {
                    data["retry_after_s"] = (*secs).into();
                }
            }
            _ => {}
        }
        data
    }
}

/// Everything [`result_send`] reads or writes outside itself; each method may
/// block. The daemon's is `DaemonResultEnv` (`daemon::rpc::ta_result`).
pub trait ResultEnv {
    /// Re-prove the caller after the request was read (TOCTOU).
    fn recheck(&self) -> Result<(), String>;
    /// The locked ledger.
    fn ledger(&self) -> Result<Box<dyn LedgerSession + '_>, String>;
    /// The one route this daemon's policy fixes for results, checked by the
    /// policy snapshot's egress rule; `Err` is a content-free reason code.
    fn destination(&self) -> Result<Route, String>;
    /// The host ceiling's Slack `bot_ref`.
    fn bot_ref(&self) -> Result<String, String>;
    /// The token `bot_ref` names.
    fn bot_token(&self, bot_ref: &str) -> Result<Secret<String>, String>;
    /// Post `text` to `recipient` with unfurls off.
    fn post(
        &self,
        token: &Secret<String>,
        recipient: &str,
        text: &str,
    ) -> Result<Posted, SendFailure>;
    /// Write one channel audit line: a result send to `to` stopped by `reason`.
    fn audit(&self, to: &str, reason: &'static str) -> Result<(), String>;
}

/// Send one result for `caller` (the proven caller's role, or why none was
/// proven), from the raw JSON-RPC `params`.
///
/// What: the steps in the module doc, in order; the first refusal is
/// audited once (an audit write failure is logged; the refusal stands) and
/// returned. Nothing is posted on any `Err` arm before the post, and no
/// `Err` arm appends a `posted` row.
/// Test: `a_result_with_a_recipient_field_is_refused`,
/// `a_retry_with_the_same_key_posts_once`,
/// `an_unproven_caller_is_refused_with_one_audit_line_and_nothing_sent`,
/// `a_failed_recheck_sends_nothing`, `the_same_key_with_other_content_is_a_key_conflict`,
/// `a_pending_or_unknown_key_is_not_reposted`, `every_pre_post_failure_sends_nothing`,
/// `a_rejected_post_records_rejected_and_a_retry_posts`,
/// `an_unknown_post_records_unknown_and_never_posted`,
/// `a_failed_pending_write_sends_nothing`, `an_overlong_final_text_is_refused_untruncated`,
/// `a_planted_row_can_only_suppress_a_post`,
/// `a_failed_rejected_write_keeps_the_key_unresolved`,
/// `an_audit_write_failure_still_refuses_and_sends_nothing`,
/// `a_held_ledger_lock_refuses_and_sends_nothing`,
/// `two_concurrent_sends_of_one_key_post_once`.
pub fn result_send(
    env: &dyn ResultEnv,
    caller: Result<String, String>,
    params: serde_json::Value,
) -> Result<ResultSent, ResultError> {
    let mut to = UNRESOLVED_TO.to_owned();
    let outcome = run(env, caller, params, &mut to);
    if let Err(error) = &outcome
        && let Err(why) = env.audit(&to, error.code())
    {
        tracing::error!(%why, code = error.code(), "result_send: audit line not written");
    }
    outcome
}

/// The steps of [`result_send`]; `to` tracks the audit recipient.
fn run(
    env: &dyn ResultEnv,
    caller: Result<String, String>,
    params: serde_json::Value,
    to: &mut String,
) -> Result<ResultSent, ResultError> {
    let caller = caller.map_err(ResultError::CallerUnproven)?;
    // #13316: decoded here, so a refused field is a named `invalid_params`.
    let req: ResultSendRequest =
        serde_json::from_value(params).map_err(|e| invalid("schema", e))?;
    validate(&req)?;
    let marker = marker(&req.key);
    let text = result_text(&marker, &req.label, &req.body);
    if text.len() > MAX_TEXT_BYTES {
        return Err(invalid(
            "text_too_long",
            format!("{} bytes after escaping, over {MAX_TEXT_BYTES}", text.len()),
        ));
    }
    env.recheck().map_err(ResultError::CallerUnproven)?;
    let mut ledger = env.ledger().map_err(ResultError::LedgerUnavailable)?;
    let hash = content_hash(&req.label, &req.body);
    let history = ledger.history(&caller, &req.key);
    // #13316: any row naming other content refuses the key, never reposts.
    if history.iter().any(|r| r.hash != hash) {
        return Err(ResultError::KeyConflict(req.key.clone()));
    }
    // #13316 critic D7z: a `posted` row is final whatever follows it.
    match settle(&history) {
        KeyState::Posted(row) => return Ok(already_posted(&req.key, *row)),
        // #13316 Q6: only a DM-history read may resolve this (S2).
        KeyState::Unresolved => {
            return Err(ResultError::SendOutcomeUnknown(format!(
                "key {:?} has an unresolved earlier send; it is not reposted",
                req.key
            )));
        }
        KeyState::Fresh | KeyState::Reopened => {}
    }
    let route = env.destination().map_err(ResultError::PolicyRefused)?;
    route.recipient().clone_into(to);
    let bot_ref = env.bot_ref().map_err(ResultError::NoBotRef)?;
    crate::channels::slack_bot::check_bot_ref(&bot_ref)
        .map_err(|_| ResultError::PolicyRefused("user_token_refused".to_owned()))?;
    let token = env
        .bot_token(&bot_ref)
        .map_err(ResultError::TokenUnavailable)?;
    let row = |state, code: Option<String>, posted: Option<&Posted>| LedgerRow {
        v: LEDGER_VERSION,
        caller: caller.clone(),
        key: req.key.clone(),
        hash: hash.clone(),
        marker: marker.clone(),
        state,
        route: Some(route.name().to_owned()),
        channel: posted.map(|p| p.channel.clone()),
        ts: posted.map(|p| p.ts.clone()),
        code,
        at: now(),
    };
    // #13316: synced before the post, so a crash can never read as unsent.
    ledger
        .append(&row(RowState::Pending, None, None))
        .map_err(ResultError::LedgerUnavailable)?;
    let mut record = |r: LedgerRow| {
        if let Err(why) = ledger.append(&r) {
            // The `pending` row stands; a retry answers send_outcome_unknown.
            tracing::error!(%why, state = ?r.state, "result_send: ledger row not written");
        }
    };
    match env.post(&token, route.recipient(), &text) {
        Ok(posted) => {
            record(row(RowState::Posted, None, Some(&posted)));
            Ok(ResultSent {
                key: req.key.clone(),
                state: SentState::Posted,
                route: route.name().to_owned(),
                channel_id: posted.channel,
                ts: posted.ts,
            })
        }
        Err(SendFailure::Rejected(code)) => {
            record(row(RowState::Rejected, Some(code.clone()), None));
            Err(ResultError::SendRejected {
                code,
                retry_after_s: None,
            })
        }
        Err(SendFailure::RateLimited { retry_after_s }) => {
            let code = "rate_limited".to_owned();
            record(row(RowState::Rejected, Some(code.clone()), None));
            Err(ResultError::SendRejected {
                code,
                retry_after_s: Some(retry_after_s),
            })
        }
        Err(SendFailure::Unknown(why) | SendFailure::Unrecorded(why)) => {
            record(row(RowState::Unknown, Some(why.clone()), None));
            Err(ResultError::SendOutcomeUnknown(why))
        }
    }
}

/// The answer for a key whose `posted` row is `row`.
fn already_posted(key: &str, row: LedgerRow) -> ResultSent {
    ResultSent {
        key: key.to_owned(),
        state: SentState::AlreadyPosted,
        route: row.route.unwrap_or_default(),
        channel_id: row.channel.unwrap_or_default(),
        ts: row.ts.unwrap_or_default(),
    }
}

/// `Ok` when key, label and body are within their limits.
fn validate(req: &ResultSendRequest) -> Result<(), ResultError> {
    let one_line = |s: &str, max: usize| {
        !s.trim().is_empty() && s.len() <= max && !s.chars().any(char::is_control)
    };
    if !one_line(&req.key, MAX_KEY_BYTES) {
        return Err(invalid(
            "key_invalid",
            format!("the key must be 1..={MAX_KEY_BYTES} bytes, no control character"),
        ));
    }
    if !one_line(&req.label, MAX_LABEL_BYTES) {
        return Err(invalid(
            "label_invalid",
            format!("the label must be 1..={MAX_LABEL_BYTES} bytes, one line"),
        ));
    }
    if req.body.trim().is_empty() || req.body.len() > MAX_BODY_BYTES {
        return Err(invalid(
            "body_invalid",
            format!("the body must be 1..={MAX_BODY_BYTES} bytes"),
        ));
    }
    Ok(())
}

/// An `InvalidParams` with `reason`.
fn invalid(reason: &'static str, detail: impl ToString) -> ResultError {
    ResultError::InvalidParams {
        reason,
        detail: detail.to_string(),
    }
}

/// The text marker a history read finds: `[R-<first 12 hex of sha256(key)>]`.
///
/// Test: `the_marker_is_a_hash_prefix_not_the_key`.
pub fn marker(key: &str) -> String {
    let hex = hex_sha256(key.as_bytes());
    format!("[R-{}]", &hex[..12])
}

/// The posted text: [`HEADER`] and the marker, then the escaped label and
/// body.
///
/// Test: `mentions_and_links_are_neutralised`.
pub fn result_text(marker: &str, label: &str, body: &str) -> String {
    format!(
        "{HEADER} {marker}\n{}\n\n{}",
        mrkdwn_escape(label),
        mrkdwn_escape(body)
    )
}

/// The ledger's content hash: sha256 of `label`, a newline, then `body`.
pub fn content_hash(label: &str, body: &str) -> String {
    hex_sha256(format!("{label}\n{body}").as_bytes())
}

/// Lowercase hex sha256.
fn hex_sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// The one Slack route that lists `result`.
///
/// Why: the destination is the owner's policy, never a request field.
/// What: `Ok` for exactly one Slack route listing [`RESULT_KIND`];
/// `no_result_route` for none, `ambiguous_result_route` for more.
/// Test: `the_destination_is_the_one_result_route`.
pub fn pick_destination(routes: &[Route]) -> Result<Route, String> {
    let mut found = routes
        .iter()
        .filter(|r| r.channel() == Channel::Slack && r.allows(RESULT_KIND));
    match (found.next(), found.next()) {
        (Some(route), None) => Ok(route.clone()),
        (None, _) => Err("no_result_route".to_owned()),
        (Some(_), Some(_)) => Err("ambiguous_result_route".to_owned()),
    }
}

#[cfg(test)]
#[path = "result_send_tests.rs"]
mod tests;
