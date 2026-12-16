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
//!   state of the recorded handle. #13648: a tc key with a stored managed
//!   session id is read through [`TargetReader::read_handoff`].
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
use trusty_code::tui_client::uds_rpc::UdsRpcClient;

use super::approval_gate::shown;
use super::approvals::{
    ApprovalRecord, Approvals, Decision, escaped_json, fold_proposals, shown_lines,
};
use super::clients::{CallError, StdioTm, ToolAnswer, UdsTc, has_run};
use super::ledger::{Ledger, LedgerEntry, Outcome, read_unlocked};
use super::{HandoffError, Target, project_dir, validate_key};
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

/// #13648: what a tc key's managed session was dispatched with, so a read
/// can find it in the handoff's project after a tcode restart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandoffOrigin {
    /// The instance's `project_dir`, as the dispatch sends it.
    pub project: Option<PathBuf>,
    /// The key's task text.
    pub task: String,
}

impl HandoffOrigin {
    /// The origin of `entry` when it is a tc key under managed session
    /// `id`; `None` otherwise. Reads the instance's `project_dir`.
    /// Test: `super::tests::restart_tests::a_finished_run_survives_a_restart_in_another_project_and_never_runs_twice`.
    pub(crate) fn of(
        home: &AssistantHome,
        entry: &LedgerEntry,
        id: &str,
    ) -> Result<Option<Self>, HandoffError> {
        if entry.target != Target::Tc || entry.managed_session_id.as_deref() != Some(id) {
            return Ok(None);
        }
        Ok(Some(Self {
            project: project_dir(home)?,
            task: entry.task.clone(),
        }))
    }
}

/// The read-only target calls `--status` and `--result` make.
#[async_trait]
pub trait TargetReader: Send + Sync {
    /// Read `handle`'s state at `target`. Read-only; an `Err` is the plain
    /// reason the state is unavailable.
    async fn read(&self, target: Target, handle: &str) -> Result<LiveState, String>;

    /// #13648: read a tc managed session dispatched with `origin`; it sends
    /// no run. The default is [`Self::read`].
    async fn read_handoff(
        &self,
        target: Target,
        handle: &str,
        origin: &HandoffOrigin,
    ) -> Result<LiveState, String> {
        let _ = origin;
        self.read(target, handle).await
    }
}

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
    /// Why the target's state could not be read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state_unavailable: Option<String>,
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
/// is `state_unavailable`, never an error. A stopped instance may still be
/// read. For tm the state is that of the instance's durable session, which
/// later handoffs share.
/// Test: `super::tests::status_tests::status_reads_both_ledgers_and_changes_no_byte`,
/// `super::tests::status_tests::an_unknown_key_is_refused_and_creates_no_file`,
/// `super::tests::status_tests::a_session_id_is_read_without_any_ledger`,
/// `super::tests::status_tests::an_unreadable_target_is_reported_not_raised`.
pub async fn status(
    home: &AssistantHome,
    query: &StatusQuery,
    reader: &dyn TargetReader,
) -> Result<StatusReport, HandoffError> {
    let (mut report, origin) = match query {
        StatusQuery::Key(key) => {
            let key = validate_key(key)?;
            let report = from_ledgers(home, &key)?;
            (report, managed_origin(home, &key)?)
        }
        StatusQuery::Session { target, id } => (
            StatusReport {
                handle: Some(id.clone()),
                ..StatusReport::bare(*target)
            },
            None,
        ),
    };
    // #13648: a tc key not dispatched yet is read by its managed id; the
    // ledger keeps its own state and the report no handle.
    let read_id = report
        .handle
        .clone()
        .or_else(|| origin.as_ref().map(|(id, _)| id.clone()));
    let origin = origin.filter(|(id, _)| Some(id) == read_id.as_ref());
    if let Some(handle) = read_id {
        let read = match &origin {
            Some((_, origin)) => reader.read_handoff(report.target, &handle, origin).await,
            None => reader.read(report.target, &handle).await,
        };
        match read {
            Ok(live) => {
                report.state = Some(live.state);
                report.finished = live.finished;
                report.output = live.output;
            }
            Err(reason) => report.state_unavailable = Some(reason),
        }
    }
    Ok(report)
}

/// #13648: `key`'s managed session id and origin, for a tc key with one
/// whose ledger state is not cancelled.
fn managed_origin(
    home: &AssistantHome,
    key: &str,
) -> Result<Option<(String, HandoffOrigin)>, HandoffError> {
    let entry = Ledger::snapshot(&Ledger::path_for(home))?
        .entries()
        .remove(key);
    let Some(entry) = entry.filter(|e| !e.cancel_recorded()) else {
        return Ok(None);
    };
    let Some(id) = entry.managed_session_id.clone() else {
        return Ok(None);
    };
    Ok(HandoffOrigin::of(home, &entry, &id)?.map(|origin| (id, origin)))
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

/// The process exit status of a `--result` that printed `state unavailable`
/// (#13648).
pub const EXIT_STATE_UNAVAILABLE: u8 = 4;

/// `--result` printed `state unavailable: …`: the target could not be read,
/// so no result can be claimed (#13648).
#[derive(Debug, thiserror::Error)]
#[error("state unavailable: the handoff's target could not be read")]
pub struct StateUnavailable;

/// Whether `--result` for `report` printed `state unavailable` and so exits
/// [`EXIT_STATE_UNAVAILABLE`] (#13648).
/// Test: `handoff_result_exits_nonzero_when_the_state_is_unavailable` (`tests/handoff_cli.rs`).
pub fn is_state_unavailable(report: &StatusReport) -> bool {
    no_result(report).is_none() && report.handle.is_some() && report.state_unavailable.is_some()
}

/// tcode's status word for a run that ended with its result.
const TC_DONE: &str = "finished";

/// The headline and state word when `report` holds no result: `no result`
/// for a declined, failed, outcome_unknown or cancelled key or a tc run that ended
/// other than `finished`; `unknown state` for a tc status word this crate
/// does not know. `None` for a result, pending work, tm, or an unreadable
/// target. #12797: the one state check `--result` and the `handoff_status`
/// tool share.
/// Test: `super::tests::status_tests::result_reports_an_ended_or_unknown_state_as_that_state`,
/// `crate::ask::tests::handoff_status_tool_tests::an_ended_or_unknown_tc_run_reads_as_that_state_not_finished`,
/// `crate::ask::tests::handoff_status_tool_tests::a_cancelled_key_reads_as_cancelled_with_no_result`.
pub fn no_result(report: &StatusReport) -> Option<(&'static str, &str)> {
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
    match (&report.handle, &report.state_unavailable, report.finished) {
        (None, _, _) => match report.ledger {
            Some(ledger) => Some(("no result", ledger.as_str())),
            None => Some(("unknown state", "unknown")),
        },
        (Some(_), Some(_), _) => None,
        (Some(_), None, Some(true)) if state != TC_DONE => Some(("no result", state)),
        (Some(_), None, None) if report.target == Target::Tc => Some(("unknown state", state)),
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
/// says so; `result unavailable: …` for a target with no per-task end
/// (tm); `state unavailable: …` when the target could not be read. Every
/// line is escaped for the terminal.
/// Test: `super::tests::status_tests::result_prints_the_output_or_not_finished`,
/// `super::tests::status_tests::result_reports_an_ended_or_unknown_state_as_that_state`.
pub fn render_result(report: &StatusReport) -> String {
    if let Some((headline, word)) = no_result(report) {
        return format!("{headline}\nstate: {}\n", shown(word));
    }
    let state = shown(report.state.as_deref().unwrap_or_default());
    let text = match (&report.handle, &report.state_unavailable, report.finished) {
        (None, _, _) => {
            let ledger = report.ledger.map_or("unknown", LedgerState::as_str);
            format!("not finished\nstate: {ledger}")
        }
        (Some(_), Some(reason), _) => format!("state unavailable: {}", shown_lines(reason)),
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
            Target::Tc => read_tc(self.tc.socket().map_err(call_text)?, handle, None).await,
            Target::Architect => {
                Err("the Architect reports no state for a message it was sent".to_string())
            }
        }
    }

    async fn read_handoff(
        &self,
        target: Target,
        handle: &str,
        origin: &HandoffOrigin,
    ) -> Result<LiveState, String> {
        match target {
            Target::Tc => {
                let socket = self.tc.socket().map_err(call_text)?;
                read_tc(socket, handle, Some(origin)).await
            }
            _ => self.read(target, handle).await,
        }
    }
}

/// tc state of `handle` on `socket`, decoded; it sends no run.
///
/// What: without `origin`, `session.status`. #13648: with `origin`, the
/// managed session as [`UdsTc::managed_session`] finds it, including in
/// the handoff's project after a tcode restart; a session that holds no
/// run (`created`) is an `Err` naming the state unknown to tcode, and
/// nothing more is sent.
/// Test: `super::tests::restart_tests::with_no_record_a_status_read_sends_nothing_more_and_the_replay_runs_once`.
// #12797: shared with the runner's finish check (`super::notify`).
pub(crate) async fn read_tc(
    socket: PathBuf,
    handle: &str,
    origin: Option<&HandoffOrigin>,
) -> Result<LiveState, String> {
    let Some(origin) = origin else {
        let answer = UdsRpcClient::new(socket)
            .call("session.status", json!({ "session_id": handle }))
            .await
            .map_err(|e| format!("tcode session.status: {e}"))?;
        return decode_tc_status(&answer);
    };
    let answer = UdsTc::new(socket)
        .managed_session(handle, origin.project.as_deref(), &origin.task)
        .await
        .map_err(call_text)?;
    if !has_run(&answer) {
        return Err(format!(
            "unknown to tcode: managed session `{handle}` holds no run"
        ));
    }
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
/// [`EXIT_STATE_UNAVAILABLE`]. `--status <key>` exits 0; `--status
/// --session <id>` whose state could not be read prints its JSON line and
/// returns [`StateUnavailable`] too (#13648).
/// Test: `handoff_status_and_result_read_tc_without_dispatching`,
/// `handoff_result_exits_nonzero_when_the_state_is_unavailable`,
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
            // #13648: a session id has no ledger state to fall back on, so an
            // unreadable target claims nothing; `--status <key>` exits 0.
            if matches!(args.query, StatusQuery::Session { .. })
                && report.state_unavailable.is_some()
            {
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
