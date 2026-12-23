//! The channel router: a Slack DM to an assistant instance (#13417 S1).
//!
//! Why: one channels service. The daemon's Socket Mode source already
//! claims and acks every DM; a DM that is not an owner's answer to a
//! question now goes to the bound assistant's running ask daemon, and its
//! answer comes back through the daemon's Slack bot, so no per-channel
//! launchd unit is needed. This is a Fail-Open Check site: every arm returns
//! an outcome code, which the Socket Mode loop settles on the event's claim,
//! so a failed ask or post is recorded and never retried.
//! What: [`dispatch`] is the Socket Mode effect. In order: routing off (no
//! `channel_router`, `enabled: false`, no `dm` binding, or the config
//! unreadable) takes the owner path; a DM in a question's conversation, or
//! one whose question table cannot be read, takes the owner path
//! (`inbound_op`, unchanged); a sender not on the binding's `allow_users`
//! is dropped with one log line and no reply; else one ask on the bound
//! instance's socket and one reply in the DM's thread. A failed ask posts
//! exactly one error reply. Channel bindings parse but route nothing yet:
//! the source carries DMs only.
//! Not yet for default-on: the ask runs inline in the effect, bounded by
//! `ask_client::ASK_TIMEOUT` (45 s), so it delays the owner answers queued
//! behind it; moving it off the effect is a follow-up to #13417.
//! Test: `router_tests.rs`.

pub mod ask_client;
pub mod config;

use crate::channels::inbound::InboundEvent;
use crate::channels::question_table::Conversation;

use ask_client::AskFailure;
use config::RouterConfig;

/// The answer was posted.
pub const ROUTED_ANSWERED: &str = "routed_answered";
/// The answer came back but its post failed.
pub const ROUTED_REPLY_FAILED: &str = "routed_reply_failed";
/// The ask failed; the one error reply was posted.
pub const ROUTED_ASK_FAILED: &str = "routed_ask_failed";
/// The ask failed and the error reply failed too.
pub const ROUTED_ASK_AND_REPLY_FAILED: &str = "routed_ask_and_reply_failed";
/// The sender is not on the binding's allowlist; nothing was sent.
pub const ROUTER_SENDER_REFUSED: &str = "router_sender_refused";

/// The one reply a DM gets when its ask failed.
pub const ASK_FAILED_TEXT: &str =
    "The assistant is not available right now, so this message was not answered.";

/// The most answer characters one reply carries (#13417).
///
/// Why: Slack refuses a `chat.postMessage` text over about 40 000
/// characters (`msg_too_long`), and the ask daemon may return up to 1 MiB;
/// a refused post would leave the sender with no reply at all.
pub const MAX_REPLY_CHARS: usize = 39_000;

/// What a cut answer ends with.
pub const TRUNCATED_MARKER: &str = "\n\n[answer truncated]";

/// `answer`, or its first [`MAX_REPLY_CHARS`] characters and
/// [`TRUNCATED_MARKER`] when it is longer; never splits a character.
///
/// Test: `over_long_answer_is_cut_to_one_slack_safe_reply`.
pub fn slack_safe(answer: &str) -> std::borrow::Cow<'_, str> {
    match answer.char_indices().nth(MAX_REPLY_CHARS) {
        None => std::borrow::Cow::Borrowed(answer),
        Some((cut, _)) => std::borrow::Cow::Owned(format!("{}{TRUNCATED_MARKER}", &answer[..cut])),
    }
}

/// What [`dispatch`] reads and does outside itself.
///
/// Why: each arm is a Fail-Open Check arm a test must force.
/// What: the daemon's is `DaemonRouterEnv`
/// (`daemon::managed_routes::channel_router`).
#[async_trait::async_trait]
pub trait RouterEnv: Send + Sync {
    /// The `channel_router` section; `Err` when it cannot be read.
    async fn config(&self) -> Result<Option<RouterConfig>, String>;
    /// Whether a question was posted in `conversation`; `None` when the
    /// question table cannot be read.
    async fn binds_question(&self, conversation: &Conversation) -> Option<bool>;
    /// The owner-answer path (`inbound_op`); its outcome code.
    async fn owner(&self, ev: InboundEvent) -> String;
    /// One ask on `instance`'s running ask daemon.
    async fn ask(&self, instance: &str, question: &str) -> Result<String, AskFailure>;
    /// Post `text` in `conversation` (its thread, or top level when none).
    async fn reply(&self, conversation: &Conversation, text: &str) -> Result<(), String>;
}

/// Route one DM; its outcome code for the event's claim.
///
/// Why/What: see the module doc.
/// Test: `routed_dm_reply_is_posted_to_its_thread`,
/// `unlisted_sender_is_dropped_with_no_reply`,
/// `owner_question_answer_path_is_unchanged`,
/// `router_absent_or_disabled_routes_nothing`,
/// `channel_messages_and_channel_bindings_route_nothing`,
/// `ask_socket_down_posts_exactly_one_error_reply`,
/// `over_long_answer_is_cut_to_one_slack_safe_reply`,
/// `failed_error_reply_still_settles_the_claim_once`.
pub async fn dispatch(env: &dyn RouterEnv, ev: InboundEvent) -> String {
    // #13417: routing off is today's path, before any table read.
    let binding = match env.config().await {
        Ok(config) => config.and_then(|c| c.dm_binding().cloned()),
        Err(why) => {
            tracing::warn!(%why, "channel router: config not read; owner path");
            None
        }
    };
    let Some(binding) = binding else {
        return env.owner(ev).await;
    };
    // #13417: an owner's answer stays on `inbound_op`; an unreadable table
    // takes the old path too.
    match env.binds_question(&ev.conversation).await {
        Some(false) => {}
        Some(true) => return env.owner(ev).await,
        None => {
            tracing::warn!("channel router: question table not read; owner path");
            return env.owner(ev).await;
        }
    }
    // #13417: the allowlist before any routing; a refusal sends nothing.
    if !binding.allows(&ev.sender) {
        tracing::info!(
            sender = %ev.sender,
            "channel router: sender not on the allowlist; dropped, no reply"
        );
        return ROUTER_SENDER_REFUSED.to_owned();
    }
    routed(env, &binding.instance, &ev).await.to_owned()
}

/// One ask and one reply; the outcome code.
async fn routed(env: &dyn RouterEnv, instance: &str, ev: &InboundEvent) -> &'static str {
    let failure = match env.ask(instance, &ev.text).await {
        Ok(answer) => {
            // #13417: one Slack-safe reply, cut rather than refused.
            return match env.reply(&ev.conversation, &slack_safe(&answer)).await {
                Ok(()) => ROUTED_ANSWERED,
                Err(why) => {
                    tracing::error!(%why, instance, "channel router: answer not posted");
                    ROUTED_REPLY_FAILED
                }
            };
        }
        Err(failure) => failure,
    };
    // #13417: exactly one error reply; no retry of the ask or the post.
    tracing::warn!(
        code = failure.code(),
        instance,
        "channel router: ask failed; one error reply"
    );
    match env.reply(&ev.conversation, ASK_FAILED_TEXT).await {
        Ok(()) => ROUTED_ASK_FAILED,
        Err(why) => {
            tracing::error!(%why, instance, "channel router: error reply not posted");
            ROUTED_ASK_AND_REPLY_FAILED
        }
    }
}

#[cfg(test)]
#[path = "router_tests.rs"]
pub(crate) mod tests;
