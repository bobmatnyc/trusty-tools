//! `GET /api/console/assistants/{id}/handoffs` — an instance's delegated
//! tasks, read from its handoff ledger (#12453).
//!
//! Why: the Trusty Assistants page shows what an instance handed to tm or tc
//! with `ta handoff`. `ta` owns the ledger; the console only reads it. `ta`'s
//! own `Ledger` takes an exclusive lock and fails on the first bad line, which
//! is right for the writer and wrong for a page: the console reads without a
//! lock, skips a bad line and counts it, so the skip is never silent. The
//! console has no Cargo edge on trusty-assistants (ruling Df0), so the record
//! shape and the fold are mirrored here and pinned by
//! `tests::the_ledger_mirror_matches_the_source`.
//! What: [`read_ledger`] folds `<home>/stores/handoffs.jsonl` per key, newest
//! first; [`handoffs_handler`] serves it with the instance validation and
//! error contract of `/turns`.
//! Test: `tests/assistants_handoffs.rs`, `tests::a_task_title_is_cut_on_a_char_boundary`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use axum::Json;
use axum::extract::{Path as AxumPath, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tracing::warn;

use super::InstanceId;
use super::routes::{blocking, error, instances_or_500, unknown_instance};
use super::turns::{STORES_DIR, read_window};
use crate::server::AppState;

/// The ledger's file name (`handoff/ledger.rs` `LEDGER_FILE`).
/// Test: `tests::the_ledger_mirror_matches_the_source`.
pub const LEDGER_FILE: &str = "handoffs.jsonl";

/// The record version `ta` writes (`handoff/ledger.rs` `LEDGER_RECORD_VERSION`).
/// Test: `tests::the_ledger_mirror_matches_the_source`.
pub const LEDGER_RECORD_VERSION: u32 = 1;

/// Most bytes one request reads from the end of a ledger: 4 MiB, as for the
/// turn log. A completion whose intent lies before the window is ignored,
/// and the response says `truncated`.
pub const LEDGER_WINDOW_BYTES: u64 = 4 * 1024 * 1024;

/// Longest task title served, in characters.
///
/// Why: #12453 open decision D6 — the title's shape is not settled, so the
/// whole rule lives in this constant and [`task_title`].
pub const TITLE_MAX_CHARS: usize = 60;

/// Where a handoff went (`handoff/mod.rs` `Target`).
///
/// Test: `tests::the_ledger_mirror_matches_the_source`,
/// `handoffs_serves_an_architect_target` (`tests/assistants_handoffs.rs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Harness {
    /// trusty-mpm.
    Tm,
    /// trusty-code.
    Tc,
    /// The Architect.
    // #12453 M22: `ta approve` hands off to the Architect; mirror it so the
    // fold keeps that record instead of skipping it.
    Architect,
}

/// A completion's outcome tag (`handoff/ledger.rs` `Outcome`); its other
/// fields are not served, so they are not read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum DoneOutcome {
    Dispatched,
    Failed,
    OutcomeUnknown,
}

/// A completion's `result` object.
#[derive(Debug, Deserialize)]
struct DoneResult {
    outcome: DoneOutcome,
}

/// One ledger line (`handoff/ledger.rs` `LedgerRecord`), the fields served.
#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum LedgerRecord {
    Intent {
        v: u32,
        key: String,
        at: String,
        target: Harness,
        task: String,
    },
    Done {
        v: u32,
        key: String,
        result: DoneResult,
    },
    /// #12453: the user marked the key's delegation dealt with. The console
    /// serves dispatch state only, so it parses the line and changes nothing.
    Resolved { v: u32 },
    /// #12797: the owner asked the target to stop the key's work. Parsed so
    /// the line is not skipped as bad; the console serves dispatch state only.
    CancelIntent { v: u32 },
    /// #12797: the target stopped the work. Parsed and ignored, as above.
    Cancelled { v: u32 },
    /// #12797: the finished turn's text, written before it is posted. Parsed
    /// and ignored.
    NotifyIntent { v: u32 },
    /// #12797: the finished turn was posted. Parsed and ignored.
    Notified { v: u32 },
}

/// The two fields read back from a line that is not a valid record (#12453).
#[derive(Debug, Deserialize)]
struct LooseRecord {
    kind: String,
    key: String,
}

impl LedgerRecord {
    fn version(&self) -> u32 {
        match self {
            Self::Intent { v, .. }
            | Self::Done { v, .. }
            | Self::Resolved { v }
            | Self::CancelIntent { v }
            | Self::Cancelled { v }
            | Self::NotifyIntent { v }
            | Self::Notified { v } => *v,
        }
    }
}

/// A task's state as the console serves it: dispatch state only. A harness's
/// `running`/`finished` needs a harness read and is not served here (#12453).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskOutcome {
    /// An open intent that is the ledger's last line: `ta` may still hold its
    /// lock for this handoff. An earlier open intent reads `OutcomeUnknown`.
    Pending,
    /// The target accepted the work.
    Dispatched,
    /// The target refused, or nothing was sent.
    Failed,
    /// The work may or may not have been dispatched.
    OutcomeUnknown,
}

impl From<DoneOutcome> for TaskOutcome {
    fn from(o: DoneOutcome) -> Self {
        match o {
            DoneOutcome::Dispatched => Self::Dispatched,
            DoneOutcome::Failed => Self::Failed,
            DoneOutcome::OutcomeUnknown => Self::OutcomeUnknown,
        }
    }
}

/// One delegated task: one ledger key, folded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Task {
    /// The handoff key.
    pub key: String,
    /// The target of the key's first intent.
    pub harness: Harness,
    /// The time of the key's first intent.
    pub at: String,
    /// The latest state.
    pub outcome: TaskOutcome,
    /// The first intent's task text, cut by [`task_title`].
    pub title: String,
}

/// One ledger, folded, with the counts that make a skip visible.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HandoffList {
    /// One task per key, newest first intent first.
    pub tasks: Vec<Task>,
    /// Lines inside the window that are not a version-1 record.
    pub skipped: usize,
    /// The ledger was longer than [`LEDGER_WINDOW_BYTES`].
    pub truncated: bool,
}

/// `<home>/stores/handoffs.jsonl`. Touches no filesystem.
pub fn ledger_path(home: &Path) -> PathBuf {
    home.join(STORES_DIR).join(LEDGER_FILE)
}

/// The task text cut to [`TITLE_MAX_CHARS`] characters, never mid-character.
/// Test: `tests::a_task_title_is_cut_on_a_char_boundary`.
pub fn task_title(task: &str) -> String {
    task.chars().take(TITLE_MAX_CHARS).collect()
}

/// The folded ledger at `path`, or `None` when the file is absent.
///
/// What: reads at most [`LEDGER_WINDOW_BYTES`] from the end (bounded and
/// FIFO-safe, as for the turn log), then folds the lines as `ta`'s
/// `Ledger::entries` does: a key's harness, time and title come from its
/// first intent; its outcome is its latest completion, or, when an intent is
/// its latest record, [`TaskOutcome::OutcomeUnknown`] — except an intent that
/// is the file's last line, which reads [`TaskOutcome::Pending`] because `ta`
/// may still hold the lock for it. A completion with no intent before it is
/// ignored. A line that is not a version-1 record adds one to `skipped`,
/// including a last line `ta` is appending; when such a line still names
/// `"kind":"done"` and a known key, that task reads
/// [`TaskOutcome::OutcomeUnknown`].
///
/// # Errors
///
/// An I/O failure other than the file's absence, or a non-regular file.
/// Test: `handoffs_intent_only_reads_pending`,
/// `handoffs_an_open_intent_before_the_last_record_is_outcome_unknown`,
/// `handoffs_an_unreadable_done_for_a_known_key_is_outcome_unknown`,
/// `handoffs_lists_two_keys_newest_first`,
/// `handoffs_skips_and_counts_a_malformed_line` (`tests/assistants_handoffs.rs`).
pub fn read_ledger(path: &Path) -> std::io::Result<Option<HandoffList>> {
    let Some(read) = read_window(path, LEDGER_WINDOW_BYTES, "the handoff ledger")? else {
        return Ok(None);
    };
    let mut list = fold(&read.body);
    list.truncated = read.truncated;
    Ok(Some(list))
}

/// Fold whole lines; the empty segment after a final newline is not a line.
fn fold(raw: &[u8]) -> HandoffList {
    let mut list = HandoffList::default();
    if raw.is_empty() {
        return list;
    }
    let body = raw.strip_suffix(b"\n").unwrap_or(raw);
    // Tasks in first-intent order; the ledger is append-only, so file order
    // is time order without trusting the `at` strings.
    let mut by_key: HashMap<String, usize> = HashMap::new();
    let mut lines = body.split(|b| *b == b'\n').peekable();
    while let Some(line) = lines.next() {
        // #12453 (critic HIGH): `ta` holds one exclusive lock per handoff, so
        // only the file's last record can be an intent still in flight; an
        // earlier open intent was abandoned and reads `outcome_unknown`, as
        // `ta`'s `Ledger::entries` reads it.
        let open = if lines.peek().is_none() {
            TaskOutcome::Pending
        } else {
            TaskOutcome::OutcomeUnknown
        };
        let text = std::str::from_utf8(line).ok();
        let record = text
            .and_then(|text| serde_json::from_str::<LedgerRecord>(text).ok())
            .filter(|r| r.version() == LEDGER_RECORD_VERSION);
        match record {
            None => {
                list.skipped += 1;
                // #12453 (critic MEDIUM): an unreadable completion for a known
                // key must not leave the task reading as progress.
                let loose = text.and_then(|t| serde_json::from_str::<LooseRecord>(t).ok());
                if let Some(LooseRecord { kind, key }) = loose
                    && kind == "done"
                    && let Some(&i) = by_key.get(&key)
                {
                    list.tasks[i].outcome = TaskOutcome::OutcomeUnknown;
                }
            }
            Some(LedgerRecord::Intent {
                key,
                at,
                target,
                task,
                ..
            }) => match by_key.get(&key) {
                Some(&i) => list.tasks[i].outcome = open,
                None => {
                    by_key.insert(key.clone(), list.tasks.len());
                    list.tasks.push(Task {
                        key,
                        harness: target,
                        at,
                        outcome: open,
                        title: task_title(&task),
                    });
                }
            },
            Some(LedgerRecord::Done { key, result, .. }) => {
                if let Some(&i) = by_key.get(&key) {
                    list.tasks[i].outcome = result.outcome.into();
                }
            }
            Some(
                LedgerRecord::Resolved { .. }
                | LedgerRecord::CancelIntent { .. }
                | LedgerRecord::Cancelled { .. }
                | LedgerRecord::NotifyIntent { .. }
                | LedgerRecord::Notified { .. },
            ) => {}
        }
    }
    list.tasks.reverse();
    list
}

/// `GET /api/console/assistants/{id}/handoffs` — the instance's delegated tasks.
///
/// #14320: the route is behind `write_guard::require_owner_access`.
/// What: the id is validated, and an id `ta list` does not name refused,
/// exactly as `/turns` does (`400` naming the rule, `404` with `available`).
/// No ledger is `200 {"state":"unavailable","reason":"no handoff ledger"}`.
/// Skipped lines and no task is `200 {"state":"incomplete","reason","skipped","truncated"}`.
/// Otherwise `200 {"state":"ok","skipped","truncated","tasks"}` with
/// `tasks` from [`read_ledger`]; an outcome is dispatch state only
/// ([`TaskOutcome`]), never a harness's run state. A ledger path that is not
/// a regular file is a `500` whose body names no path.
/// Test: `handoffs_without_a_ledger_is_unavailable`,
/// `handoffs_on_an_empty_ledger_is_ok_and_empty`,
/// `handoffs_with_only_malformed_lines_is_incomplete`,
/// `handoffs_outcomes_are_dispatch_states_only`,
/// `handoffs_for_an_unknown_id_is_the_turns_error`,
/// `handoffs_never_returns_another_instances_ledger` (`tests/assistants_handoffs.rs`).
pub async fn handoffs_handler(
    State(state): State<AppState>,
    AxumPath(raw_id): AxumPath<String>,
) -> Response {
    // #12453: validate before any filesystem access, as `/turns` does.
    let id = match InstanceId::parse(&raw_id) {
        Ok(id) => id,
        Err(reason) => return error(StatusCode::BAD_REQUEST, reason),
    };
    let root = match state.assistants_root() {
        Ok(root) => root,
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, e),
    };
    let work_id = id.clone();
    let read = blocking(move || {
        let available = instances_or_500(&root)?;
        if !available.contains(&work_id) {
            return Err(unknown_instance(&work_id, &available));
        }
        let ledger = ledger_path(&root.join(work_id.as_str()));
        read_ledger(&ledger).map_err(|e| {
            warn!(ledger = %ledger.display(), error = %e, "assistants: cannot read the handoff ledger");
            error(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("cannot read the handoff ledger: {e}"),
            )
        })
    })
    .await;
    let list = match read {
        Ok(Some(list)) => list,
        Ok(None) => {
            return Json(json!({ "state": "unavailable", "reason": "no handoff ledger" }))
                .into_response();
        }
        Err(resp) => return resp,
    };
    if list.skipped > 0 {
        warn!(
            instance = id.as_str(),
            skipped = list.skipped,
            "assistants: skipped malformed handoff-ledger lines"
        );
    }
    if list.tasks.is_empty() && list.skipped > 0 {
        // #12453 (Architect 09:52Z): only bad lines is not an empty list.
        return Json(json!({
            "state": "incomplete",
            "reason": "no readable handoff records",
            "skipped": list.skipped,
            "truncated": list.truncated,
        }))
        .into_response();
    }
    Json(json!({
        "state": "ok",
        "skipped": list.skipped,
        "truncated": list.truncated,
        "tasks": list.tasks,
    }))
    .into_response()
}
