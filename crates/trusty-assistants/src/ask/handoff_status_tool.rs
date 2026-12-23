//! `handoff_status`: where a keyed handoff stands, read from an owner's ask
//! (#12797).
//!
//! Why: a long task continues as a keyed handoff, and a later turn asks how
//! it stands. With no tool the model said it had none, or offered commands
//! that do not exist; it must never propose or dispatch the task again to
//! find out.
//! What: [`HandoffStatusTool`] takes `{key}` and runs
//! [`crate::handoff::status::status`] over the instance's ledgers and the
//! target's live state. [`reply`] turns the report into the key, the ledger
//! word, one plain state word and the result text: the target's output once
//! finished, `not finished` while pending, and #12797: `no result` or
//! `unknown state` where `ta handoff --result` says so. An unknown key answers
//! [`NO_SUCH_KEY`]. No session id, socket path or failure reason reaches the
//! reply. It dispatches nothing and writes nothing; only the owner's (Full
//! scope) turns are offered it (`crate::ask::tools`).
//! Test: `crate::ask::tests::handoff_status_tool_tests` — the whole module.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};
use trusty_code::tools::{ToolExecutor, ToolResult};

use crate::assistants::AssistantHome;
use crate::handoff::status::{
    LedgerState, LiveTargets, StatusQuery, StatusReport, TargetReader, no_result, status,
};
use crate::handoff::{HandoffError, StdioTm, UdsTc};

/// The tool's registered name.
pub const HANDOFF_STATUS_TOOL_NAME: &str = "handoff_status";

/// The result text while the work is pending.
pub const NOT_FINISHED: &str = "not finished";

/// The result text for a key neither ledger holds.
pub const NO_SUCH_KEY: &str = "no handoff with that key";

/// Longest target state word the reply passes through.
const MAX_STATE_WORD: usize = 32;

/// Reads one keyed handoff's state for one instance; changes nothing.
/// Test: `crate::ask::tests::handoff_status_tool_tests::a_dispatched_key_reads_its_state_and_changes_no_byte`.
pub struct HandoffStatusTool {
    home: AssistantHome,
    /// `None` reads the live targets, built per call.
    reader: Option<Arc<dyn TargetReader>>,
}

impl HandoffStatusTool {
    /// A tool for `home` over the live targets. Touches no filesystem and
    /// spawns nothing until called.
    pub fn new(home: AssistantHome) -> Self {
        Self { home, reader: None }
    }

    /// A tool for `home` over `reader`, the target boundary.
    pub fn with_reader(home: AssistantHome, reader: Arc<dyn TargetReader>) -> Self {
        Self {
            home,
            reader: Some(reader),
        }
    }

    /// [`status`] for `key` over this tool's reader.
    async fn read(&self, key: &str) -> Result<StatusReport, HandoffError> {
        let query = StatusQuery::Key(key.to_string());
        match &self.reader {
            Some(reader) => status(&self.home, &query, reader.as_ref()).await,
            None => {
                // #12797: the same read-only calls `ta handoff --status` makes.
                let live = LiveTargets {
                    tm: StdioTm::new("tm"),
                    tc: UdsTc::shared(),
                };
                status(&self.home, &query, &live).await
            }
        }
    }
}

#[async_trait]
impl ToolExecutor for HandoffStatusTool {
    fn name(&self) -> &str {
        HANDOFF_STATUS_TOOL_NAME
    }

    fn schema(&self) -> Value {
        json!({
            "type": "function",
            "function": {
                "name": HANDOFF_STATUS_TOOL_NAME,
                "description": "Read where a proposed or handed-off task stands, by its key: \
                                its state, and its result once finished (`not finished` \
                                before). It only reads: it never proposes, hands off or \
                                changes anything. Call it whenever the user asks about such \
                                a task's state or result, and give the state and result it \
                                returns. Never propose the task again to check on it, and \
                                never suggest a command for it.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "key": {
                            "type": "string",
                            "description": "The handoff's key, as given when it was proposed."
                        }
                    },
                    "required": ["key"]
                }
            }
        })
    }

    /// What: an empty or missing key is refused; an unknown key answers
    /// [`NO_SUCH_KEY`]; an invalid key returns the key rule; any other
    /// failure returns a fixed sentence, so no path reaches the model.
    /// Test: `crate::ask::tests::handoff_status_tool_tests::an_unknown_key_answers_plainly_and_creates_no_file`,
    /// `crate::ask::tests::handoff_status_tool_tests::a_dispatched_key_reads_its_state_and_changes_no_byte`.
    async fn execute(&self, args: Value) -> ToolResult {
        let key = args.get("key").and_then(Value::as_str).unwrap_or_default();
        if key.is_empty() {
            return ToolResult::err(format!(
                "{HANDOFF_STATUS_TOOL_NAME}: give the handoff's key"
            ));
        }
        match self.read(key).await {
            Ok(report) => ToolResult::ok(reply(&report).to_string()),
            Err(HandoffError::UnknownKey { .. }) => ToolResult::ok(
                json!({ "key": key, "state": "unknown", "result": NO_SUCH_KEY }).to_string(),
            ),
            Err(e @ HandoffError::InvalidKey(_)) => {
                ToolResult::err(format!("{HANDOFF_STATUS_TOOL_NAME}: {e}"))
            }
            Err(e) => {
                // #12797: the reason may name a path; it goes to the log only.
                tracing::warn!(tool = HANDOFF_STATUS_TOOL_NAME, error = %e, "handoff read failed");
                ToolResult::err(format!(
                    "{HANDOFF_STATUS_TOOL_NAME}: the handoff records could not be read"
                ))
            }
        }
    }
}

/// The tool's reply for `report`: `key`, `ledger`, `state` and `result`.
///
/// What: `ledger` is the ledger word. `state` is one plain word
/// ([`plain_word`]). #12797: when [`no_result`] says the handoff holds no
/// result (declined, failed, outcome_unknown, a tc run that ended other than
/// `finished`, an unknown tc word, or cancelled by the owner) and (#13604) no
/// target read is missing, `state` is its word and `result` its
/// headline, `no result` or `unknown state`, as `ta handoff --result`
/// prints them. Otherwise `state` is `proposed`, `finished`, `unavailable`
/// when the target could not be read, or the target's own word; `result` is
/// the output once finished and [`NOT_FINISHED`] while proposed or running.
/// The handle and the failure reason are never included.
/// Test: `crate::ask::tests::handoff_status_tool_tests::the_reply_holds_only_plain_words_and_the_result`,
/// `crate::ask::tests::handoff_status_tool_tests::an_ended_or_unknown_tc_run_reads_as_that_state_not_finished`,
/// `crate::ask::tests::handoff_status_tool_tests::an_outcome_unknown_key_reads_as_that_state_not_not_finished`,
/// `crate::ask::tests::handoff_status_tool_tests::a_cancelled_key_reads_as_cancelled_with_no_result`.
pub fn reply(report: &StatusReport) -> Value {
    // #12797: J4's state check decides; this tool keeps no mapping of its own.
    let (state, result) = match no_result(report) {
        Some((headline, word)) => (plain_word(word), headline.to_string()),
        None if report.ledger == Some(LedgerState::Proposed) => {
            ("proposed".to_string(), NOT_FINISHED.to_string())
        }
        None => live(report),
    };
    json!({
        "key": report.key,
        "ledger": report.ledger.map_or("unknown", LedgerState::as_str),
        "state": state,
        "result": result,
    })
}

/// `(state, result)` for dispatched work that [`no_result`] passed, from
/// the target's live read.
fn live(report: &StatusReport) -> (String, String) {
    if report.state_unavailable.is_some() {
        return (
            "unavailable".to_string(),
            "not known; the target could not be read".to_string(),
        );
    }
    let word = plain_word(report.state.as_deref().unwrap_or("dispatched"));
    match report.finished {
        Some(true) => (
            "finished".to_string(),
            report
                .output
                .clone()
                .unwrap_or_else(|| "finished; the target recorded no output".to_string()),
        ),
        Some(false) => (word, NOT_FINISHED.to_string()),
        // #12797: only tm reaches here; [`no_result`] takes an unknown tc word.
        // tm keeps one session per instance and reports no per-task end.
        None => (
            word,
            "no per-task result; the target reports only its session state".to_string(),
        ),
    }
}

/// `raw` when it is a short word of lower-case letters, `_` or `-`; else
/// `unknown`, so no id or path in a target's state reaches the reply.
/// Test: `crate::ask::tests::handoff_status_tool_tests::the_reply_holds_only_plain_words_and_the_result`.
pub fn plain_word(raw: &str) -> String {
    let plain = !raw.is_empty()
        && raw.len() <= MAX_STATE_WORD
        && raw
            .chars()
            .all(|c| c.is_ascii_lowercase() || c == '_' || c == '-');
    let word = if plain { raw } else { "unknown" };
    word.to_string()
}
