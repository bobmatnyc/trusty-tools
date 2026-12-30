//! The scheduled runs that found no assignment (#14516, criterion 10).
//!
//! Why: a scheduled run whose task has no owner, or another one, does no work.
//! When it ends quietly, nobody learns that the task stands still.
//! What: [`check_run`] compares the run's thread with the recorded owner. On
//! any other result than "this thread owns it" it appends `{id, task, due,
//! thread, reason, ts}` to `codex-missed-runs.jsonl` and fails. `id` is made of
//! task, due time and thread, so one run has one row however often it is tried.
//! [`clear_run`] appends `{id, cleared}`. No row is changed or removed.
//! [`missed_lines`] is the hook's block: every run that is not cleared.
//! Test: `tests/codex_owner.rs`.

use std::collections::HashSet;
use std::time::Duration;

use super::owners::{Owners, check_thread_id, is_stamp, verb};
use super::wake::check_task_id;
use super::{Deps, id_ok};
use crate::classify::alerts::iso;
use crate::inbox::cursor::{Inbox, text_lines};
use crate::inbox::receipt::append_read_back;
use crate::ledger::store::lock;
use crate::poller::wake_render::{render, take};
use crate::profiles::odict::{as_str, dict, text};
use crate::pyjson_load::{PyValue, loads};
use crate::pystr::collapse_space;
use crate::pyval::{dumps, get};
use crate::writers::Outcome;

/// The record of missed runs.
const MISSED: &str = "codex-missed-runs.jsonl";
/// A holder only appends one row, so a longer wait means a stuck one.
const LOCK_WAIT: Duration = Duration::from_secs(10);
/// The most characters of a reason the hook shows.
const REASON_CHARS: usize = 200;

/// One missed run.
struct Run {
    id: String,
    task: String,
    due: String,
    reason: String,
}

/// The record as read.
#[derive(Default)]
struct Runs {
    /// Each run once, oldest first, cleared ones included.
    runs: Vec<Run>,
    cleared: HashSet<String>,
    /// How many lines are no valid row.
    bad: usize,
    /// Whether the last line has no line end, as an interrupted write leaves it.
    torn: bool,
}

impl Runs {
    fn add(&mut self, line: &str, seen: &mut HashSet<String>) -> Option<()> {
        let v = loads(line).ok()?;
        let field = |k: &str| as_str(get(&v, k)).map(str::to_owned);
        let id = field("id").filter(|id| id_ok(id))?;
        if get(&v, "cleared").is_some() {
            self.cleared.insert(id);
            return Some(());
        }
        let run = Run {
            id,
            task: field("task").filter(|t| check_task_id("", t).is_ok())?,
            due: field("due").filter(|d| is_stamp(d))?,
            reason: field("reason")?,
        };
        if seen.insert(run.id.clone()) {
            self.runs.push(run);
        }
        Some(())
    }
}

/// The record; empty only when the file does not exist.
fn load(inbox: &Inbox) -> Result<Runs, String> {
    let bytes = match std::fs::read(inbox.path(MISSED)) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Runs::default()),
        Err(e) => return Err(format!("{MISSED} cannot be read: {e}")),
    };
    let mut runs = Runs {
        torn: bytes.last().is_some_and(|b| *b != b'\n'),
        ..Runs::default()
    };
    let mut seen = HashSet::new();
    for line in text_lines(&bytes) {
        if !line.trim().is_empty() && runs.add(&line, &mut seen).is_none() {
            runs.bad += 1;
        }
    }
    Ok(runs)
}

/// Appends the row that `make` returns for the record as it is; `None` writes nothing.
fn append(inbox: &Inbox, make: impl FnOnce(&Runs) -> Option<PyValue>) -> Result<bool, String> {
    let _held = lock(&inbox.path("codex-missed-runs.lock"), Some(LOCK_WAIT))
        .map_err(|e| format!("codex-missed-runs.lock: {e}"))?;
    let runs = load(inbox)?;
    let Some(row) = make(&runs) else {
        return Ok(false);
    };
    let start = if runs.torn { "\n" } else { "" };
    let line = format!("{start}{}\n", dumps(&row, None, false));
    append_read_back(&inbox.path(MISSED), line.as_bytes())?;
    Ok(true)
}

/// Why: a scheduled run must know whether the task is still its own, and must
/// never end quietly when it is not.
/// What: `run-check <task> --thread <id> --due <time>`. Exit 0 with the
/// ownership line when `thread` is the owner. Else exit 1 with a plain message,
/// and one row for this run; an owner record that cannot be read counts as a
/// missed run too. A row that cannot be written is said in the message.
/// Test: `a_run_without_an_assignment_fails_and_is_recorded_once`,
/// `a_missed_run_that_cannot_be_recorded_still_fails_loudly`,
/// `two_processes_record_one_missed_run_once`.
pub(super) fn check_run(
    task: &str,
    thread: &str,
    due: &str,
    d: &Deps<'_>,
    inbox: &Inbox,
) -> Outcome {
    verb(run(task, thread, due, d.clock.now_unix(), inbox))
}

fn run(task: &str, thread: &str, due: &str, now: f64, inbox: &Inbox) -> Result<String, String> {
    check_task_id("run-check", task)?;
    check_thread_id(thread)?;
    if !is_stamp(due) {
        return Err(
            "--due must be the run's planned time, such as 2026-01-01T12:00:00Z".to_owned(),
        );
    }
    let reason = match Owners::load(inbox) {
        Err(why) => format!("the owner is not known: {why}"),
        Ok(owners) => match owners.get(task) {
            Some(o) if o.is_owned_by(thread) => {
                return Ok(format!(
                    "{task}: owner {thread}, generation {}, since {}",
                    o.generation, o.since
                ));
            }
            // #14516: a task that was given up waits for a claim or for the Architect.
            Some(o) if o.thread.is_none() => format!(
                "no owner is recorded, it was given up at generation {}",
                o.generation
            ),
            Some(o) => format!("another thread owns it at generation {}", o.generation),
            None => "no owner is recorded".to_owned(),
        },
    };
    let key = format!("{task} {due} {thread}");
    let id = take(&crate::sha1::sha1_hex(key.as_bytes()), 12);
    let wrote = append(inbox, |runs| {
        let known = runs.runs.iter().any(|r| r.id == id);
        (!known).then(|| {
            dict(vec![
                ("id", text(&id)),
                ("task", text(task)),
                ("due", text(due)),
                ("thread", text(thread)),
                ("reason", text(&reason)),
                ("ts", text(&iso(now))),
            ])
        })
    });
    let noted = match wrote {
        Ok(true) => format!("recorded as missed run {id}"),
        Ok(false) => format!("already recorded as missed run {id}"),
        Err(why) => format!("the missed run could NOT be recorded: {why}"),
    };
    Err(format!(
        "the run of {task} due {due} must not start: {reason}; {noted}"
    ))
}

/// Why: the hook shows a missed run until the Architect has dealt with it.
/// What: `run-clear <id>` appends one row; a run cleared before writes nothing.
/// Test: `a_missed_run_shows_in_the_hook_until_it_is_cleared`.
pub(super) fn clear_run(id: &str, d: &Deps<'_>, inbox: &Inbox) -> Outcome {
    let now = d.clock.now_unix();
    let mut known = false;
    let wrote = append(inbox, |runs| {
        known = runs.runs.iter().any(|r| r.id == id);
        (known && !runs.cleared.contains(id))
            .then(|| dict(vec![("id", text(id)), ("cleared", text(&iso(now)))]))
    });
    verb(match wrote {
        Ok(true) => Ok(format!("cleared missed run {id}")),
        Ok(false) if known => Ok(format!("missed run {id} was already cleared")),
        Ok(false) => Err(format!("no missed run {}", crate::pystr::py_repr(id))),
        Err(why) => Err(format!("missed run {id} is not cleared: {why}")),
    })
}

/// Why: the Architect's hook must show on every turn that a run did no work.
/// What: one line for each run that is not cleared; none when there is none.
/// A file or row that cannot be read is a line too.
/// Test: `a_missed_run_shows_in_the_hook_until_it_is_cleared`,
/// `the_hook_block_grows_linearly_with_the_missed_runs`.
pub(crate) fn missed_lines(inbox: &Inbox) -> Vec<String> {
    let runs = match load(inbox) {
        Ok(r) => r,
        Err(why) => return vec![format!("MISSED RUNS: not known, {why}; repair it")],
    };
    let mut lines = Vec::new();
    if runs.bad > 0 {
        lines.push(format!(
            "MISSED RUNS: {} rows of {MISSED} cannot be read; repair them, a run may be missed",
            runs.bad
        ));
    }
    let open: Vec<&Run> = runs
        .runs
        .iter()
        .filter(|r| !runs.cleared.contains(&r.id))
        .collect();
    if !open.is_empty() {
        lines.push("MISSED RUNS (a scheduled run found no assignment and did no work; when dealt with: trusty-architect-mcp run-clear <id>)".to_owned());
    }
    lines.extend(open.iter().map(|r| {
        let reason = take(&collapse_space(&render(&r.reason)), REASON_CHARS);
        format!("{} {} due {}: {reason}", r.id, r.task, r.due)
    }));
    lines
}
