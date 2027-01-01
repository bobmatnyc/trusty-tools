//! Follow one `run-task` session to its end over the stdio client (#2060).
//!
//! Why: the caller must tell a serve child lost during the run from every
//! other error (#14288), so this stretch returns the typed client error.
//! What: [`follow_until_done`].
//! Test: `tests/cli_e2e.rs::run_task_exits_7_when_its_serve_child_dies_mid_run`,
//! `tests/cli_e2e.rs::run_task_streams_live_events_and_reports_final_status`.

use std::time::Duration;

use serde_json::json;

use trusty_code::cli_client::render::render_event_line;
use trusty_code::cli_client::{RpcClientError, StdioRpcClient};
use trusty_code::events::{Event, SessionEventEnvelope};

/// How often the streaming loop wakes up to re-check for a terminal event.
const POLL_INTERVAL: Duration = Duration::from_millis(500);

/// Attach to `session_id` and stream its events until `session_done`.
///
/// What: replays the attach result (small to empty, since attach follows
/// `task.run` at once), then polls for notifications. Prints one line per
/// event unless `json_output`. `Ok` means `session_done` was seen; any client
/// error before that is returned as is.
/// Test: see the module docs.
pub async fn follow_until_done(
    client: &mut StdioRpcClient,
    session_id: &str,
    json_output: bool,
) -> Result<(), RpcClientError> {
    let attach_result = client
        .call("session.attach", json!({"session_id": session_id}))
        .await?;
    let replay = attach_result
        .get("events")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let mut done = false;
    for raw in &replay {
        if let Ok(envelope) = serde_json::from_value::<SessionEventEnvelope>(raw.clone()) {
            if !json_output {
                println!("{}", render_event_line(&envelope));
            }
            done = done || matches!(envelope.event, Event::SessionDone { .. });
        }
    }

    while !done {
        if let Some(envelope) = client.next_notification(POLL_INTERVAL).await? {
            if !json_output {
                println!("{}", render_event_line(&envelope));
            }
            done = matches!(envelope.event, Event::SessionDone { .. });
        }
    }
    Ok(())
}
