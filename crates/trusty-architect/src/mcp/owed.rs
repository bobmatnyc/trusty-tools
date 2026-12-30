//! Which Codex message is about which task, and which of them still wait for
//! the outcome (#14516).
//!
//! Why: a PM reports the end of a task to the Architect, not to the Codex
//! thread that asked for it. Without a record of who asked, that outcome has no
//! route back, and an acked report is seen by nobody.
//! What: [`record_task`] appends `{id, thread, task, ts}` to
//! `codex-tasks.jsonl`, the thread being the one the message server recorded.
//! No row is ever changed or removed, and a build that does not know the file
//! ignores it. [`linked`] says whether two messages share a thread and a task.
//! [`owed_lines`] is the hook's block: for each thread, the `reply` command that
//! the newest marked PM report on its task still asks for.
//! The mark is `Task: <id> | done`, `| failed` or `| blocked`. After the state
//! word stands the line end, a full stop that ends the line, a colon and any
//! text, or the next `Task:`. Any other text is no mark, such as `| done so far`
//! or `| standing | done`. A progress line with a `| pct:` under 100 is none
//! either: its `done:` names the part that is done.
//! When a task moved to another owner ([`super::owners`]), what its earlier
//! owners asked counts as asked by the new one, so the outcome is owed once.
//! A task that was given up has no owner to answer; its lines stay and say so.
//! A record that cannot be read is reported in the block, never read as empty.
//! Test: `tests/codex_owed.rs`, `tests/codex_wake.rs`.

use std::collections::{BTreeSet, HashMap, HashSet};

use super::codex::is_thread_id;
use super::id_ok;
use super::owners::Owners;
use super::verbs::{stored_replies_where, unix_ts};
use super::wake::check_task_id;
use crate::classify::alerts::iso;
use crate::inbox::cursor::{Inbox, Message, Queue, text_lines};
use crate::inbox::receipt::append_read_back;
use crate::poller::wake_render;
use crate::profiles::odict::{as_str, dict, text};
use crate::pyjson_load::{PyValue, loads};
use crate::pyval::{dumps, get};

/// The record of which message is about which task.
const TASKS: &str = "codex-tasks.jsonl";

/// One message of one thread, and a task it is about.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Row {
    id: String,
    thread: String,
    task: String,
}

impl Row {
    /// `None` for anything [`record_task`] would not have written.
    fn parse(line: &str) -> Option<Self> {
        let v = loads(line).ok()?;
        let field = |k: &str| as_str(get(&v, k)).map(str::to_owned);
        let row = Self {
            id: field("id")?,
            thread: field("thread")?,
            task: field("task")?,
        };
        let ok = id_ok(&row.id)
            && row.id.len() == 12
            && is_thread_id(&row.thread)
            && check_task_id("", &row.task).is_ok();
        ok.then_some(row)
    }
}

/// The distinct rows of the record, oldest first.
#[derive(Default)]
struct Tasks {
    rows: Vec<Row>,
    /// How many lines are no valid row.
    bad: usize,
    /// Whether the last line has no line end, as an interrupted write leaves it.
    torn: bool,
}

impl Tasks {
    /// The tasks on record for message `id` whose asker is `thread` or shares the task with it.
    fn shared(&self, id: &str, thread: &str, owners: &Owners) -> HashSet<&str> {
        self.rows
            .iter()
            .filter(|r| r.id == id && owners.counts_for(&r.task, thread, &r.thread))
            .map(|r| r.task.as_str())
            .collect()
    }

    /// Each row under the thread that gets its outcome now (#14516, criterion 10).
    /// Test: `an_owed_outcome_goes_once_to_the_new_owner`.
    fn redirected(mut self, owners: &Owners) -> Self {
        for r in &mut self.rows {
            let to = owners.receiver(&r.task, &r.thread);
            if to != r.thread {
                r.thread = to.to_owned();
            }
        }
        self
    }
}

/// The tasks on record for message `mid`; a row that cannot be read is an
/// error, for it could be one of them.
/// Test: `a_reply_without_a_task_goes_to_the_new_owner_too`.
pub(super) fn tasks_on_record(inbox: &Inbox, mid: &str) -> Result<BTreeSet<String>, String> {
    let tasks = load(inbox)?;
    if tasks.bad > 0 {
        return Err(format!("{TASKS} has {} unreadable rows", tasks.bad));
    }
    let of = tasks.rows.into_iter().filter(|r| r.id == mid);
    Ok(of.map(|r| r.task).collect())
}

/// The record; empty only when the file does not exist.
fn load(inbox: &Inbox) -> Result<Tasks, String> {
    let bytes = match std::fs::read(inbox.path(TASKS)) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Tasks::default()),
        Err(e) => return Err(format!("{TASKS} cannot be read: {e}")),
    };
    let mut tasks = Tasks {
        torn: bytes.last().is_some_and(|b| *b != b'\n'),
        ..Tasks::default()
    };
    let mut seen = HashSet::new();
    for line in text_lines(&bytes) {
        if line.trim().is_empty() {
            continue;
        }
        match Row::parse(&line) {
            Some(row) if seen.insert(row.clone()) => tasks.rows.push(row),
            Some(_) => {}
            None => tasks.bad += 1,
        }
    }
    Ok(tasks)
}

/// Why: the outcome of `task` must find its way back to the thread that asked.
/// What: appends one row and reads it back; a row already there is not written
/// again. The caller has stored the reply before, so an error loses only the row.
/// Test: `a_reply_with_a_task_keeps_task_message_and_thread_even_when_it_is_not_sent`,
/// `the_same_reply_again_adds_a_missing_task_once`,
/// `a_task_that_cannot_be_recorded_is_reported_and_the_reply_is_kept_and_sent`,
/// `a_row_after_an_interrupted_write_stands_on_its_own_line`.
pub(super) fn record_task(
    inbox: &Inbox,
    mid: &str,
    thread: &str,
    task: &str,
    now: f64,
) -> Result<(), String> {
    let known = load(inbox)?;
    let row = Row {
        id: mid.to_owned(),
        thread: thread.to_owned(),
        task: task.to_owned(),
    };
    if known.rows.contains(&row) {
        return Ok(());
    }
    let json = dict(vec![
        ("id", text(mid)),
        ("thread", text(thread)),
        ("task", text(task)),
        ("ts", text(&iso(now))),
    ]);
    let start = if known.torn { "\n" } else { "" };
    let line = format!("{start}{}\n", dumps(&json, None, false));
    append_read_back(&inbox.path(TASKS), line.as_bytes())
}

/// A stored reply whose claim says that its text may have arrived.
pub(super) struct Sent {
    /// The message it answers.
    pub id: String,
    pub event: String,
    /// The thread its claim names, if any.
    pub to: Option<String>,
    /// The task its claim names: the one it was sent for.
    pub task: Option<String>,
}

/// Why: one result for two messages of one thread and one task is one result.
/// What: the event of the first of `others` that shares a task with `mid` and
/// went to `to`, else of the first that went to another owner of that task;
/// and whether it went to `to`. `task` is the one named now, on record or not.
/// A claim that names its task counts for that task only (#14516); for any
/// other, the tasks on record for its message count. When none does but some
/// row cannot be read, that is an error: the row could be the link.
/// Test: `linked_messages_get_one_text_once`,
/// `an_owner_in_between_counts_for_its_task`,
/// `a_claim_counts_only_for_the_task_it_was_sent_for`,
/// `an_unreadable_task_record_sends_no_second_copy_and_keeps_the_reply`.
pub(super) fn linked(
    inbox: &Inbox,
    mid: &str,
    to: &str,
    task: Option<&str>,
    others: &[Sent],
    owners: &Owners,
) -> Result<Option<(String, bool)>, String> {
    let tasks = load(inbox)?;
    let mut mine = tasks.shared(mid, to, owners);
    mine.extend(task);
    let hit = |s: &&Sent| {
        let about = match &s.task {
            Some(t) => HashSet::from([t.as_str()]),
            None => tasks.shared(&s.id, to, owners),
        };
        // An event without a thread could have gone to this one.
        let got = s.to.as_deref().unwrap_or(to);
        about
            .iter()
            .any(|t| mine.contains(t) && owners.counts_for(t, to, got))
    };
    let is_here = |s: &&Sent| s.to.as_deref().is_none_or(|t| t == to);
    let found = others
        .iter()
        .filter(is_here)
        .find(hit)
        .or_else(|| others.iter().find(hit));
    match found {
        Some(s) => Ok(Some((s.event.clone(), is_here(&s)))),
        None if tasks.bad > 0 => Err(format!("{TASKS} has {} unreadable rows", tasks.bad)),
        None => Ok(None),
    }
}

/// Whether a PM wrote `m`: through the PM queue, or as a `tm-` sender of the
/// message server. A Codex message or an owner-panel row reports no outcome.
fn is_report(m: &Message) -> bool {
    if m.is_mcp() {
        return as_str(m.field("sender")).is_some_and(|s| s.starts_with("tm-"));
    }
    as_str(m.field("source")) != Some(wake_render::SOURCE)
}

/// The part of `text` after each `Task:`, up to the next one or the line end.
fn task_parts(text: &str) -> impl Iterator<Item = &str> {
    text.split('\n').flat_map(|l| l.split("Task:").skip(1))
}

/// Why: PMs send the kind `done` for progress too, so only this form counts.
/// What: `(task, state)` of a [`task_parts`] item that is a mark, as the module doc says.
/// Test: `only_an_explicit_mark_is_owed`.
fn mark(part: &str) -> Option<(&str, &'static str)> {
    let (task, state) = part.split_once('|')?;
    let state = state.trim();
    let (state, said) = state
        .split_once(':')
        .unwrap_or((state.strip_suffix('.').unwrap_or(state), ""));
    // #14516: `done: … | est: … | remaining: … | pct: 50` reports progress.
    let mut pct = said
        .split('|')
        .filter_map(|f| f.trim().strip_prefix("pct:"));
    if pct.any(|p| p.trim().trim_end_matches('.') != "100") {
        return None;
    }
    let state = ["done", "failed", "blocked"]
        .into_iter()
        .find(|s| *s == state)?;
    Some((task.trim(), state))
}

/// Why: the Architect's hook shows on every turn what Codex threads still wait for.
/// What: as the module doc says; no lines when nothing is owed. A failed read is one line.
/// Test: `an_outcome_is_owed_until_a_later_reply_also_after_the_ack`,
/// `what_is_owed_stays_visible_after_the_task_is_given_up`,
/// `an_unreadable_record_is_reported_and_not_read_as_nothing_owed`,
/// `the_hook_block_grows_linearly_with_the_inbox`.
pub(crate) fn owed_lines(inbox: &Inbox, queue: &std::io::Result<Queue>) -> Vec<String> {
    owed(inbox, queue).unwrap_or_else(|why| {
        vec![format!(
            "CODEX REPLIES OWED: not known, {why}; repair it, a thread may be waiting"
        )]
    })
}

/// [`owed_lines`], with the error of a file that cannot be read.
fn owed(inbox: &Inbox, queue: &std::io::Result<Queue>) -> Result<Vec<String>, String> {
    let tasks = load(inbox)?;
    let mut notes = Vec::new();
    if tasks.bad > 0 {
        notes.push(format!(
            "CODEX REPLIES OWED: {} rows of {TASKS} cannot be read; repair them, a thread may be waiting",
            tasks.bad
        ));
    }
    if tasks.rows.is_empty() {
        return Ok(notes);
    }
    let owners = Owners::load(inbox)?;
    let tasks = tasks.redirected(&owners);
    let queue = queue
        .as_ref()
        .map_err(|e| format!("pm-messages.jsonl cannot be read: {e}"))?;
    let asked: HashSet<&str> = tasks.rows.iter().map(|r| r.task.as_str()).collect();
    let names_one = |l: &&String| {
        task_parts(l).any(|p| {
            let id = p.split('|').next().unwrap_or(p);
            asked.contains(id.trim())
        })
    };
    let torn = queue.unreadable.iter().filter(names_one).count();
    if torn > 0 {
        notes.push(format!(
            "CODEX REPLIES OWED: {torn} rows of pm-messages.jsonl that name a task Codex asked for cannot be read; repair them, a thread may be waiting"
        ));
    }
    // The newest mark on a task replaces the earlier ones.
    let mut reports: HashMap<&str, (&Message, &'static str)> = HashMap::new();
    for m in queue.messages.iter().filter(|m| is_report(m)) {
        let Some(PyValue::Str(body)) = m.field("text") else {
            continue;
        };
        for (task, state) in task_parts(body).filter_map(mark) {
            if asked.contains(task) {
                reports.insert(task, (m, state));
            }
        }
    }
    if reports.is_empty() {
        return Ok(notes);
    }
    let waiting: HashSet<&str> = tasks
        .rows
        .iter()
        .filter(|r| reports.contains_key(r.task.as_str()))
        .map(|r| r.id.as_str())
        .collect();
    let mut replied: HashMap<String, f64> = HashMap::new();
    let stored = stored_replies_where(&inbox.path("mcp-replies.jsonl"), |id| waiting.contains(id))
        .map_err(|e| format!("mcp-replies.jsonl cannot be read: {e}"))?;
    for (id, at, _) in stored {
        if let Some(at) = at {
            let last = replied.entry(id).or_insert(at);
            *last = last.max(at);
        }
    }
    // One line for each thread and task; its messages are linked.
    let mut lines: Vec<String> = Vec::new();
    let mut line_of: HashMap<(&str, &str), usize> = HashMap::new();
    for r in &tasks.rows {
        let Some((report, state)) = reports.get(r.task.as_str()) else {
            continue;
        };
        // Times are whole seconds: a reply in the report's own second may be the
        // earlier one, so it clears nothing. Nor does any reply when the report has no time.
        let after = |told: f64| replied.get(&r.id).is_some_and(|at| *at > told);
        if unix_ts(report.field("ts")).is_some_and(after) {
            continue;
        }
        let key = (r.task.as_str(), r.thread.as_str());
        if let Some(i) = line_of.get(&key) {
            lines[*i].push_str(&format!("; the same text to {} closes it too", r.id));
            continue;
        }
        let flag = if *state == "done" { "--done" } else { "--task" };
        line_of.insert(key, lines.len());
        lines.push(format!(
            "{} {state} (PM message {}{}): trusty-architect-mcp reply {} \"<text>\" {flag} {}",
            r.task,
            report.id,
            if owners.get(&r.task).is_some_and(|o| o.thread.is_none()) {
                "; the task was given up and has no owner"
            } else {
                ""
            },
            r.id,
            r.task
        ));
    }
    if !lines.is_empty() {
        notes.push(
            "CODEX REPLIES OWED (a PM reported the outcome and the thread that asked has no later reply; an ack does not clear this)"
                .to_owned(),
        );
        notes.append(&mut lines);
    }
    Ok(notes)
}
