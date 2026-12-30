//! Which Codex thread owns a task (#14516, criterion 10).
//!
//! Why: two threads that asked for one task could both do the work. With one
//! owner on record, exactly one thread is in charge of it. Who owns a task says
//! nothing about replies: each goes to the thread that asked ([`super::route`]).
//! What: `codex-owners.json` maps a task id to `{thread, generation, since,
//! earlier}`; `earlier` lists the former owners, each with its generation,
//! `since` and `until`. Every write replaces the file whole (fsync, rename)
//! under the exclusive lock on `codex-push.lock`, so a crash
//! leaves the old record or the new one. Nothing removes an entry.
//! [`claim`] and [`release`] are the message server's: the first thread wins,
//! and the owner itself can give its task up. [`hand_over`] and [`import`] are
//! commands of the Architect and no tools of the server. Nothing else moves a
//! task, however long its owner is silent.
//! A task given up keeps its entry: `thread` is null, `generation` is the last
//! one used, and `earlier` ends with the thread that gave it up. A build that
//! does not know this form reads it as an entry it does not understand.
//! No file means that no task has an owner. A file that cannot be read, or that
//! holds one entry this build does not understand, is an error for every task,
//! never "no owner".
//! Test: `tests/codex_owner.rs`.

use std::collections::HashMap;
use std::ops::ControlFlow;

use super::Deps;
use super::codex::is_thread_id;
use super::id_ok;
use super::tools::ToolFail;
use super::verbs::unix_ts;
use super::wake::{LOCK_WAIT, check_task_id};
use crate::classify::alerts::iso;
use crate::inbox::cursor::Inbox;
use crate::inbox::lines::scan_text_lines;
use crate::ledger::store::{FlockGuard, lock, write_atomic};
use crate::profiles::odict::{as_str, dict, pairs, set, text};
use crate::pyjson_load::{PyInt, PyValue, loads};
use crate::pyval::{dumps, get};
use crate::writers::{Outcome, outcome};

/// The ownership record.
const OWNERS: &str = "codex-owners.json";

/// The record of one task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Owner {
    /// `None` when the last owner gave the task up.
    pub thread: Option<String>,
    /// 1 for the first owner; each new owner adds 1. Without an owner, the last one used.
    pub generation: i64,
    /// When this thread became the owner, or when the last one gave the task up.
    pub since: String,
    /// The threads that owned the task before, oldest first.
    earlier: Vec<String>,
}

impl Owner {
    /// `None` for an entry that no writer here makes.
    fn parse(v: &PyValue) -> Option<Self> {
        let given_up = matches!(get(v, "thread"), Some(PyValue::Null));
        let thread = if given_up { None } else { Some(thread_of(v)?) };
        let (generation, since) = term(v)?;
        let PyValue::List(rows) = get(v, "earlier")? else {
            return None;
        };
        let mut earlier = Vec::new();
        let mut last = 0;
        for row in rows {
            let (thread, (older, _)) = (thread_of(row)?, term(row)?);
            as_str(get(row, "until"))?;
            if older <= last {
                return None;
            }
            last = older;
            earlier.push(thread);
        }
        // The last generation used is the current owner's, or that of who gave the task up.
        let whole = if given_up {
            last == generation
        } else {
            last < generation
        };
        if !whole {
            return None;
        }
        Some(Self {
            thread,
            generation,
            since,
            earlier,
        })
    }

    /// Whether `thread` owns the task now.
    pub(super) fn is_owned_by(&self, thread: &str) -> bool {
        self.thread.as_deref() == Some(thread)
    }

    /// Whether the task has no owner because `thread` gave it up.
    pub(super) fn given_up_by(&self, thread: &str) -> bool {
        self.thread.is_none() && self.earlier.last().is_some_and(|t| t == thread)
    }
}

/// `thread` of an entry or of one of its earlier owners.
fn thread_of(v: &PyValue) -> Option<String> {
    let thread = as_str(get(v, "thread")).filter(|t| is_thread_id(t))?;
    Some(thread.to_owned())
}

/// `generation` and `since` of an entry or of one of its earlier owners.
fn term(v: &PyValue) -> Option<(i64, String)> {
    let generation = match get(v, "generation") {
        Some(PyValue::Int(PyInt::Small(n))) if (1..i64::MAX).contains(n) => *n,
        _ => return None,
    };
    let since = as_str(get(v, "since")).filter(|s| is_since(s))?;
    Some((generation, since.to_owned()))
}

/// Whether `s` is `2026-01-01T12:00:00Z`, exactly.
pub(super) fn is_stamp(s: &str) -> bool {
    unix_ts(Some(&text(s))).is_some_and(|t| iso(t) == s)
}

/// Whether `s` is a stamp or a date such as `2026-01-01`, as a record kept by hand may have.
fn is_since(s: &str) -> bool {
    is_stamp(s) || is_stamp(&format!("{s}T00:00:00Z"))
}

/// The whole record as read.
pub(super) struct Owners {
    raw: PyValue,
    by_task: HashMap<String, Owner>,
}

impl Owners {
    /// Why: "no owner" must be a fact, never the result of a failed read.
    /// What: an empty record only when the file does not exist; the error
    /// names the file for anything unreadable, cut or not understood.
    /// Test: `an_unreadable_record_is_never_no_owner`.
    pub(super) fn load(inbox: &Inbox) -> Result<Self, String> {
        let bad = |why: String| format!("{OWNERS} {why}; repair it, then run this again");
        let raw = match std::fs::read(inbox.path(OWNERS)) {
            Ok(b) => String::from_utf8(b)
                .map_err(|_| bad("is not UTF-8".to_owned()))
                .and_then(|t| {
                    loads(&t).map_err(|e| bad(format!("is malformed: {}", e.py_str())))
                })?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => dict(Vec::new()),
            Err(e) => return Err(bad(format!("cannot be read: {e}"))),
        };
        let rows = pairs(&raw).ok_or_else(|| bad("is malformed: not an object".to_owned()))?;
        let mut by_task = HashMap::new();
        for (task, v) in rows {
            let owner = check_task_id("", task).ok().and_then(|()| Owner::parse(v));
            let owner = owner
                .ok_or_else(|| bad("is malformed: an entry cannot be understood".to_owned()))?;
            by_task.insert(task.clone(), owner);
        }
        Ok(Self { raw, by_task })
    }

    pub(super) fn get(&self, task: &str) -> Option<&Owner> {
        self.by_task.get(task)
    }

    /// The rows of the earlier owners of `task`, as recorded.
    fn earlier_rows(&self, task: &str) -> Vec<PyValue> {
        match get(&self.raw, task).and_then(|e| get(e, "earlier")) {
            Some(PyValue::List(rows)) => rows.clone(),
            _ => Vec::new(),
        }
    }

    /// [`Self::earlier_rows`] and the owner that loses `task` at `until`, if it has one.
    fn earlier_with_owner(&self, task: &str, until: &str) -> Vec<PyValue> {
        let mut earlier = self.earlier_rows(task);
        if let Some((o, thread)) = self.get(task).and_then(|o| Some((o, o.thread.as_deref()?))) {
            earlier.push(dict(vec![
                ("thread", text(thread)),
                ("generation", PyValue::Int(PyInt::Small(o.generation))),
                ("since", text(&o.since)),
                ("until", text(until)),
            ]));
        }
        earlier
    }

    /// Records `thread`, or nobody, as the owner of `task` and saves the file.
    fn save(
        mut self,
        inbox: &Inbox,
        task: &str,
        now: (Option<&str>, i64, &str),
        earlier: Vec<PyValue>,
    ) -> Result<(), String> {
        let (thread, generation, since) = now;
        let entry = dict(vec![
            ("thread", thread.map_or(PyValue::Null, text)),
            ("generation", PyValue::Int(PyInt::Small(generation))),
            ("since", text(since)),
            ("earlier", PyValue::List(earlier)),
        ]);
        set(&mut self.raw, task, entry);
        let body = dumps(&self.raw, Some(1), true) + "\n";
        // Not "nothing changed": the rename may have happened before the error.
        write_atomic(&inbox.path(OWNERS), body).map_err(|e| {
            format!("the owner of {task} could not be recorded ({e}); run the same command again")
        })
    }
}

/// The one line that tells who owns `task`.
fn line(task: &str, owner: Option<&Owner>) -> String {
    let Some(o) = owner else {
        return format!("{task}: no owner");
    };
    let (generation, since) = (o.generation, &o.since);
    match &o.thread {
        Some(t) => format!("{task}: owner {t}, generation {generation}, since {since}"),
        None => format!("{task}: no owner, given up at generation {generation}, since {since}"),
    }
}

/// The writers' lock, shared with [`super::wake`] and [`super::route`].
pub(super) fn locked(inbox: &Inbox) -> Result<FlockGuard, String> {
    lock(&inbox.path("codex-push.lock"), Some(LOCK_WAIT))
        .map_err(|e| format!("codex-push.lock: {e}; run this again"))
}

/// Why: only a thread the message server has seen can be reached and be told apart.
/// What: an error unless `codex-threads.jsonl` has a row of the server for
/// `thread`. A row with a `ts` was linked by hand and does not count.
/// Test: `only_a_thread_the_server_recorded_can_own_a_task`,
/// `an_unreadable_thread_record_refuses_every_change`.
pub(super) fn check_recorded(inbox: &Inbox, thread: &str) -> Result<(), String> {
    const THREADS: &str = "codex-threads.jsonl";
    let unknown = || {
        Err(format!(
            "the message server has not recorded the thread {thread}; it must send a message first"
        ))
    };
    let by_server = |row: &PyValue| {
        as_str(get(row, "thread")) == Some(thread)
            && as_str(get(row, "id")).is_some_and(id_ok)
            && get(row, "ts").is_none()
    };
    // ar-Tpx: one line at a time, and none parsed after a match. The rest is
    // still read: a read error anywhere was the answer when the file was read whole.
    let mut found = false;
    let read = scan_text_lines(&inbox.path(THREADS), |l| {
        found = found || loads(l).is_ok_and(|row| by_server(&row));
        ControlFlow::<()>::Continue(())
    });
    match read {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => unknown(),
        Err(e) => Err(format!("{THREADS} cannot be read: {e}")),
        Ok(_) if found => Ok(()),
        Ok(_) => unknown(),
    }
}

/// `Err` unless `thread` has the shape of a Codex thread id.
pub(super) fn check_thread_id(thread: &str) -> Result<(), String> {
    if is_thread_id(thread) {
        return Ok(());
    }
    Err("the thread id must be a lowercase uuid".to_owned())
}

/// The recorded owner of `task`, as [`line`] tells it.
/// Test: `a_lookup_tells_the_owner_by_command_and_by_server`.
fn look_up(inbox: &Inbox, task: &str) -> Result<String, String> {
    check_task_id("owner", task)?;
    Ok(line(task, Owners::load(inbox)?.get(task)))
}

/// Why: when two threads want one task, the first has it and the other knows.
/// What: records `thread` as the owner when `task` has none, with generation 1,
/// or the next one when the last owner gave the task up. The owner itself gets
/// the same answer again and nothing is written. Another thread is refused, and
/// so is a `generation` that is neither the current one nor the one a claim makes.
/// Test: `the_first_claim_wins_and_the_second_changes_nothing`,
/// `two_processes_claiming_at_once_make_one_owner`,
/// `a_claim_with_an_older_generation_is_refused`,
/// `a_task_given_up_gets_its_next_owner_at_the_next_generation`.
fn claim(
    inbox: &Inbox,
    task: &str,
    thread: &str,
    generation: Option<i64>,
    now: f64,
) -> Result<String, String> {
    check_task_id("claim", task)?;
    check_thread_id(thread)?;
    check_recorded(inbox, thread)?;
    let _held = locked(inbox)?;
    let owners = Owners::load(inbox)?;
    let current = owners.get(task);
    let held = current.filter(|o| o.thread.is_some());
    if let Some(o) = held.filter(|o| !o.is_owned_by(thread)) {
        return Err(format!(
            "{task} has an owner, another thread at generation {}; nothing was changed",
            o.generation
        ));
    }
    // A generation above 1 without a record means that the record was lost.
    let at = match (current, held) {
        (_, Some(o)) => o.generation,
        (Some(o), None) => o.generation + 1,
        (None, None) => 1,
    };
    if let Some(g) = generation.filter(|g| *g != at) {
        let is = held.map_or("a claim now makes", |_| "the current one is");
        return Err(format!(
            "generation {g} is not valid for {task}: {is} generation {at}; nothing was changed"
        ));
    }
    if held.is_some() {
        return Ok(line(task, held));
    }
    let since = iso(now);
    let earlier = owners.earlier_rows(task);
    owners.save(inbox, task, (Some(thread), at, &since), earlier)?;
    look_up(inbox, task)
}

/// Why: a thread that cannot go on with its task says so, and another can have it.
/// What: takes the owner `thread` off `task` when `generation` is the current
/// one; the generation stays on record as used. The thread that gave the task up
/// gets the same answer again and nothing is written. Any other thread or
/// generation is refused. A second read under the lock makes the answer.
/// Test: `the_owner_gives_its_task_up_once`,
/// `only_the_owner_with_the_current_generation_can_give_a_task_up`,
/// `a_release_killed_at_any_moment_gives_the_task_up_once`.
fn release(
    inbox: &Inbox,
    task: &str,
    thread: &str,
    generation: i64,
    now: f64,
) -> Result<String, String> {
    check_task_id("release", task)?;
    check_thread_id(thread)?;
    let _held = locked(inbox)?;
    let owners = Owners::load(inbox)?;
    let current = owners.get(task);
    if let Some(o) = current.filter(|o| o.given_up_by(thread) && o.generation == generation) {
        return Ok(line(task, Some(o)));
    }
    let Some(o) = current.filter(|o| o.thread.is_some()) else {
        return Err(format!("{task} has no owner; nothing was changed"));
    };
    if !o.is_owned_by(thread) {
        return Err(format!(
            "another thread owns {task} at generation {}; nothing was changed",
            o.generation
        ));
    }
    if o.generation != generation {
        return Err(format!(
            "{task} is at generation {}, not {generation}; nothing was changed",
            o.generation
        ));
    }
    let since = iso(now);
    let earlier = owners.earlier_with_owner(task, &since);
    owners.save(inbox, task, (None, generation, &since), earlier)?;
    look_up(inbox, task)
}

/// Why: a closed or wrong thread must not keep a task.
/// What: moves `task` from its owner at generation `from` to `thread` at
/// `from + 1`, in one replaced file; a task given up at `from` gets its new
/// owner the same way. When that very move is on record already,
/// nothing is written. Any other current generation is refused, so a repeated
/// old command never undoes a later move.
/// Test: `a_handoff_moves_the_task_once_and_keeps_the_earlier_owners`,
/// `a_handoff_killed_at_any_moment_moves_the_task_once`,
/// `the_architect_moves_a_task_that_was_given_up`.
fn hand_over(
    inbox: &Inbox,
    task: &str,
    thread: &str,
    from: i64,
    now: f64,
) -> Result<String, String> {
    check_task_id("handoff", task)?;
    check_thread_id(thread)?;
    check_recorded(inbox, thread)?;
    let _held = locked(inbox)?;
    let owners = Owners::load(inbox)?;
    let Some(o) = owners.get(task) else {
        return Err(format!("{task} has no owner, so there is nothing to move"));
    };
    if o.is_owned_by(thread) && o.generation - 1 == from {
        return Ok(format!("{} (already moved)", line(task, Some(o))));
    }
    if o.generation != from {
        return Err(format!(
            "{task} is at generation {}, not {from}; nothing was changed",
            o.generation
        ));
    }
    if o.is_owned_by(thread) {
        return Err(format!("{thread} already owns {task}; nothing was changed"));
    }
    let since = iso(now);
    let earlier = owners.earlier_with_owner(task, &since);
    owners.save(inbox, task, (Some(thread), from + 1, &since), earlier)?;
    look_up(inbox, task)
}

/// Why: assignments kept by hand must become records without a change.
/// What: records `thread` with generation 1 and `since` as typed, only when
/// `task` has no record, so not after it was given up either. The same import again writes nothing.
/// Test: `an_import_takes_an_assignment_over_unchanged_and_once`.
fn import(inbox: &Inbox, task: &str, thread: &str, since: &str) -> Result<String, String> {
    check_task_id("import", task)?;
    check_thread_id(thread)?;
    if !is_since(since) {
        return Err(
            "--since must be a date such as 2026-01-01 or a time such as 2026-01-01T12:00:00Z"
                .to_owned(),
        );
    }
    check_recorded(inbox, thread)?;
    let _held = locked(inbox)?;
    let owners = Owners::load(inbox)?;
    if let Some(o) = owners.get(task) {
        if o.is_owned_by(thread) && o.generation == 1 && o.since == since {
            return Ok(format!("{} (already imported)", line(task, Some(o))));
        }
        return Err(format!(
            "{} ({}); nothing was changed",
            if o.thread.is_some() {
                "an owner is recorded"
            } else {
                "the task has a record; use handoff"
            },
            line(task, Some(o))
        ));
    }
    owners.save(inbox, task, (Some(thread), 1, since), Vec::new())?;
    look_up(inbox, task)
}

/// A verb's result: the line on stdout and exit 0, or the refusal on stderr and exit 1.
pub(super) fn verb(said: Result<String, String>) -> Outcome {
    match said {
        Ok(s) => outcome(format!("{s}\n"), String::new(), 0),
        Err(why) => outcome(String::new(), format!("architect-mcp: {why}\n"), 1),
    }
}

/// `owner <task>`: who owns it. Reads only.
/// Test: `a_lookup_tells_the_owner_by_command_and_by_server`.
pub(super) fn owner_verb(task: &str, inbox: &Inbox) -> Outcome {
    verb(look_up(inbox, task))
}

/// `--generation`, a whole number from 1 up.
fn parse_generation(s: &str) -> Result<i64, String> {
    s.parse::<i64>()
        .ok()
        .filter(|g| (1..i64::MAX).contains(g))
        .ok_or_else(|| "--generation must be a whole number from 1 up".to_owned())
}

/// `handoff <task> <thread> --generation <the current one>`: see [`hand_over`].
/// The output says that the move changes nothing about replies.
/// Test: `a_handoff_moves_the_task_once_and_keeps_the_earlier_owners`.
pub(super) fn handoff_verb(
    task: &str,
    thread: &str,
    generation: &str,
    d: &Deps<'_>,
    inbox: &Inbox,
) -> Outcome {
    let now = d.clock.now_unix();
    let moved =
        parse_generation(generation).and_then(|from| hand_over(inbox, task, thread, from, now));
    verb(moved.map(|s| format!("{s}; every reply still goes to the thread that asked")))
}

/// `import <task> <thread> --since <date>`: see [`import`].
/// Test: `an_import_takes_an_assignment_over_unchanged_and_once`.
pub(super) fn import_verb(task: &str, thread: &str, since: &str, inbox: &Inbox) -> Outcome {
    verb(import(inbox, task, thread, since))
}

/// The `task` argument of a tool call.
fn task_arg(args: &PyValue) -> Result<&str, ToolFail> {
    as_str(get(args, "task"))
        .ok_or_else(|| ToolFail::Refused("task is required and must be a string".to_owned()))
}

/// The optional `generation` argument of a tool call; null is an absent one.
/// Test: `a_claim_with_an_older_generation_is_refused`.
fn generation_arg(args: &PyValue) -> Result<Option<i64>, ToolFail> {
    match get(args, "generation") {
        None | Some(PyValue::Null) => Ok(None),
        Some(PyValue::Int(PyInt::Small(g))) if (1..i64::MAX).contains(g) => Ok(Some(*g)),
        Some(_) => Err(ToolFail::Refused(
            "generation must be a whole number from 1 up".to_owned(),
        )),
    }
}

/// `architect_task_owner`: the line `owner` prints. Reads only.
/// Test: `a_lookup_tells_the_owner_by_command_and_by_server`.
///
/// # Errors
/// [`ToolFail::Refused`] for a bad task id or a record that cannot be read.
pub(super) fn owner_tool(args: &PyValue, inbox: &Inbox) -> Result<String, ToolFail> {
    look_up(inbox, task_arg(args)?).map_err(ToolFail::Refused)
}

/// The calling thread, which only the call's `_meta` names, so no thread can act for another.
/// Test: `a_claim_counts_for_the_calling_thread_only`.
fn caller(meta: Option<&PyValue>) -> Result<&str, ToolFail> {
    let thread = meta.and_then(|m| as_str(get(m, "threadId")));
    thread.ok_or_else(|| {
        ToolFail::Refused("the call names no Codex thread in _meta.threadId".to_owned())
    })
}

/// `architect_claim_task`: [`claim`] for the calling thread.
/// Test: `a_claim_counts_for_the_calling_thread_only`.
///
/// # Errors
/// [`ToolFail::Refused`] for every claim that is not granted.
pub(super) fn claim_tool(
    args: &PyValue,
    meta: Option<&PyValue>,
    d: &Deps<'_>,
    inbox: &Inbox,
) -> Result<String, ToolFail> {
    let (task, generation) = (task_arg(args)?, generation_arg(args)?);
    let thread = caller(meta)?;
    claim(inbox, task, thread, generation, d.clock.now_unix()).map_err(ToolFail::Refused)
}

/// `architect_release_task`: [`release`] for the calling thread.
/// Test: `the_owner_gives_its_task_up_once`.
///
/// # Errors
/// [`ToolFail::Refused`] for every call that is not granted.
pub(super) fn release_tool(
    args: &PyValue,
    meta: Option<&PyValue>,
    d: &Deps<'_>,
    inbox: &Inbox,
) -> Result<String, ToolFail> {
    let (task, generation) = (task_arg(args)?, generation_arg(args)?);
    let generation = generation.ok_or_else(|| {
        ToolFail::Refused("generation is required: the one the task has now".to_owned())
    })?;
    let thread = caller(meta)?;
    release(inbox, task, thread, generation, d.clock.now_unix()).map_err(ToolFail::Refused)
}
