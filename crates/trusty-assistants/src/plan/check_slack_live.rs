//! The real Slack connection of a check: the assistant's own `slack-mcp`
//! (#12800).
//!
//! Why: the check reads as the connection its assistant already has. It never
//! resolves a token itself; the server does.
//! What: [`connect`] starts the server the home's settings name
//! ([`super::check_slack_home::server`]) with the two flags a check needs,
//! once per look. The flags are added here only, because in the shared entry
//! they would change the chat. The server dies with the returned value.
//! Test: `tests::the_flags_go_to_the_started_server_only`; the calls need a
//! live connection, and their parsing is tested in
//! `super::tests::check_slack_tests`.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;
use tokio::sync::Mutex;
use trusty_code::mcp::spawn::{HANDSHAKE_TIMEOUT, connect_within};
use trusty_common::stdio_mcp_client::StdioMcpClient;
use trusty_mcp::config::{McpServerConfig, McpTransport};

use super::check_slack::{Fault, SlackSource, answer_of, history_call, list_call};
use super::check_slack_home::server;
use crate::assistants::AssistantHome;

/// What only a check asks of `slack-mcp`: the fields that tell own, service
/// and thread messages apart, and a rate limit told at once.
const FLAGS: [&str; 2] = ["--read-details", "--no-rate-limit-retry"];

/// Start the Slack server of `home`; the reason of a failure quotes nothing.
pub(super) async fn connect(home: &AssistantHome) -> Result<Box<dyn SlackSource>, String> {
    let entry = with_flags(server(home)?);
    let connected = connect_within(&entry, HANDSHAKE_TIMEOUT)
        .await
        .map_err(|_| "the Slack server could not be started".to_string())?;
    Ok(Box::new(LiveSlack(connected.client)))
}

/// `entry` with [`FLAGS`] after its own arguments; a remote entry is left as
/// it is and refused by `connect_within`.
fn with_flags(mut entry: McpServerConfig) -> McpServerConfig {
    if let McpTransport::Stdio { args, .. } = &mut entry.transport {
        for flag in FLAGS {
            if !args.iter().any(|arg| arg == flag) {
                args.push(flag.to_string());
            }
        }
    }
    entry
}

/// The running server of one look.
struct LiveSlack(Arc<Mutex<StdioMcpClient>>);

impl LiveSlack {
    async fn call(&self, (tool, args): (&'static str, Value)) -> Result<Value, Fault> {
        let reply = self.0.lock().await.call_tool(tool, args).await;
        answer_of(reply.map_err(|e| e.to_string()))
    }
}

#[async_trait]
impl SlackSource for LiveSlack {
    async fn list(&self, cursor: Option<&str>) -> Result<Value, Fault> {
        self.call(list_call(cursor)).await
    }

    async fn history(
        &self,
        channel: &str,
        oldest: &str,
        cursor: Option<&str>,
    ) -> Result<Value, Fault> {
        self.call(history_call(channel, oldest, cursor)).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The started copy has both flags once, after the entry's own arguments.
    #[test]
    fn the_flags_go_to_the_started_server_only() {
        let text = "name = \"slack-mcp\"\n[transport]\ntype = \"stdio\"\ncommand = \"slack-mcp\"\n\
                    args = [\"serve\", \"--read-details\"]\n";
        let entry: McpServerConfig = toml::from_str(text).expect("entry");
        let started = with_flags(entry.clone());
        let args = |entry: &McpServerConfig| match &entry.transport {
            McpTransport::Stdio { args, .. } => args.clone(),
            _ => Vec::new(),
        };
        assert_eq!(args(&entry), ["serve", "--read-details"]);
        let want = ["serve", "--read-details", "--no-rate-limit-retry"];
        assert_eq!(args(&started), want);
    }
}
