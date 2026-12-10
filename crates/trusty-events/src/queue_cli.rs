//! `trusty-events queue list`: print the durable queue's per-recipient state
//! (epic #13150 phase P1b, plan v3.1 E "Adds").
//!
//! Why: an operator needs to see a stuck or failing delivery without writing
//! a JSON-RPC request by hand.
//! What: sends one `events.queue.list` to the daemon's socket and prints, per
//! recipient, the pending count, the oldest pending age, each queued message's
//! attempts, next send time and last error, and the dead letters. `--json`
//! prints the reply as received. An RPC error or an unreachable socket is a
//! failure exit.
//! Test: `queue_cli::tests::render_prints_each_recipient_queued_and_dead`,
//! `tests/daemon_queue.rs::queue_list_cli_shows_a_pending_message`.

use std::fmt::Write as _;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::Context as _;
use clap::{Args, Subcommand};
use serde_json::{Value, json};

/// How long the CLI waits for the daemon's answer.
const LIST_TIMEOUT: Duration = Duration::from_secs(10);

/// `trusty-events queue ...`.
#[derive(Subcommand)]
pub enum QueueCommand {
    /// Per recipient: pending count, oldest pending age, attempts, last error
    /// and dead letters.
    List(ListArgs),
}

/// `trusty-events queue list` arguments.
#[derive(Args)]
pub struct ListArgs {
    /// Daemon socket. Default: `<data dir>/trusty-events/trusty-events.sock`.
    #[arg(long)]
    socket: Option<PathBuf>,
    /// Only this recipient.
    #[arg(long)]
    recipient: Option<String>,
    /// Print the `events.queue.list` reply as JSON.
    #[arg(long)]
    json: bool,
}

/// Run one `queue` subcommand.
///
/// # Errors
///
/// The socket path cannot be resolved, the daemon does not answer, or it
/// answers an RPC error.
pub async fn run(command: QueueCommand) -> anyhow::Result<()> {
    let QueueCommand::List(args) = command;
    let socket = match args.socket {
        Some(socket) => socket,
        None => trusty_common::control_bus::events_socket_path()
            .context("resolve the trusty-events socket path")?,
    };
    let mut params = json!({});
    if let Some(recipient) = args.recipient {
        params["recipient"] = json!(recipient);
    }
    let request =
        json!({"jsonrpc": "2.0", "id": 1, "method": "events.queue.list", "params": params});
    let response: Value = trusty_common::uds::send_framed_request(&socket, &request, LIST_TIMEOUT)
        .await
        .context("ask trusty-events for its queue")?;
    if let Some(error) = response.get("error") {
        anyhow::bail!("events.queue.list failed: {error}");
    }
    let reply = response.get("result").context("a reply with no result")?;
    if args.json {
        println!("{reply}");
    } else {
        print!("{}", render(reply));
    }
    Ok(())
}

/// The text form of an `events.queue.list` reply.
fn render(reply: &Value) -> String {
    let recipients = reply["recipients"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    if recipients.is_empty() {
        return "no pending messages or dead letters\n".to_string();
    }
    let text = |v: &Value| v.as_str().map_or_else(|| v.to_string(), str::to_string);
    let mut out = String::new();
    for state in recipients {
        let age = state["oldest_pending_age_secs"]
            .as_i64()
            .map_or_else(|| "-".to_string(), |s| format!("{s}s"));
        let _ = writeln!(
            out,
            "{}  pending={}  oldest_pending_age={age}  dead={}",
            text(&state["recipient"]),
            state["pending"],
            state["dead_count"],
        );
        for (kind, key, when) in [("queued", "queued", "next"), ("dead", "dead", "at")] {
            for message in state[key].as_array().map_or(&[][..], Vec::as_slice) {
                let last = message["last_error"].as_str().unwrap_or("-");
                let _ = writeln!(
                    out,
                    "  {kind:<6} {}  attempts={}  {when}={}  last_error={last}",
                    text(&message["message_id"]),
                    message["attempts"],
                    message["at_unix"],
                );
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_prints_each_recipient_queued_and_dead() {
        let reply = json!({"recipients": [{
            "recipient": "assistant:a", "pending": 1, "oldest_pending_age_secs": 42,
            "queued": [{"message_id": "q", "attempts": 2, "last_error": "send 1 was not acked", "at_unix": 5}],
            "dead_count": 1,
            "dead": [{"message_id": "d", "attempts": 5, "last_error": "no ack after 5 sends", "at_unix": 9}],
        }]});
        let text = render(&reply);
        assert!(
            text.contains("assistant:a  pending=1  oldest_pending_age=42s  dead=1"),
            "{text}"
        );
        assert!(
            text.contains("queued q  attempts=2  next=5  last_error=send 1 was not acked"),
            "{text}"
        );
        assert!(
            text.contains("dead   d  attempts=5  at=9  last_error=no ack after 5 sends"),
            "{text}"
        );
        assert_eq!(
            render(&json!({"recipients": []})),
            "no pending messages or dead letters\n"
        );
    }
}
