//! `ta handoff <instance> --status|--result …`: where a handoff stands
//! (#12797).
//!
//! Why: after `ta handoff` or `ta approve --yes` the user holds a key and a
//! handle, with no way to ask the target how the work is going or what it
//! produced. Asking must never dispatch work or change a ledger.
//! What:
//! - [`parse_status_args`] — `<instance> --status|--result <key>`, or
//!   `<instance> --status|--result --session <id> --to tm|tc`.
//! - [`status`] — reads the handoff ledger and the approvals ledger without
//!   their locks ([`read_unlocked`]), so it creates, locks and writes no
//!   file; then asks the target, through a [`TargetReader`], for the live
//!   state of the recorded handle. #13648: a tc key not dispatched yet is
//!   read by its stored managed session id, with `session.status` alone.
//! - [`LiveTargets`] — the read-only target calls: tm `session_activity`
//!   (state only; the pane text is never read back) and tc `session.status`
//!   on the shared `tcode serve` socket. No daemon is started.
//! - [`render_result`] — the `--result` text: the output, `not finished`,
//!   or (#12797) the state of a handoff that holds no result.
//!
//! Test: `super::tests::status_tests` — the whole module;
//! `handoff_status_and_result_read_tc_without_dispatching` (`tests/handoff_cli.rs`).

use std::path::PathBuf;

use async_trait::async_trait;
use serde::Serialize;
use serde_json::{Value, json};
use trusty_code::tui_client::EngineError;
use trusty_code::tui_client::uds_rpc::UdsRpcClient;

use super::approval_gate::shown;
use super::approvals::{
    ApprovalRecord, Approvals, Decision, escaped_json, fold_proposals, shown_lines,
};
use super::clients::{CallError, StdioTm, TC_SESSION_NOT_FOUND, ToolAnswer, UdsTc};
use super::ledger::{Ledger, Outcome, read_unlocked};
use super::{HandoffError, Target, validate_key};
use crate::assistants::AssistantHome;

/// The question asked: the live state, or the output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusMode {
    /// `--status`: one JSON line.
    Status,
    /// `--result`: the output, or `not finished`.
    Result,
}

/// What `--status` / `--result` addresses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StatusQuery {
    /// A handoff or proposal key in the instance's ledgers.
    Key(String),
    /// An existing tm or tc session, by id; no ledger is read.
    Session { target: Target, id: String },
}

/// A parsed `ta handoff <instance> --status|--result …` command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusArgs {
    pub instance: String,
    pub mode: StatusMode,
    pub query: StatusQuery,
}

/// Parse the words after `handoff` for `--status` or `--result`.
///
/// What: `<instance> --status|--result <key>`, or the flag followed by
/// `--session <id>` and `--to tm|tc` in either order. Anything else, or
/// `--to architect`, is [`HandoffError::Usage`]; an unknown target is
/// [`HandoffError::UnknownTarget`].
/// Test: `super::tests::status_tests::status_and_result_arguments_parse`.
pub fn parse_status_args(rest: &[String]) -> Result<StatusArgs, HandoffError> {
    let [instance, flag, tail @ ..] = rest else {
        return Err(HandoffError::Usage);
    };
    let mode = match flag.as_str() {
        "--status" => StatusMode::Status,
        "--result" => StatusMode::Result,
        _ => return Err(HandoffError::Usage),
    };
    let query = match tail {
        [key] if !key.starts_with("--") => StatusQuery::Key(key.clone()),
        [a, x, b, y] => {
            let (mut id, mut target) = (None, None);
            for (flag, value) in [(a, x), (b, y)] {
                match flag.as_str() {
                    "--session" if id.is_none() && !value.is_empty() => id = Some(value.clone()),
                    "--to" if target.is_none() => target = Some(Target::parse(value)?),
                    _ => return Err(HandoffError::Usage),
                }
            }
            match (id, target) {
                (Some(id), Some(target @ (Target::Tm | Target::Tc))) => {
                    StatusQuery::Session { target, id }
                }
                _ => return Err(HandoffError::Usage),
            }
        }
        _ => return Err(HandoffError::Usage),
    };
    Ok(StatusArgs {
        instance: instance.clone(),
        mode,
        query,
    })
}

/// Where a key stands in the instance's ledgers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LedgerState {
    /// An assistant proposed it; the owner has not approved or declined it.
    Proposed,
    /// The owner declined it; it never runs.
    Declined,
    /// The target took the work.
    Dispatched,
    /// Nothing reached the target; a retry with the same key may dispatch.
    Failed,
    /// It may or may not have reached the target.
    OutcomeUnknown,
    /// #12797: the owner cancelled it and the target stopped it. Terminal.
    Cancelled,
}

impl LedgerState {
    /// The snake_case word, as serialized.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Proposed => "proposed",
            Self::Declined => "declined",
            Self::Dispatched => "dispatched",
            Self::Failed => "failed",
            Self::OutcomeUnknown => "outcome_unknown",
            Self::Cancelled => "cancelled",
        }
    }
}

/// What a target reports about one handle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveState {
    /// The target's own state word (tm `state`, tc `status`).
    pub state: String,
    /// Whether the work is over; `None` when the target cannot tell (tm keeps
    /// one durable session per instance and has no per-task end).
    pub finished: Option<bool>,
    /// The target's output once finished, as the target reported it.
    pub output: Option<String>,
}

/// The read-only target calls `--status` and `--result` make.
#[async_trait]
pub trait TargetReader: Send + Sync {
    /// Read `handle`'s state at `target`. Read-only; an `Err` is the plain
    /// reason the state is unavailable.
    async fn read(&self, target: Target, handle: &str) -> Result<LiveState, String>;
}

/// The report's `note` for an `outcome_unknown` key with no session id to
/// read: no handle and no stored managed id (#13604).
pub const NO_LINKED_SESSION: &str =
    "the outcome is unknown and no session is linked to this key, so no target was read";

/// What `--status` prints and `--result` renders.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StatusReport {
    /// `None` when addressed by `--session`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    pub target: Target,
    /// `None` when addressed by `--session`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ledger: Option<LedgerState>,
    /// The target's handle; `None` until the work is dispatched.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    /// When the user marked the key resolved.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved_at: Option<String>,
    /// The target's live state word.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finished: Option<bool>,
    /// Why the target's state could not be read. #13604: never set for a
    /// failed or cancelled key, and a report that has it exits
    /// [`EXIT_STATE_UNAVAILABLE`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state_unavailable: Option<String>,
    /// #13604: [`NO_LINKED_SESSION`], for the one state it describes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<&'static str>,
    /// The target's output; only `--result` prints it.
    #[serde(skip)]
    pub output: Option<String>,
}

impl StatusReport {
    fn bare(target: Target) -> Self {
        Self {
            key: None,
            target,
            ledger: None,
            handle: None,
            resolved_at: None,
            state: None,
            finished: None,
            state_unavailable: None,
            note: None,
            output: None,
        }
    }
}

/// Report where `query` stands. Dispatches nothing and writes nothing.
///
/// What: for a key, folds both ledgers read without their locks; the handoff
/// ledger's record wins over the proposal's, and a key in neither is
/// [`HandoffError::UnknownKey`]. For a session id, no ledger is read. When a
/// handle is known, `reader` is asked once for its live state; a failed read
/// is `state_unavailable`, never an error; #13604: for a failed or cancelled
/// key it is dropped, because the ledger states the outcome. A stopped
/// instance may still be read. For tm the state is that of the instance's
/// durable session, which later handoffs share.
/// Test: `super::tests::status_tests::status_reads_both_ledgers_and_changes_no_byte`,
/// `super::tests::status_tests::an_unknown_key_is_refused_and_creates_no_file`,
/// `super::tests::status_tests::a_session_id_is_read_without_any_ledger`,
/// `super::tests::status_tests::an_unreadable_target_is_reported_not_raised`.
pub async fn status(
    home: &AssistantHome,
    query: &StatusQuery,
    reader: &dyn TargetReader,
) -> Result<StatusReport, HandoffError> {
    let (mut report, managed) = match query {
        StatusQuery::Key(key) => {
            let key = validate_key(key)?;
            let report = from_ledgers(home, &key)?;
            (report, managed_id(home, &key)?)
        }
        StatusQuery::Session { target, id } => (
            StatusReport {
                handle: Some(id.clone()),
                ..StatusReport::bare(*target)
            },
            None,
        ),
    };
    // #13604: nothing can be read for this key, so the report says why.
    if report.ledger == Some(LedgerState::OutcomeUnknown)
        && report.handle.is_none()
        && managed.is_none()
    {
        report.note = Some(NO_LINKED_SESSION);
    }
    // #13648: a tc key not dispatched yet is read by its managed id; the
    // ledger keeps its own state and the report no handle.
    if let Some(handle) = report.handle.clone().or(managed) {
        match reader.read(report.target, &handle).await {
            Ok(live) => {
                report.state = Some(live.state);
                report.finished = live.finished;
                report.output = live.output;
            }
            // #13604: the ledger states how a failed or cancelled key ended,
            // so a failed read leaves nothing unknown.
            Err(_)
                if matches!(
                    report.ledger,
                    Some(LedgerState::Failed | LedgerState::Cancelled)
                ) => {}
            Err(reason) => report.state_unavailable = Some(reason),
        }
    }
    Ok(report)
}

/// #13648: `key`'s managed session id, for a tc key with one whose ledger
/// state is not cancelled.
fn managed_id(home: &AssistantHome, key: &str) -> Result<Option<String>, HandoffError> {
    let entry = Ledger::snapshot(&Ledger::path_for(home))?
        .entries()
        .remove(key);
    Ok(entry
        .filter(|e| e.target == Target::Tc && !e.cancel_recorded())
        .and_then(|e| e.managed_session_id))
}

/// `key`'s record in the handoff ledger, else in the approvals ledger, read
/// without either lock; no live state.
///
/// What: #12797 — a handoff entry with a `cancelled` row reads
/// [`LedgerState::Cancelled`] and keeps its handle, so the target is still
/// read. Crate-visible so `--cancel` classifies a key the same way.
/// Test: `super::tests::cancel_tests::status_shows_a_cancelled_key_as_cancelled`.
pub(super) fn from_ledgers(home: &AssistantHome, key: &str) -> Result<StatusReport, HandoffError> {
    let entry = Ledger::snapshot(&Ledger::path_for(home))?
        .entries()
        .remove(key);
    let records = read_unlocked::<ApprovalRecord>(&Approvals::path_for(home))?;
    let proposal = fold_proposals(&records).remove(key);
    let (target, ledger, handle, resolved_at) = match (entry, proposal) {
        (Some(entry), _) => {
            let (ledger, handle) = match entry.outcome {
                Outcome::Dispatched { handle, .. } => (LedgerState::Dispatched, Some(handle)),
                Outcome::Failed { .. } => (LedgerState::Failed, None),
                Outcome::OutcomeUnknown { .. } => (LedgerState::OutcomeUnknown, None),
            };
            // #12797: a recorded cancel is terminal, whatever the outcome.
            let ledger = match entry.cancelled {
                Some(_) => LedgerState::Cancelled,
                None => ledger,
            };
            (entry.target, ledger, handle, entry.resolved)
        }
        (None, Some(p)) => {
            let (ledger, handle) = match (p.declined_at, p.decision) {
                (Some(_), _) => (LedgerState::Declined, None),
                (None, None) => (LedgerState::Proposed, None),
                (None, Some(Decision::Dispatched { handle, .. })) => {
                    (LedgerState::Dispatched, Some(handle))
                }
                (None, Some(Decision::Failed { .. })) => (LedgerState::Failed, None),
                (None, Some(Decision::OutcomeUnknown { .. })) => {
                    (LedgerState::OutcomeUnknown, None)
                }
            };
            (p.target, ledger, handle, None)
        }
        (None, None) => {
            return Err(HandoffError::UnknownKey {
                key: key.to_string(),
            });
        }
    };
    Ok(StatusReport {
        key: Some(key.to_string()),
        ledger: Some(ledger),
        handle,
        resolved_at,
        ..StatusReport::bare(target)
    })
}

/// The process exit status of a `--result` that printed `no_result`'s
/// state instead of a result (#12797).
pub const EXIT_NO_RESULT: u8 = 3;

/// `--result` printed a state that holds no result: the handoff ended
/// without one, or its state word is unknown (#12797).
#[derive(Debug, thiserror::Error)]
#[error("no result: the handoff's state is printed above")]
pub struct NoResult;

/// The process exit status of every `--result` (#13648) or `--status`
/// (#13604) whose report is `state_unavailable`, and of nothing else.
pub const EXIT_STATE_UNAVAILABLE: u8 = 4;

/// `--result` printed `state unavailable: …`: the target could not be read,
/// so no result can be claimed (#13648); #13604: `--status` the same.
#[derive(Debug, thiserror::Error)]
#[error("state unavailable: the handoff's target could not be read")]
pub struct StateUnavailable;

/// Whether `--status` or `--result` for `report` prints `state unavailable`
/// and so exits [`EXIT_STATE_UNAVAILABLE`] (#13648). #13604: that field alone
/// decides, with or without a handle; [`status`] never sets it for a failed
/// or cancelled key.
/// Test: `handoff_result_exits_nonzero_when_the_state_is_unavailable`,
/// `handoff_status_and_result_of_an_unknown_outcome_tcode_cannot_confirm_exit_4`,
/// `handoff_status_of_a_failed_or_cancelled_key_exits_0_when_tcode_cannot_be_read`,
/// `handoff_status_and_result_of_a_handle_tcode_does_not_know_exit_4` (`tests/handoff_cli.rs`).
pub fn is_state_unavailable(report: &StatusReport) -> bool {
    report.state_unavailable.is_some()
}

/// tcode's status word for a run that ended with its result.
const TC_DONE: &str = "finished";

/// The headline and state word when `report` holds no result: `no result`
/// for a declined, failed, outcome_unknown or cancelled key or a tc run that ended
/// other than `finished`; `unknown state` for a tc status word this crate
/// does not know. `None` for a result, pending work, tm, or an unreadable
/// target (#13604: whatever the ledger state). #12797: the one state check
/// `--result` and the `handoff_status` tool share.
/// Test: `super::tests::status_tests::result_reports_an_ended_or_unknown_state_as_that_state`,
/// `crate::ask::tests::handoff_status_tool_tests::an_ended_or_unknown_tc_run_reads_as_that_state_not_finished`,
/// `crate::ask::tests::handoff_status_tool_tests::a_cancelled_key_reads_as_cancelled_with_no_result`.
pub fn no_result(report: &StatusReport) -> Option<(&'static str, &str)> {
    // #13604: an unread target decides first; an outcome_unknown key is not a
    // known `no result` while tcode cannot say.
    if report.state_unavailable.is_some() {
        return None;
    }
    let state = report.state.as_deref().unwrap_or_default();
    // #12797: a cancelled key holds no result, whatever its handle or target say.
    if report.ledger == Some(LedgerState::Cancelled) {
        return Some(("no result", LedgerState::Cancelled.as_str()));
    }
    // #12797: a proposed key is known and still pending, handle or not; it
    // reads as `proposed`, never as an unknown tc word.
    if report.ledger == Some(LedgerState::Proposed) {
        return None;
    }
    match (&report.handle, report.finished) {
        (None, _) => match report.ledger {
            Some(ledger) => Some(("no result", ledger.as_str())),
            None => Some(("unknown state", "unknown")),
        },
        (Some(_), Some(true)) if state != TC_DONE => Some(("no result", state)),
        (Some(_), None) if report.target == Target::Tc => Some(("unknown state", state)),
        _ => None,
    }
}

/// Whether `--result` for `report` exits [`EXIT_NO_RESULT`] (#12797).
/// Test: `super::tests::status_tests::only_a_result_or_pending_work_exits_zero`.
pub fn has_no_result(report: &StatusReport) -> bool {
    no_result(report).is_some()
}

/// The `--result` text, newline-terminated.
///
/// What: the output when the target reports the work finished; the first
/// line `not finished` and a `state:` line when it is pending; #12797:
/// `no result` or `unknown state` and a `state:` line when `no_result`
/// says so, and (#13604) a `note:` line when the report has one;
/// `result unavailable: …` for a target with no per-task end (tm); `state unavailable: …` when the target could not be read. Every
/// line is escaped for the terminal.
/// Test: `super::tests::status_tests::result_prints_the_output_or_not_finished`,
/// `super::tests::status_tests::result_reports_an_ended_or_unknown_state_as_that_state`,
/// `handoff_status_and_result_of_an_unknown_outcome_with_no_session_say_so` (`tests/handoff_cli.rs`).
pub fn render_result(report: &StatusReport) -> String {
    if let Some((headline, word)) = no_result(report) {
        let note = report.note.map(|n| format!("note: {n}\n"));
        return format!(
            "{headline}\nstate: {}\n{}",
            shown(word),
            note.unwrap_or_default()
        );
    }
    let state = shown(report.state.as_deref().unwrap_or_default());
    let text = match (&report.handle, &report.state_unavailable, report.finished) {
        (_, Some(reason), _) => format!("state unavailable: {}", shown_lines(reason)),
        (None, None, _) => {
            let ledger = report.ledger.map_or("unknown", LedgerState::as_str);
            format!("not finished\nstate: {ledger}")
        }
        (Some(_), None, Some(true)) => match &report.output {
            Some(output) => shown_lines(output),
            None => format!("finished; the target recorded no output\nstate: {state}"),
        },
        (Some(_), None, Some(false)) => format!("not finished\nstate: {state}"),
        (Some(_), None, None) => format!(
            "result unavailable: {} reports no per-task output\nstate: {state}",
            report.target.as_str()
        ),
    };
    format!("{text}\n")
}

/// The production [`TargetReader`]: tm over `tm serve --stdio`, tc on the
/// shared `tcode serve` socket.
pub struct LiveTargets {
    pub tm: StdioTm,
    pub tc: UdsTc,
}

#[async_trait]
impl TargetReader for LiveTargets {
    async fn read(&self, target: Target, handle: &str) -> Result<LiveState, String> {
        match target {
            Target::Tm => {
                // #12797: one pane line is the minimum tm takes; it is never read back.
                let args = json!({ "session_id": handle, "lines": 1 });
                let answer = self
                    .tm
                    .call("session_activity", args)
                    .await
                    .map_err(call_text)?;
                decode_tm_state(answer)
            }
            Target::Tc => read_tc(self.tc.socket().map_err(call_text)?, handle).await,
            Target::Architect => {
                Err("the Architect reports no state for a message it was sent".to_string())
            }
        }
    }
}

/// tc `session.status` for `handle` on `socket`, decoded; read-only.
///
/// What: `session.status` alone; it never creates a session. `-32007` is an
/// `Err` naming the state unknown to tcode. tcode restores a `session.*` id
/// from its boot project only, so after a restart a run finished in another
/// project reads as unknown too (#13658).
/// Test: `super::tests::restart_tests::with_no_record_a_status_read_sends_nothing_more_and_the_replay_runs_once`,
/// `super::tests::restart_tests::a_read_then_an_allowed_retry_of_an_outcome_unknown_key_runs_the_task_once`.
// #12797: shared with the runner's finish check (`super::notify`).
// See #13648
pub(crate) async fn read_tc(socket: PathBuf, handle: &str) -> Result<LiveState, String> {
    let answer = UdsRpcClient::new(socket)
        .call("session.status", json!({ "session_id": handle }))
        .await
        .map_err(|e| match e {
            EngineError::Rpc {
                code: TC_SESSION_NOT_FOUND,
                ..
            } => format!("unknown to tcode: session `{handle}` (tcode session.status: {e})"),
            e => format!("tcode session.status: {e}"),
        })?;
    decode_tc_status(&answer)
}

fn call_text(e: CallError) -> String {
    match e {
        CallError::NotSent(text) | CallError::Unknown(text) => text,
    }
}

/// A tm `session_activity` answer as a [`LiveState`]: its `state` word,
/// `finished` unknown, no output. An error answer is unavailable.
/// Test: `super::tests::status_tests::target_answers_decode`.
pub(crate) fn decode_tm_state(answer: ToolAnswer) -> Result<LiveState, String> {
    match answer {
        ToolAnswer::Error(text) => Err(format!("tm session_activity: {text}")),
        ToolAnswer::Json(v) => v
            .get("state")
            .and_then(Value::as_str)
            .map(|state| LiveState {
                state: state.to_string(),
                finished: None,
                output: None,
            })
            .ok_or_else(|| "tm session_activity answered without a state".to_string()),
    }
}

/// A tc `session.status` answer as a [`LiveState`].
///
/// What: `status` is the state. `created` and `running` are not finished;
/// tcode's other known words are finished; #12797: an unknown word is
/// `finished: None`, and only `finished` carries `result.summary` as the
/// output. tcode masks credentials in that summary before it stores it.
/// Test: `super::tests::status_tests::target_answers_decode`,
/// `super::tests::status_tests::a_failed_or_unknown_tc_status_carries_no_result`.
pub(crate) fn decode_tc_status(answer: &Value) -> Result<LiveState, String> {
    let state = answer
        .get("status")
        .and_then(Value::as_str)
        .ok_or_else(|| "tcode session.status answered without a status".to_string())?;
    // #12797: the words of tcode's `SessionStatus`; any other is not guessed.
    let finished = match state {
        "created" | "running" => Some(false),
        TC_DONE | "failed" | "cancelled" | "deadline_exceeded" | "turn_cap_exceeded" => Some(true),
        _ => None,
    };
    let output = answer
        .get("result")
        .and_then(|r| r.get("summary"))
        .and_then(Value::as_str)
        .filter(|_| state == TC_DONE)
        .map(str::to_string);
    Ok(LiveState {
        state: state.to_string(),
        finished,
        output,
    })
}

/// `ta handoff <instance> --status|--result …`.
///
/// What: parses with [`parse_status_args`], resolves the instance home (an
/// unknown instance is an error), runs [`status`] over [`LiveTargets`], and
/// prints one JSON line (`--status`) or [`render_result`] (`--result`).
/// #12797: a `--result` that printed no result returns [`NoResult`], which
/// the binary maps to exit status [`EXIT_NO_RESULT`]; #13648: one that
/// printed `state unavailable` returns [`StateUnavailable`], mapped to
/// [`EXIT_STATE_UNAVAILABLE`]. A `--status` prints its JSON line and returns
/// [`StateUnavailable`] on the same [`is_state_unavailable`] rule: by
/// `--session <id>` (#13648) and, #13604, by key, an outcome_unknown key with
/// no handle included. A failed or cancelled key is never unavailable:
/// `--status` exits 0 and `--result` [`EXIT_NO_RESULT`], whatever the target
/// read. An outcome_unknown key with no session id to read exits the same two
/// codes and prints [`NO_LINKED_SESSION`]. An unknown key or an unreadable
/// ledger is an error, exit 1.
/// Test: `handoff_status_and_result_read_tc_without_dispatching`,
/// `handoff_result_exits_nonzero_when_the_state_is_unavailable`,
/// `handoff_status_of_a_failed_or_cancelled_key_exits_0_when_tcode_cannot_be_read`,
/// `handoff_status_and_result_of_an_unknown_outcome_tcode_cannot_confirm_exit_4`,
/// `handoff_status_and_result_of_an_unknown_outcome_with_no_session_say_so`,
/// `handoff_status_of_an_unreadable_session_exits_4`,
/// `handoff_status_of_an_unknown_key_exits_nonzero` (`tests/handoff_cli.rs`).
pub async fn run(rest: &[String]) -> anyhow::Result<()> {
    let args = parse_status_args(rest)?;
    let home = crate::ask::daemon::resolve_home(None, &args.instance)?;
    let reader = LiveTargets {
        tm: StdioTm::new("tm"),
        tc: UdsTc::shared(),
    };
    let report = status(&home, &args.query, &reader).await?;
    match args.mode {
        StatusMode::Status => {
            println!("{}", escaped_json(&report)?);
            // #13648: an unreadable target claims nothing. #13604: by key
            // too. A report that printed `state_unavailable` exits 4, always.
            if is_state_unavailable(&report) {
                std::io::Write::flush(&mut std::io::stdout())?;
                return Err(StateUnavailable.into());
            }
        }
        StatusMode::Result => {
            print!("{}", render_result(&report));
            std::io::Write::flush(&mut std::io::stdout())?;
            if has_no_result(&report) {
                return Err(NoResult.into());
            }
            // #13648: an unreadable target is not a result; it exited 0.
            if is_state_unavailable(&report) {
                return Err(StateUnavailable.into());
            }
        }
    }
    Ok(())
}
