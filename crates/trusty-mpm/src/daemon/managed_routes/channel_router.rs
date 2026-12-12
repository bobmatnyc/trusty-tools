//! The daemon side of the channel router (#13417 S1).
//!
//! Why: `channels::router::dispatch` is the Socket Mode effect; this file
//! gives it the daemon's config file, question table, `inbound_op`, the
//! assistants' ask sockets and the daemon's Slack bot. No HTTP route, no
//! process and no launchd job is added.
//! What: [`DaemonRouterEnv`] reads `channel_router` and the question table
//! on the blocking pool, runs `inbound_op` for the owner path, asks through
//! `router::ask_client` (never starting a daemon), and posts the reply with
//! the token the host's `bot_ref` names (`slack_bot::resolve_bot_token`).
//! Test: `router_tests.rs` (the dispatch arms over a fake env);
//! `daemon_router_env_reads_channel_router_beside_channels`,
//! `daemon_router_env_routes_a_dm_and_posts_with_the_bot_ref_token`,
//! `daemon_router_env_without_channel_router_takes_the_owner_path`,
//! `routed_reply_bot_token_comes_from_bot_ref_without_keychain` (#13417 S2).

use std::path::PathBuf;
use std::sync::Arc;

use trusty_common::credentials::Secret;

use super::inbound::inbound_op;
use super::socket_mode::outcome_code;
use crate::channels::inbound::InboundEvent;
use crate::channels::question_table::Conversation;
use crate::channels::router::RouterEnv;
use crate::channels::router::ask_client::{self, ASK_TIMEOUT, AskFailure};
use crate::channels::router::config::{RouterConfig, load_router};
use crate::channels::slack_bot::{self, SlackBot};
use crate::daemon::state::DaemonState;

/// How the reply's bot token is resolved from a `bot_ref`.
pub type TokenDoor = fn(&str) -> Result<Secret<String>, String>;

/// The daemon's [`RouterEnv`].
pub struct DaemonRouterEnv {
    state: Arc<DaemonState>,
    /// The trusty-agents data directory holding the ask sockets.
    ask_dir: Result<PathBuf, String>,
    bot: SlackBot,
    token: TokenDoor,
}

impl DaemonRouterEnv {
    /// The production env: `ta`'s data directory, Slack, and the host's
    /// `bot_ref` through the daemon's credential door.
    pub fn new(state: Arc<DaemonState>) -> Self {
        Self {
            state,
            ask_dir: ask_client::agents_data_dir(),
            bot: SlackBot::production(),
            token: slack_bot::resolve_bot_token,
        }
    }

    /// An env with its ask directory, Slack base and token door given.
    pub fn with_parts(
        state: Arc<DaemonState>,
        ask_dir: PathBuf,
        bot: SlackBot,
        token: TokenDoor,
    ) -> Self {
        Self {
            state,
            ask_dir: Ok(ask_dir),
            bot,
            token,
        }
    }
}

#[async_trait::async_trait]
impl RouterEnv for DaemonRouterEnv {
    async fn config(&self) -> Result<Option<RouterConfig>, String> {
        let home = self.state.user_home();
        tokio::task::spawn_blocking(move || load_router(home.as_deref()))
            .await
            .map_err(|e| format!("the router config task did not finish: {e}"))?
    }

    async fn binds_question(&self, conversation: &Conversation) -> Option<bool> {
        let (state, conversation) = (Arc::clone(&self.state), conversation.clone());
        tokio::task::spawn_blocking(move || {
            state.question_table().ok()?.has_conversation(&conversation)
        })
        .await
        .ok()
        .flatten()
    }

    async fn owner(&self, ev: InboundEvent) -> String {
        outcome_code(&inbound_op(&self.state, ev).await).to_owned()
    }

    async fn ask(&self, instance: &str, question: &str) -> Result<String, AskFailure> {
        let dir = self.ask_dir.as_ref().map_err(|why| {
            tracing::warn!(%why, "channel router: no ask socket directory");
            AskFailure::Unreachable
        })?;
        let socket = ask_client::socket_path_in(dir, instance);
        ask_client::ask_socket(&socket, question, ASK_TIMEOUT).await
    }

    async fn reply(&self, conversation: &Conversation, text: &str) -> Result<(), String> {
        let home = self.state.user_home();
        let (bot, token) = (self.bot.clone(), self.token);
        let (channel, thread) = (
            conversation.dm_channel_id.clone(),
            conversation.thread_ts.clone(),
        );
        let text = text.to_owned();
        tokio::task::spawn_blocking(move || {
            // #13417 S2: the token the host's `bot_ref` names, nothing else.
            let bot_ref = slack_bot::bot_ref(home.as_deref())?;
            let token = token(&bot_ref)?;
            bot.post_reply(&token, &channel, &thread, &text)
                .map(drop)
                .map_err(|e| format!("chat.postMessage: {e:?}"))
        })
        .await
        .map_err(|e| format!("the reply task did not finish: {e}"))?
    }
}

#[cfg(test)]
#[path = "channel_router_tests.rs"]
mod tests;
