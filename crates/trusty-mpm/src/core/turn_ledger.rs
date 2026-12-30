//! Per-turn records: one row per PM turn and per unblocked agent stop (#12897).
//!
//! Why: the owner asked which task each turn served and what it cost. The
//! transcript holds the token counts and the task stamp holds the task, but no
//! store joined the two per turn, so neither `tm` nor the dashboard could show
//! a turn's task and tokens side by side.
//! What: [`TurnRecord`] lines go to a bounded day-file ledger,
//! `<root>/usage/turns/<YYYY-MM-DD>.jsonl`, appended through the opportunity
//! ledger's [`append_day_lines`] with this ledger's own [`TURNS_DAY_CAP_BYTES`]
//! and [`TURNS_KEEP_DAYS`]. A PM turn starts at `UserPromptSubmit`
//! ([`begin_turn`] stores the turn number, the transcript byte offset and the
//! task stamp in one [`TurnState`]) and is recorded at `Stop`
//! ([`record_pm_stop`] folds the transcript from that offset to EOF). An agent
//! gets one row per unblocked `SubagentStop` ([`record_agent_stop`]); an agent
//! continued after a stop stops again, so each row folds only what followed the
//! agent's previous row, and its rows sum to the transcript's total. Tokens are
//! summed once per assistant `message.id`, never per line.
//!
//! #14808: a turn is written as one row per model request (the transcript's
//! `requestId`), not one summed row; the rows of one turn share `ts`,
//! `session_id`, `turn`, `kind`, `agent_id` and `task`, and sum to the turn
//! total. Claude Code exposes no attempt ids, so every row this module writes
//! carries the gap [`GAP_ATTEMPT_IDS_NOT_EXPOSED`].
//!
//! Scope: only sessions whose `tm hook --turn-task` ran — PM-profile sessions.
//! An Architect-profile session and a separately spawned `claude` process have
//! no [`TurnState`] and get no row.
//!
//! Every failure is fail-open: a refused or unreadable transcript still writes a
//! row with zero tokens and an `error`; an append error or a full day is
//! reported as [`Stored::Failed`] or [`Stored::DayFull`], never as written.
//! Test: the suite in `turn_ledger_tests.rs`.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::core::savings_opportunity::{
    OPPORTUNITY_KEEP_DAYS, OpportunityAppend, append_day_lines,
};
use crate::core::session_record::{
    contained_transcript_path, read_session_record, session_record_path_in,
};
use crate::core::transcript_usage::MessageUsage;
// #14808: the fold moved to its own file (SLOC cap); its names stay here.
#[cfg(test)]
use crate::core::turn_ledger_fold::fold_turn_capped;
pub use crate::core::turn_ledger_fold::{RequestFold, TurnFold, fold_turn};

/// Largest a day's turns file may grow before further rows are dropped.
///
/// Why: #14808 — one row per model request multiplies the rows a day holds,
/// so the 8 MiB bound #12897 shared with the opportunity ledger would drop
/// most turns of a busy day.
/// What: 160 MiB, sized from a measured busy day: 9,351 one-per-turn rows at
/// about 295 B each (6,072 PM, 3,279 agent). Per request, assume 5 requests per
/// PM turn and 30 per agent stop: 30,360 + 98,370 = about 128,700 rows. A
/// request row is about 485 B (295 B plus about 190 B of request keys); with a
/// 600 B budget per row the day is about 77 MB, so 160 MiB (167.8 MB) holds
/// it twice over. At the 14-day retention the ledger stays under 2.2 GiB.
/// Test: `a_busy_day_of_request_rows_fits_twice_under_the_day_cap`,
/// `a_full_day_is_not_written_and_reads_as_undercounted`.
// #14808: no longer the opportunity ledger's cap.
pub const TURNS_DAY_CAP_BYTES: u64 = 160 * 1024 * 1024;

/// How many day files the turns ledger keeps; older ones are deleted.
pub const TURNS_KEEP_DAYS: usize = OPPORTUNITY_KEEP_DAYS;

/// Most transcript bytes one turn fold reads, counted back from EOF.
///
/// Why: `Stop` runs inside a hook budget; a turn larger than this is folded
/// from its last 64 MiB and marked `truncated`.
/// Test: `a_turn_larger_than_the_cap_is_marked_truncated`.
pub const TURN_FOLD_CAP_BYTES: u64 = 64 * 1024 * 1024;

/// Session-record kind holding a session's current [`TurnState`].
pub const KIND_TURN_STATE: &str = "turn-state";

/// Session-record kind holding where an agent's last row ended its fold.
///
/// What: keyed `<session_id>-<agent_id>`; the value is a byte offset.
/// Test: `an_agent_that_stops_twice_gets_one_incremental_row_per_stop`.
pub const KIND_AGENT_FOLD: &str = "turn-agent-fold";

/// `error` when the payload named no transcript.
pub const ERROR_NO_TRANSCRIPT: &str = "no_transcript";
/// `error` when the transcript path failed the Claude-config containment screen.
pub const ERROR_TRANSCRIPT_REFUSED: &str = "transcript_refused";
/// `error` when the screened transcript could not be read.
pub const ERROR_TRANSCRIPT_UNREADABLE: &str = "transcript_unreadable";
/// `error` when the turn's state was not stored at `UserPromptSubmit`.
pub const ERROR_NO_TURN_STATE: &str = "no_turn_state";

/// `gap` on every row this module writes: Claude Code records only the
/// response it kept, so no attempt id exists to write (#14808).
pub const GAP_ATTEMPT_IDS_NOT_EXPOSED: &str = "attempt_ids_not_exposed";
/// `gap` on a row whose transcript line carried no `requestId` (#14808).
pub const GAP_REQUEST_ID_MISSING: &str = "request_id_missing";

/// Whether a row records a PM turn or an agent dispatch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TurnKind {
    /// A main-agent turn, recorded at `Stop`.
    Pm,
    /// A subagent dispatch, recorded at its unblocked `SubagentStop`.
    Agent,
}

/// The four raw `usage` sums of one turn.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnTokens {
    /// Uncached input tokens.
    #[serde(default)]
    pub input_tokens: u64,
    /// Input tokens written to the prompt cache.
    #[serde(default)]
    pub cache_creation_input_tokens: u64,
    /// Input tokens read from the prompt cache.
    #[serde(default)]
    pub cache_read_input_tokens: u64,
    /// Output tokens.
    #[serde(default)]
    pub output_tokens: u64,
}

impl TurnTokens {
    /// Add one deduplicated assistant message's usage.
    pub(crate) fn add(&mut self, usage: &MessageUsage) {
        self.input_tokens += usage.input_tokens;
        self.cache_creation_input_tokens += usage.cache_creation_input_tokens;
        self.cache_read_input_tokens += usage.cache_read_input_tokens;
        self.output_tokens += usage.output_tokens;
    }
}

/// One ledger row: a PM turn or an agent dispatch.
///
/// Why: issue #12897 criterion 1 — session, turn number, task and tokens in
/// one readable record.
/// What: `turn` is the PM turn number; an agent row carries the PM turn current
/// at its `SubagentStop`, which for a background agent may be later than the
/// turn that dispatched it. `turn` is `0` when the PM turn's state was not
/// stored (`error` is then [`ERROR_NO_TURN_STATE`]). `task` is `null` when no
/// task was stamped or bound. `truncated` marks a fold that did not start at
/// the turn's first byte; `incomplete` a fold whose last assistant message did
/// not end the turn (`stop_reason` other than `end_turn`), or that found none.
///
/// #14808: a hook row is one model request. `request_id`, `request_ts`, `model`
/// and `message_id` come from the request's first counted transcript line;
/// `gap` names each id the row cannot carry. These keys are left out of the
/// line when empty, so a row written before them reads and re-serializes
/// unchanged.
/// Test: `a_record_round_trips_through_the_reader_with_a_null_task`,
/// `an_old_row_without_request_fields_parses_and_reserializes_unchanged`,
/// `pm_and_agent_rows_carry_the_requested_and_the_credited_task`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnRecord {
    /// RFC 3339 UTC timestamp; its date names the day file.
    pub ts: String,
    /// Claude Code session id (the parent's, for an agent row).
    pub session_id: String,
    /// PM turn number, from 1; `0` when unknown.
    pub turn: u64,
    /// `pm` or `agent`.
    pub kind: TurnKind,
    /// The subagent's id; `null` on a PM row.
    #[serde(default)]
    pub agent_id: Option<String>,
    /// The CREDITED task: the task id (`<id>@MMDD` or `<id>`) this row's
    /// tokens count toward, or `null`. #14808: on hook rows it is the PM
    /// turn's stamp or the agent's binding, as before; see `requested_task`.
    #[serde(default)]
    pub task: Option<String>,
    /// Token sums over distinct assistant messages.
    #[serde(flatten)]
    pub tokens: TurnTokens,
    /// The fold did not start at the turn's first byte.
    #[serde(default)]
    pub truncated: bool,
    /// The fold's last assistant message did not finish the turn.
    #[serde(default)]
    pub incomplete: bool,
    /// Why the tokens are missing or partial, if they are.
    #[serde(default)]
    pub error: Option<String>,
    /// #14808: the transcript `requestId` this row counts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    /// #14808: the transcript `timestamp` of the request's first counted line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_ts: Option<String>,
    /// #14808: the request's `message.model`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// #14808: the request's first counted `message.id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    /// #14808: ids the row cannot carry, e.g. [`GAP_ATTEMPT_IDS_NOT_EXPOSED`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gap: Vec<String>,
    /// #14808: the REQUESTED task, as the stamp (PM) or binding (agent) named
    /// it. Hook rows credit that same task today, so it equals `task`; the
    /// two keys let a later credit rule differ without a schema change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_task: Option<String>,
}

impl TurnRecord {
    /// A zero-token row stamped now.
    pub fn new(session_id: &str, turn: u64, kind: TurnKind) -> Self {
        Self {
            ts: crate::core::savings::now_ts(),
            session_id: session_id.to_string(),
            turn,
            kind,
            agent_id: None,
            task: None,
            tokens: TurnTokens::default(),
            truncated: false,
            incomplete: false,
            error: None,
            request_id: None,
            request_ts: None,
            model: None,
            message_id: None,
            gap: Vec::new(),
            requested_task: None,
        }
    }
}

/// A session's PM turn, stored at `UserPromptSubmit` and read at `Stop`.
///
/// What: `offset` is the transcript length when the prompt arrived; `stopped`
/// is set once `Stop` recorded the turn, and `offset` then moves to where that
/// fold ended, so a second `Stop` without a new prompt neither reuses the turn
/// number nor counts the turn twice.
/// Test: `two_prompts_number_n_and_n_plus_one_and_a_new_session_starts_at_one`,
/// `a_failed_state_write_never_reuses_the_previous_number`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnState {
    /// The PM turn number.
    pub turn: u64,
    /// Transcript byte offset the turn's fold starts at.
    pub offset: u64,
    /// The task stamped on the prompt, or `None`.
    #[serde(default)]
    pub task: Option<String>,
    /// `Stop` already recorded this turn.
    #[serde(default)]
    pub stopped: bool,
}

/// Where a row went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stored {
    /// The row is on disk.
    Written,
    /// The day file was at its cap; the row was dropped and counted.
    DayFull,
    /// The append failed; the message says why.
    Failed(String),
}

/// One recorded turn and where it went.
///
/// What: #14808 — `records` are the rows written, one per model request;
/// `record` is the turn as one summed row (what this ledger wrote before
/// #14808), kept for callers that need the turn total. `stored` covers all
/// of `records`: they are appended together or not at all.
/// Test: `a_two_request_turn_writes_one_row_per_request`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnOutcome {
    /// The turn's summed row; not itself written.
    pub record: TurnRecord,
    /// The rows written, one per request; their tokens sum to `record`'s.
    pub records: Vec<TurnRecord>,
    /// Whether they were stored.
    pub stored: Stored,
}

impl TurnOutcome {
    /// Whether the row is on disk; only [`Stored::Written`] counts.
    pub fn written(&self) -> bool {
        self.stored == Stored::Written
    }
}

/// The turns ledger directory under a framework root: `<root>/usage/turns`.
pub fn turns_dir_in(root: &Path) -> PathBuf {
    root.join("usage").join("turns")
}

/// The task id inside a `Task: <id>` stamp; the stamp itself otherwise.
///
/// Test: `a_stamp_yields_its_task_id`.
pub fn task_from_stamp(stamp: &str) -> String {
    let stamp = stamp.trim();
    stamp
        .strip_prefix("Task: ")
        .unwrap_or(stamp)
        .trim()
        .to_string()
}

/// The session's stored [`TurnState`]; `None` when absent or unparseable.
pub fn read_turn_state(root: &Path, session_id: &str) -> Option<TurnState> {
    let text = read_session_record(root, KIND_TURN_STATE, session_id)?;
    serde_json::from_str(&text).ok()
}

/// Store `state` for `session_id`, atomically, reporting every failure.
///
/// Why: `record_session_value` discards its errors; a turn number must know
/// whether it was stored.
/// Test: `a_failed_state_write_never_reuses_the_previous_number`.
pub fn write_turn_state(root: &Path, session_id: &str, state: &TurnState) -> std::io::Result<()> {
    let text = serde_json::to_string(state).map_err(std::io::Error::other)?;
    write_record(root, KIND_TURN_STATE, session_id, &text)
}

/// Store `text` as the `kind` record of `key`, atomically, reporting every failure.
fn write_record(root: &Path, kind: &str, key: &str, text: &str) -> std::io::Result<()> {
    use std::io::Write as _;
    let path = session_record_path_in(root, kind, key).ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "session id is not a safe file name",
        )
    })?;
    crate::core::home_write_fence::check(&path); // #8545
    let dir = path
        .parent()
        .ok_or_else(|| std::io::Error::other("turn state path has no parent"))?;
    std::fs::create_dir_all(dir)?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    tmp.write_all(text.as_bytes())?;
    tmp.persist(&path).map_err(|e| e.error)?;
    Ok(())
}

/// How a turn state is stored; a parameter so a test can make the write fail.
type WriteState = fn(&Path, &str, &TurnState) -> std::io::Result<()>;

/// Where [`retire_turn_state`] keeps a state: `<state path>.spent`.
fn spent_state_path(root: &Path, session_id: &str) -> Option<PathBuf> {
    session_record_path_in(root, KIND_TURN_STATE, session_id).map(|p| p.with_extension("spent"))
}

/// A retired state; it numbers the next prompt and labels agent rows, never a PM row.
fn read_spent_turn_state(root: &Path, session_id: &str) -> Option<TurnState> {
    let text = std::fs::read_to_string(spent_state_path(root, session_id)?).ok()?;
    serde_json::from_str(text.trim()).ok()
}

/// Take the session's state out of `Stop`'s reach after a failed state write.
///
/// Why: a state that could not be updated lets the next `Stop` record its turn
/// a second time (#12897 review MEDIUM).
/// What: renames the state to [`spent_state_path`], which keeps its number for
/// the next prompt and writes no data; if the rename fails, removes the state,
/// which works on a full disk but lets the numbering restart. Best effort.
/// Test: `an_interrupted_turn_is_not_recorded_again_after_a_failed_prompt_write`,
/// `a_failed_stop_mark_never_records_the_turn_twice`.
fn retire_turn_state(root: &Path, session_id: &str) {
    let (Some(path), Some(spent)) = (
        session_record_path_in(root, KIND_TURN_STATE, session_id),
        spent_state_path(root, session_id),
    ) else {
        return;
    };
    crate::core::home_write_fence::check(&spent); // #8545
    if let Err(rename) = std::fs::rename(&path, &spent)
        && let Err(remove) = std::fs::remove_file(&path)
        && remove.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(%rename, %remove, "#12897: turn state not retired");
    }
}

/// Start the session's next PM turn at `UserPromptSubmit`.
///
/// What: turn `n + 1` after a stored (or retired) turn `n`, else `1`; stores
/// the transcript `offset` and `task` with it. When the write fails and the
/// stored turn was never stopped (an interrupted turn), the stored state is
/// retired, so the next `Stop` writes no row rather than a second row for it.
/// Test: `two_prompts_number_n_and_n_plus_one_and_a_new_session_starts_at_one`,
/// `an_interrupted_turn_is_not_recorded_again_after_a_failed_prompt_write`.
pub fn begin_turn(
    root: &Path,
    session_id: &str,
    offset: u64,
    task: Option<String>,
) -> std::io::Result<TurnState> {
    begin_turn_with(root, session_id, offset, task, write_turn_state)
}

/// [`begin_turn`] with the state writer as a parameter.
fn begin_turn_with(
    root: &Path,
    session_id: &str,
    offset: u64,
    task: Option<String>,
    write: WriteState,
) -> std::io::Result<TurnState> {
    let previous = read_turn_state(root, session_id);
    let turn = previous
        .as_ref()
        .map(|s| s.turn)
        .or_else(|| read_spent_turn_state(root, session_id).map(|s| s.turn))
        .map_or(1, |n| n.saturating_add(1));
    let state = TurnState {
        turn,
        offset,
        task,
        stopped: false,
    };
    if let Err(e) = write(root, session_id, &state) {
        // #12897: an unstopped turn n must not be recorded again at the next Stop.
        if previous.is_some_and(|s| !s.stopped) {
            retire_turn_state(root, session_id);
        }
        return Err(e);
    }
    Ok(state)
}

/// The fold start a prompt records: the screened transcript's length, else 0.
///
/// Why: a session's first prompt can arrive before its transcript exists.
/// Test: `two_prompts_number_n_and_n_plus_one_and_a_new_session_starts_at_one`.
pub fn prompt_offset(config_dir: Option<&Path>, transcript_path: Option<&str>) -> u64 {
    transcript_path
        .zip(config_dir)
        .and_then(|(raw, dir)| contained_transcript_path(dir, raw))
        .and_then(|path| std::fs::metadata(path).ok())
        .map_or(0, |meta| meta.len())
}

/// Record the PM turn that just ended at `Stop`.
///
/// What: `None` when the session has no [`TurnState`] (out of scope, see the
/// module doc). An unstopped state gives its turn and task; a state `Stop`
/// already consumed gives turn `0` with [`ERROR_NO_TURN_STATE`], folding only
/// what followed the previous fold. The state is then marked stopped at the
/// fold's end; when that write fails the state is retired, so a second `Stop`
/// writes no row. #14808: the turn is written as one row per request
/// (`request_rows`), every row with the turn's number and task.
/// Test: `a_pm_turn_with_three_tool_calls_writes_one_row_per_message_summing_to_the_turn`,
/// `a_two_request_turn_writes_one_row_per_request`,
/// `a_failed_state_write_never_reuses_the_previous_number`,
/// `a_failed_stop_mark_never_records_the_turn_twice`.
pub fn record_pm_stop(
    root: &Path,
    config_dir: Option<&Path>,
    session_id: &str,
    transcript_path: Option<&str>,
) -> Option<TurnOutcome> {
    record_pm_stop_with(
        root,
        config_dir,
        session_id,
        transcript_path,
        write_turn_state,
    )
}

/// [`record_pm_stop`] with the state writer as a parameter.
fn record_pm_stop_with(
    root: &Path,
    config_dir: Option<&Path>,
    session_id: &str,
    transcript_path: Option<&str>,
    write: WriteState,
) -> Option<TurnOutcome> {
    let state = read_turn_state(root, session_id)?;
    let mut record = TurnRecord::new(session_id, 0, TurnKind::Pm);
    let state_error = state.stopped.then_some(ERROR_NO_TURN_STATE);
    if !state.stopped {
        record.turn = state.turn;
        record.task = state.task.clone();
        // #14808: the stamp is both the requested and the credited task.
        record.requested_task = state.task.clone();
    }
    let (end, requests) = apply_fold(&mut record, config_dir, transcript_path, state.offset, true);
    if record.error.is_none() {
        record.error = state_error.map(str::to_string);
    }
    let stopped = TurnState {
        offset: end.unwrap_or(state.offset),
        stopped: true,
        ..state
    };
    if let Err(e) = write(root, session_id, &stopped) {
        tracing::warn!(error = %e, "#12897: turn state not marked stopped");
        // #12897: a state still readable as unstopped would repeat this turn.
        retire_turn_state(root, session_id);
    }
    // #14808: one row per request, appended together.
    Some(store(root, record, requests))
}

/// Record one unblocked `SubagentStop` of an agent.
///
/// Why: an agent continued after a stop (`SendMessage`, or a stop another hook
/// blocked) stops again on the same transcript; folding from byte 0 each time
/// counted every earlier run again.
/// What: `None` when the parent session has no [`TurnState`], stored or
/// retired. The row's turn
/// is the PM turn current at this stop, not necessarily the dispatching turn.
/// `task` is the binding the stop event carries. The fold starts where this
/// agent's previous written row ended ([`KIND_AGENT_FOLD`]), else at 0; an
/// offset past EOF folds from 0 and marks `truncated`, as the PM fold does. The
/// end is stored only once the row is written, so a row that was not stored is
/// counted by the next one. The caller skips a blocked stop. #14808: the stop
/// is written as one row per request, all stored or none.
/// Test: `an_agent_that_stops_twice_gets_one_incremental_row_per_stop`,
/// `an_agent_row_keeps_the_bound_task_when_the_handback_names_another`,
/// `a_blocked_subagent_stop_writes_no_row_and_the_next_writes_its_rows` (bin),
/// `an_agent_transcript_outside_the_config_dir_is_never_read`.
pub fn record_agent_stop(
    root: &Path,
    config_dir: Option<&Path>,
    session_id: &str,
    agent_id: Option<&str>,
    task: Option<&str>,
    agent_transcript_path: Option<&str>,
) -> Option<TurnOutcome> {
    // #12897: a retired state still names the PM turn an agent stopped in.
    let state =
        read_turn_state(root, session_id).or_else(|| read_spent_turn_state(root, session_id))?;
    let mut record = TurnRecord::new(session_id, state.turn, TurnKind::Agent);
    record.agent_id = agent_id.map(str::to_string);
    record.task = task.map(str::to_string);
    // #14808: the binding is both the requested and the credited task.
    record.requested_task = task.map(str::to_string);
    // #12897: fold only what followed this agent's previous row.
    let key = agent_id.map(|agent| format!("{session_id}-{agent}"));
    let offset = key
        .as_deref()
        .and_then(|key| read_session_record(root, KIND_AGENT_FOLD, key))
        .and_then(|text| text.parse::<u64>().ok())
        .unwrap_or(0);
    let (end, requests) = apply_fold(
        &mut record,
        config_dir,
        agent_transcript_path,
        offset,
        false,
    );
    // #14808: the offset moves only when every request row of this stop is stored.
    let outcome = store(root, record, requests);
    if outcome.written()
        && let (Some(end), Some(key)) = (end, key.as_deref())
        && let Err(e) = write_record(root, KIND_AGENT_FOLD, key, &end.to_string())
    {
        tracing::warn!(error = %e, "#12897: agent fold offset not stored");
    }
    Some(outcome)
}

/// Fold the screened transcript into `record`.
///
/// What: sets the turn's summed tokens and flags on `record`, or its `error`;
/// returns the fold's end offset on success and its per-request folds
/// (#14808), empty on error.
fn apply_fold(
    record: &mut TurnRecord,
    config_dir: Option<&Path>,
    transcript_path: Option<&str>,
    offset: u64,
    skip_sidechain: bool,
) -> (Option<u64>, Vec<RequestFold>) {
    let fold = transcript_path
        .filter(|raw| !raw.trim().is_empty())
        .ok_or(ERROR_NO_TRANSCRIPT)
        .and_then(|raw| {
            config_dir
                .and_then(|dir| contained_transcript_path(dir, raw))
                .ok_or(ERROR_TRANSCRIPT_REFUSED)
        })
        .and_then(|path| {
            fold_turn(&path, offset, skip_sidechain).map_err(|_| ERROR_TRANSCRIPT_UNREADABLE)
        });
    match fold {
        Ok(fold) => {
            record.tokens = fold.tokens;
            record.truncated = fold.truncated;
            record.incomplete = fold.incomplete;
            (Some(fold.end_offset), fold.requests)
        }
        Err(error) => {
            record.error = Some(error.to_string());
            (None, Vec::new())
        }
    }
}

/// The rows to write for one turn: one per request, cloned from `turn`.
///
/// Why: #14808 — the ledger writes one row per model request.
/// What: each row copies `turn`'s ts, session, turn number, kind, agent id,
/// task and error, takes its request's tokens and ids, and carries
/// [`GAP_ATTEMPT_IDS_NOT_EXPOSED`], plus [`GAP_REQUEST_ID_MISSING`] when its
/// line had no `requestId`. `truncated` goes on the first row and
/// `incomplete` on the last, so a count of flagged rows still counts turns.
/// With no request (an error, or no assistant message) it is `turn` alone,
/// with the attempt gap. The rows' tokens sum to `turn.tokens`.
/// Test: `a_two_request_turn_writes_one_row_per_request`,
/// `a_line_without_a_request_id_gets_its_own_row_marked_missing`,
/// `every_hook_row_carries_the_attempt_gap`.
fn request_rows(turn: &TurnRecord, requests: Vec<RequestFold>) -> Vec<TurnRecord> {
    let mut template = turn.clone();
    template.gap = vec![GAP_ATTEMPT_IDS_NOT_EXPOSED.to_string()];
    if requests.is_empty() {
        return vec![template];
    }
    let last = requests.len() - 1;
    requests
        .into_iter()
        .enumerate()
        .map(|(i, request)| {
            let mut row = template.clone();
            row.truncated = turn.truncated && i == 0;
            row.incomplete = turn.incomplete && i == last;
            row.tokens = request.tokens;
            if request.request_id.is_none() {
                row.gap.push(GAP_REQUEST_ID_MISSING.to_string());
            }
            row.request_id = request.request_id;
            row.request_ts = request.request_ts;
            row.model = request.model;
            row.message_id = request.message_id;
            row
        })
        .collect()
}

/// Append the turn's per-request rows to today's day file under `root`.
fn store(root: &Path, record: TurnRecord, requests: Vec<RequestFold>) -> TurnOutcome {
    let records = request_rows(&record, requests);
    let stored = append_turns_bounded(
        &turns_dir_in(root),
        &records,
        TURNS_DAY_CAP_BYTES,
        TURNS_KEEP_DAYS,
    );
    TurnOutcome {
        record,
        records,
        stored,
    }
}

/// Append `record` to `<dir>/<day>.jsonl` within the given bounds.
///
/// What: [`append_turns_bounded`] with one row.
/// Test: `a_full_day_is_not_written_and_reads_as_undercounted`.
pub fn append_turn_bounded(
    dir: &Path,
    record: &TurnRecord,
    day_cap: u64,
    keep_days: usize,
) -> Stored {
    append_turns_bounded(dir, std::slice::from_ref(record), day_cap, keep_days)
}

/// Append all of `records` to the day file of the first row's `ts`, in one write.
///
/// Why: #14808 — a turn is several rows; a day cap reached between them would
/// store part of a turn, and an agent's next stop would write that part again.
/// What: [`append_day_lines`]; both day-full results map to [`Stored::DayFull`]
/// (no row written), an error to [`Stored::Failed`]. An empty slice writes
/// nothing and is [`Stored::Written`].
/// Test: `a_full_day_drops_every_row_of_a_turn`.
pub fn append_turns_bounded(
    dir: &Path,
    records: &[TurnRecord],
    day_cap: u64,
    keep_days: usize,
) -> Stored {
    let Some(first) = records.first() else {
        return Stored::Written;
    };
    match append_day_lines(dir, &first.ts, records, day_cap, keep_days) {
        Ok(OpportunityAppend::Written) => Stored::Written,
        Ok(OpportunityAppend::DayFull | OpportunityAppend::DayFullMarked) => Stored::DayFull,
        Err(e) => Stored::Failed(e.to_string()),
    }
}

#[cfg(test)]
#[path = "turn_ledger_tests.rs"]
mod tests;
