//! Per-turn records: one row per PM turn and per unblocked agent stop (#12897).
//!
//! Why: the owner asked which task each turn served and what it cost. The
//! transcript holds the token counts and the task stamp holds the task, but no
//! store joined the two per turn, so neither `tm` nor the dashboard could show
//! a turn's task and tokens side by side.
//! What: [`TurnRecord`] lines go to a bounded day-file ledger,
//! `<root>/usage/turns/<YYYY-MM-DD>.jsonl`, appended through the opportunity
//! ledger's [`append_day_line`] with this ledger's own [`TURNS_DAY_CAP_BYTES`]
//! and [`TURNS_KEEP_DAYS`]. A PM turn starts at `UserPromptSubmit`
//! ([`begin_turn`] stores the turn number, the transcript byte offset and the
//! task stamp in one [`TurnState`]) and is recorded at `Stop`
//! ([`record_pm_stop`] folds the transcript from that offset to EOF). An agent
//! gets one row per unblocked `SubagentStop` ([`record_agent_stop`]); an agent
//! continued after a stop stops again, so each row folds only what followed the
//! agent's previous row, and its rows sum to the transcript's total. Tokens are
//! summed once per assistant `message.id`, never per line.
//!
//! Scope: only sessions whose `tm hook --turn-task` ran — PM-profile sessions.
//! An Architect-profile session and a separately spawned `claude` process have
//! no [`TurnState`] and get no row.
//!
//! Every failure is fail-open: a refused or unreadable transcript still writes a
//! row with zero tokens and an `error`; an append error or a full day is
//! reported as [`Stored::Failed`] or [`Stored::DayFull`], never as written.
//! Test: the suite in `turn_ledger_tests.rs`.

use std::collections::HashSet;
use std::io::{BufRead as _, Seek as _};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::core::savings_opportunity::{
    OPPORTUNITY_DAY_CAP_BYTES, OPPORTUNITY_KEEP_DAYS, OpportunityAppend, append_day_line,
};
use crate::core::session_record::{
    contained_transcript_path, read_session_record, session_record_path_in,
};
use crate::core::transcript_usage::MessageUsage;

/// Largest a day's turns file may grow before further rows are dropped.
///
/// Why: PM decision for #12897 — the same bound as the sibling opportunity
/// ledger, under its own name so the two can diverge later.
/// Test: `a_full_day_is_not_written_and_reads_as_undercounted`.
pub const TURNS_DAY_CAP_BYTES: u64 = OPPORTUNITY_DAY_CAP_BYTES;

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
    fn add(&mut self, usage: &MessageUsage) {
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
/// Test: `a_record_round_trips_through_the_reader_with_a_null_task`.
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
    /// The task id (`<id>@MMDD` or `<id>`), or `null`.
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
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnOutcome {
    /// The row as built.
    pub record: TurnRecord,
    /// Whether it was stored.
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

/// Start the session's next PM turn at `UserPromptSubmit`.
///
/// What: turn `n + 1` after a stored turn `n`, else `1`; stores the
/// transcript `offset` and `task` with it.
/// Test: `two_prompts_number_n_and_n_plus_one_and_a_new_session_starts_at_one`.
pub fn begin_turn(
    root: &Path,
    session_id: &str,
    offset: u64,
    task: Option<String>,
) -> std::io::Result<TurnState> {
    let turn = read_turn_state(root, session_id).map_or(1, |s| s.turn.saturating_add(1));
    let state = TurnState {
        turn,
        offset,
        task,
        stopped: false,
    };
    write_turn_state(root, session_id, &state)?;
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
/// fold's end (best effort).
/// Test: `a_pm_turn_with_three_tool_calls_writes_one_row_summed_per_message`,
/// `a_failed_state_write_never_reuses_the_previous_number`.
pub fn record_pm_stop(
    root: &Path,
    config_dir: Option<&Path>,
    session_id: &str,
    transcript_path: Option<&str>,
) -> Option<TurnOutcome> {
    let state = read_turn_state(root, session_id)?;
    let mut record = TurnRecord::new(session_id, 0, TurnKind::Pm);
    let state_error = state.stopped.then_some(ERROR_NO_TURN_STATE);
    if !state.stopped {
        record.turn = state.turn;
        record.task = state.task.clone();
    }
    let end = apply_fold(&mut record, config_dir, transcript_path, state.offset, true);
    if record.error.is_none() {
        record.error = state_error.map(str::to_string);
    }
    let stopped = TurnState {
        offset: end.unwrap_or(state.offset),
        stopped: true,
        ..state
    };
    if let Err(e) = write_turn_state(root, session_id, &stopped) {
        tracing::warn!(error = %e, "#12897: turn state not marked stopped");
    }
    Some(store(root, record))
}

/// Record one unblocked `SubagentStop` of an agent.
///
/// Why: an agent continued after a stop (`SendMessage`, or a stop another hook
/// blocked) stops again on the same transcript; folding from byte 0 each time
/// counted every earlier run again.
/// What: `None` when the parent session has no [`TurnState`]. The row's turn
/// is the PM turn current at this stop, not necessarily the dispatching turn.
/// `task` is the binding the stop event carries. The fold starts where this
/// agent's previous written row ended ([`KIND_AGENT_FOLD`]), else at 0; an
/// offset past EOF folds from 0 and marks `truncated`, as the PM fold does. The
/// end is stored only once the row is written, so a row that was not stored is
/// counted by the next one. The caller skips a blocked stop.
/// Test: `an_agent_that_stops_twice_gets_one_incremental_row_per_stop`,
/// `a_blocked_subagent_stop_writes_no_row_and_the_next_writes_one` (bin),
/// `an_agent_transcript_outside_the_config_dir_is_never_read`.
pub fn record_agent_stop(
    root: &Path,
    config_dir: Option<&Path>,
    session_id: &str,
    agent_id: Option<&str>,
    task: Option<&str>,
    agent_transcript_path: Option<&str>,
) -> Option<TurnOutcome> {
    let state = read_turn_state(root, session_id)?;
    let mut record = TurnRecord::new(session_id, state.turn, TurnKind::Agent);
    record.agent_id = agent_id.map(str::to_string);
    record.task = task.map(str::to_string);
    // #12897: fold only what followed this agent's previous row.
    let key = agent_id.map(|agent| format!("{session_id}-{agent}"));
    let offset = key
        .as_deref()
        .and_then(|key| read_session_record(root, KIND_AGENT_FOLD, key))
        .and_then(|text| text.parse::<u64>().ok())
        .unwrap_or(0);
    let end = apply_fold(
        &mut record,
        config_dir,
        agent_transcript_path,
        offset,
        false,
    );
    let outcome = store(root, record);
    if outcome.written()
        && let (Some(end), Some(key)) = (end, key.as_deref())
        && let Err(e) = write_record(root, KIND_AGENT_FOLD, key, &end.to_string())
    {
        tracing::warn!(error = %e, "#12897: agent fold offset not stored");
    }
    Some(outcome)
}

/// Fold the screened transcript into `record`; the fold's end offset on success.
fn apply_fold(
    record: &mut TurnRecord,
    config_dir: Option<&Path>,
    transcript_path: Option<&str>,
    offset: u64,
    skip_sidechain: bool,
) -> Option<u64> {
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
            Some(fold.end_offset)
        }
        Err(error) => {
            record.error = Some(error.to_string());
            None
        }
    }
}

/// Append `record` to today's day file under `root`.
fn store(root: &Path, record: TurnRecord) -> TurnOutcome {
    let stored = append_turn_bounded(
        &turns_dir_in(root),
        &record,
        TURNS_DAY_CAP_BYTES,
        TURNS_KEEP_DAYS,
    );
    TurnOutcome { record, stored }
}

/// Append `record` to `<dir>/<day>.jsonl` within the given bounds.
///
/// What: [`append_day_line`]; both day-full results map to [`Stored::DayFull`],
/// an error to [`Stored::Failed`].
/// Test: `a_full_day_is_not_written_and_reads_as_undercounted`.
pub fn append_turn_bounded(
    dir: &Path,
    record: &TurnRecord,
    day_cap: u64,
    keep_days: usize,
) -> Stored {
    match append_day_line(dir, &record.ts, record, day_cap, keep_days) {
        Ok(OpportunityAppend::Written) => Stored::Written,
        Ok(OpportunityAppend::DayFull | OpportunityAppend::DayFullMarked) => Stored::DayFull,
        Err(e) => Stored::Failed(e.to_string()),
    }
}

/// One transcript fold over a byte range.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TurnFold {
    /// Sums over distinct assistant `message.id`s.
    pub tokens: TurnTokens,
    /// Distinct assistant messages counted.
    pub messages: usize,
    /// Byte offset after the last whole line read.
    pub end_offset: u64,
    /// The fold did not start at `offset`.
    pub truncated: bool,
    /// The last assistant line's `stop_reason` was not `end_turn`, or none was seen.
    pub incomplete: bool,
}

#[derive(Debug, Deserialize)]
struct FoldLine {
    #[serde(default, rename = "isSidechain")]
    is_sidechain: Option<bool>,
    #[serde(default)]
    message: Option<FoldMessage>,
}

#[derive(Debug, Deserialize)]
struct FoldMessage {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    stop_reason: Option<String>,
    #[serde(default)]
    usage: Option<MessageUsage>,
}

/// Fold `transcript` from `offset` to EOF, within [`TURN_FOLD_CAP_BYTES`].
///
/// Test: `a_pm_turn_with_three_tool_calls_writes_one_row_summed_per_message`.
pub fn fold_turn(
    transcript: &Path,
    offset: u64,
    skip_sidechain: bool,
) -> std::io::Result<TurnFold> {
    fold_turn_capped(transcript, offset, TURN_FOLD_CAP_BYTES, skip_sidechain)
}

/// [`fold_turn`] with the cap as a parameter.
///
/// What: an `offset` past EOF (the file was rewritten) folds from 0 and marks
/// `truncated`; a range over `cap` starts `cap` bytes before EOF, drops the
/// partial line there and marks `truncated`. A last line with no newline is
/// still being written: it is neither parsed nor counted in `end_offset`. Lines
/// that do not parse, and `isSidechain` lines when `skip_sidechain`, are
/// skipped. Only an open, stat, seek or read error is an `Err`.
/// Test: `a_turn_larger_than_the_cap_is_marked_truncated`,
/// `tool_result_meta_and_shell_lines_do_not_split_a_turn`.
pub(crate) fn fold_turn_capped(
    transcript: &Path,
    offset: u64,
    cap: u64,
    skip_sidechain: bool,
) -> std::io::Result<TurnFold> {
    let file = std::fs::File::open(transcript)?;
    let len = file.metadata()?.len();
    let mut fold = TurnFold::default();
    let mut start = offset;
    if start > len {
        fold.truncated = true;
        start = 0;
    }
    let mut reader = std::io::BufReader::new(file);
    let mut pos = start;
    let mut buf = Vec::new();
    if len - start > cap {
        fold.truncated = true;
        pos = len - cap;
        reader.seek(std::io::SeekFrom::Start(pos))?;
        pos += reader.read_until(b'\n', &mut buf)? as u64;
    } else {
        reader.seek(std::io::SeekFrom::Start(pos))?;
    }
    let mut seen: HashSet<String> = HashSet::new();
    let mut finished = false;
    loop {
        buf.clear();
        let n = reader.read_until(b'\n', &mut buf)?;
        if n == 0 || buf.last() != Some(&b'\n') {
            break;
        }
        pos += n as u64;
        let Ok(text) = std::str::from_utf8(&buf) else {
            continue;
        };
        if !text.contains("\"usage\"") {
            continue;
        }
        let Ok(line) = serde_json::from_str::<FoldLine>(text.trim_end()) else {
            continue;
        };
        if skip_sidechain && line.is_sidechain == Some(true) {
            continue;
        }
        let Some(message) = line.message else {
            continue;
        };
        let Some(usage) = message.usage else {
            continue;
        };
        finished = message.stop_reason.as_deref() == Some("end_turn");
        if let Some(id) = message.id
            && !seen.insert(id)
        {
            continue;
        }
        fold.tokens.add(&usage);
        fold.messages += 1;
    }
    fold.end_offset = pos;
    fold.incomplete = fold.messages == 0 || !finished;
    Ok(fold)
}

#[cfg(test)]
#[path = "turn_ledger_tests.rs"]
mod tests;
