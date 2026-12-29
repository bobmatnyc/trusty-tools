//! Which Codex thread owns a task (#14516, criterion 10).
//!
//! Why: two threads that asked for one task could both act on its outcome.
//! With one owner on record, exactly one thread is in charge of it.
//! What: `codex-owners.json` maps a task id to `{thread, generation, since,
//! earlier}`; `earlier` lists the former owners, each with its generation,
//! `since` and `until`. Every write replaces the file whole (fsync, rename)
//! under the exclusive lock on `codex-push.lock`, which [`super::wake`] holds
//! while it sends, so a crash leaves the old record or the new one and a reply
//! never goes to a thread that is losing the task. Nothing removes an entry.
//! [`claim`] is the message server's: the first thread wins. [`hand_over`] and
//! [`import`] are commands of the Architect and no tools of the server.
//! No file means that no task has an owner. A file that cannot be read, or that
//! holds one entry this build does not understand, is an error for every task,
//! never "no owner".
//! Test: `tests/codex_owner.rs`.

use std::collections::{BTreeSet, HashMap, HashSet};

use super::Deps;
use super::codex::is_thread_id;
use super::id_ok;
use super::owed::tasks_on_record;
use super::tools::ToolFail;
use super::verbs::unix_ts;
use super::wake::{LOCK_WAIT, check_task_id, load_outbox, recorded_thread};
use crate::classify::alerts::iso;
use crate::inbox::cursor::{Inbox, text_lines};
use crate::ledger::store::{FlockGuard, lock, write_atomic};
use crate::profiles::odict::{as_str, dict, pairs, set, text};
use crate::pyjson_load::{PyInt, PyValue, loads};
use crate::pyval::{dumps, get};
use crate::writers::{Outcome, outcome};

/// The ownership record.
const OWNERS: &str = "codex-owners.json";

/// The recorded owner of one task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Owner {
    pub thread: String,
    /// 1 for the first owner; each hand-over adds 1.
    pub generation: i64,
    /// When this thread became the owner, as recorded.
    pub since: String,
    /// The threads that owned the task before, oldest first.
    earlier: Vec<String>,
}

impl Owner {
    /// `None` for an entry that no writer here makes.
    fn parse(v: &PyValue) -> Option<Self> {
        let (thread, generation, since) = holder(v)?;
        let PyValue::List(rows) = get(v, "earlier")? else {
            return None;
        };
        let mut earlier = Vec::new();
        let mut last = 0;
        for row in rows {
            let (thread, older, _) = holder(row)?;
            as_str(get(row, "until"))?;
            if older <= last || older >= generation {
                return None;
            }
            last = older;
            earlier.push(thread);
        }
        Some(Self {
            thread,
            generation,
            since,
            earlier,
        })
    }

    /// Whether `thread` lost the task and does not have it now.
    fn moved_from(&self, thread: &str) -> bool {
        self.thread != thread && self.earlier.iter().any(|t| t == thread)
    }

    /// Whether `thread` has the task now or had it before.
    fn has_had(&self, thread: &str) -> bool {
        self.thread == thread || self.moved_from(thread)
    }
}

/// `thread`, `generation` and `since` of an entry or of one of its earlier owners.
fn holder(v: &PyValue) -> Option<(String, i64, String)> {
    let thread = as_str(get(v, "thread")).filter(|t| is_thread_id(t))?;
    let generation = match get(v, "generation") {
        Some(PyValue::Int(PyInt::Small(n))) if (1..i64::MAX).contains(n) => *n,
        _ => return None,
    };
    let since = as_str(get(v, "since")).filter(|s| is_since(s))?;
    Some((thread.to_owned(), generation, since.to_owned()))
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

    /// Why: an outcome belongs to the thread in charge, not to one that lost the task.
    /// What: the thread that gets what `asker` asked about `task`: the owner when
    /// the task moved away from `asker`, else `asker` itself.
    /// Test: `an_owed_outcome_goes_once_to_the_new_owner`,
    /// `a_thread_that_never_owned_the_task_keeps_its_own_answer`.
    pub(super) fn receiver<'a>(&'a self, task: &str, asker: &'a str) -> &'a str {
        self.get(task)
            .filter(|o| o.moved_from(asker))
            .map_or(asker, |o| o.thread.as_str())
    }

    /// Why: a text counts once per task, whichever of its owners got it.
    /// What: whether what went to `got` for `task` counts for `receiver`: it is
    /// the same thread, or both have or had the task.
    /// Test: `an_owner_in_between_counts_for_its_task`,
    /// `what_went_for_another_task_does_not_count`.
    pub(super) fn counts_for(&self, task: &str, receiver: &str, got: &str) -> bool {
        receiver == got
            || self
                .get(task)
                .is_some_and(|o| o.has_had(receiver) && o.has_had(got))
    }

    /// `thread` and every thread [`Self::counts_for`] can hold for on some task.
    /// Test: `an_owner_in_between_counts_for_its_task`.
    pub(super) fn sharers<'a>(&'a self, thread: &'a str) -> HashSet<&'a str> {
        let mut all = HashSet::from([thread]);
        for o in self.by_task.values().filter(|o| o.has_had(thread)) {
            all.insert(o.thread.as_str());
            all.extend(o.earlier.iter().map(String::as_str));
        }
        all
    }

    /// Records `thread` as the owner of `task` and saves the file.
    fn save(
        mut self,
        inbox: &Inbox,
        task: &str,
        now: (&str, i64, &str),
        earlier: Vec<PyValue>,
    ) -> Result<(), String> {
        let (thread, generation, since) = now;
        let entry = dict(vec![
            ("thread", text(thread)),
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
    owner.map_or_else(
        || format!("{task}: no owner"),
        |o| {
            format!(
                "{task}: owner {}, generation {}, since {}",
                o.thread, o.generation, o.since
            )
        },
    )
}

/// The writers' lock, shared with [`super::wake`].
fn locked(inbox: &Inbox) -> Result<FlockGuard, String> {
    lock(&inbox.path("codex-push.lock"), Some(LOCK_WAIT))
        .map_err(|e| format!("codex-push.lock: {e}; run this again"))
}

/// Why: only a thread the message server has seen can be reached and be told apart.
/// What: an error unless `codex-threads.jsonl` has a row of the server for
/// `thread`. A row with a `ts` was linked by hand and does not count.
/// Test: `only_a_thread_the_server_recorded_can_own_a_task`,
/// `an_unreadable_thread_record_refuses_every_change`.
fn check_recorded(inbox: &Inbox, thread: &str) -> Result<(), String> {
    const THREADS: &str = "codex-threads.jsonl";
    let unknown = || {
        Err(format!(
            "the message server has not recorded the thread {thread}; it must send a message first, while codex-push.on exists"
        ))
    };
    let bytes = match std::fs::read(inbox.path(THREADS)) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return unknown(),
        Err(e) => return Err(format!("{THREADS} cannot be read: {e}")),
    };
    let by_server = |row: &PyValue| {
        as_str(get(row, "thread")) == Some(thread)
            && as_str(get(row, "id")).is_some_and(id_ok)
            && get(row, "ts").is_none()
    };
    let found = text_lines(&bytes)
        .iter()
        .filter_map(|l| loads(l).ok())
        .any(|row| by_server(&row));
    if found { Ok(()) } else { unknown() }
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
/// What: records `thread` as the owner with generation 1 when `task` has none.
/// The owner itself gets the same answer again and nothing is written. Another
/// thread is refused, and so is a `generation` that is not the current one.
/// Test: `the_first_claim_wins_and_the_second_changes_nothing`,
/// `two_processes_claiming_at_once_make_one_owner`,
/// `a_claim_with_an_older_generation_is_refused`.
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
    if let Some(o) = current.filter(|o| o.thread != thread) {
        return Err(format!(
            "{task} has an owner, another thread at generation {}; nothing was changed",
            o.generation
        ));
    }
    // A generation above 1 without a record means that the record was lost.
    let at = current.map_or(1, |o| o.generation);
    if let Some(g) = generation.filter(|g| *g != at) {
        let is = current.map_or("a first claim makes", |_| "the current one is");
        return Err(format!(
            "generation {g} is not valid for {task}: {is} generation {at}; nothing was changed"
        ));
    }
    if current.is_some() {
        return Ok(line(task, current));
    }
    let since = iso(now);
    owners.save(inbox, task, (thread, 1, &since), Vec::new())?;
    look_up(inbox, task)
}

/// Why: a closed or wrong thread must not keep a task.
/// What: moves `task` from its owner at generation `from` to `thread` at
/// `from + 1`, in one replaced file. When that very move is on record already,
/// nothing is written. Any other current generation is refused, so a repeated
/// old command never undoes a later move.
/// Test: `a_handoff_moves_the_task_once_and_keeps_the_earlier_owners`,
/// `a_handoff_killed_at_any_moment_moves_the_task_once`.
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
    if o.thread == thread && o.generation - 1 == from {
        return Ok(format!("{} (already moved)", line(task, Some(o))));
    }
    if o.generation != from {
        return Err(format!(
            "{task} is at generation {}, not {from}; nothing was changed",
            o.generation
        ));
    }
    if o.thread == thread {
        return Err(format!("{thread} already owns {task}; nothing was changed"));
    }
    let since = iso(now);
    let entry = get(&owners.raw, task);
    let mut earlier = match entry.and_then(|e| get(e, "earlier")) {
        Some(PyValue::List(rows)) => rows.clone(),
        _ => Vec::new(),
    };
    earlier.push(dict(vec![
        ("thread", text(&o.thread)),
        ("generation", PyValue::Int(PyInt::Small(from))),
        ("since", text(&o.since)),
        ("until", text(&since)),
    ]));
    owners.save(inbox, task, (thread, from + 1, &since), earlier)?;
    look_up(inbox, task)
}

/// Why: assignments kept by hand must become records without a change.
/// What: records `thread` with generation 1 and `since` as typed, only when
/// `task` has no owner. The same import again writes nothing.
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
        if o.thread == thread && o.generation == 1 && o.since == since {
            return Ok(format!("{} (already imported)", line(task, Some(o))));
        }
        return Err(format!(
            "an owner is recorded ({}); nothing was changed",
            line(task, Some(o))
        ));
    }
    owners.save(inbox, task, (thread, 1, since), Vec::new())?;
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
/// Test: `a_handoff_moves_the_task_once_and_keeps_the_earlier_owners`.
pub(super) fn handoff_verb(
    task: &str,
    thread: &str,
    generation: &str,
    d: &Deps<'_>,
    inbox: &Inbox,
) -> Outcome {
    let now = d.clock.now_unix();
    verb(parse_generation(generation).and_then(|from| hand_over(inbox, task, thread, from, now)))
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
pub(super) fn generation_arg(args: &PyValue) -> Result<Option<i64>, ToolFail> {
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

/// `architect_claim_task`: [`claim`] for the calling thread, which only the
/// call's `_meta` names, so a thread cannot claim for another one.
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
    let task = task_arg(args)?;
    let generation = generation_arg(args)?;
    let thread = meta
        .and_then(|m| as_str(get(m, "threadId")))
        .ok_or_else(|| {
            ToolFail::Refused("the call names no Codex thread in _meta.threadId".to_owned())
        })?;
    claim(inbox, task, thread, generation, d.clock.now_unix()).map_err(ToolFail::Refused)
}

/// Where a reply goes.
pub(super) struct Target {
    pub thread: String,
    /// Whether that is not the thread that asked.
    pub moved: bool,
    /// The task it is about and its generation, when the receiver owns it.
    pub owned: Option<(String, i64)>,
}

/// Why: the outcome of a moved task must not go to a thread that lost it.
/// What: the receiver of a reply to `mid`, asked by `asker`. `named` is the
/// task the reply names; without one, the tasks on record for the message
/// count. Tasks with two receivers are an error, not a guess. The caller holds
/// the lock.
/// Test: `an_owed_outcome_goes_once_to_the_new_owner`,
/// `a_reply_without_a_task_goes_to_the_new_owner_too`,
/// `an_unreadable_owner_record_sends_nothing_and_keeps_the_reply`.
pub(super) fn target(
    inbox: &Inbox,
    mid: &str,
    asker: &str,
    named: Option<&str>,
) -> Result<Target, String> {
    let owners = Owners::load(inbox)?;
    let tasks: BTreeSet<String> = match named {
        Some(t) => BTreeSet::from([t.to_owned()]),
        None if owners.by_task.values().any(|o| o.moved_from(asker)) => {
            tasks_on_record(inbox, mid)?
        }
        None => BTreeSet::new(),
    };
    let to: BTreeSet<&str> = tasks.iter().map(|t| owners.receiver(t, asker)).collect();
    if to.len() > 1 {
        return Err(format!(
            "the tasks of {mid} belong to different threads; name one with --task or --done"
        ));
    }
    let thread = to.first().copied().unwrap_or(asker);
    let owned = tasks.first().filter(|_| tasks.len() == 1).and_then(|t| {
        let o = owners.get(t).filter(|o| o.thread == thread)?;
        Some((t.clone(), o.generation))
    });
    Ok(Target {
        moved: thread != asker,
        owned,
        thread: thread.to_owned(),
    })
}

/// Why: a thread that lost the task must not confirm its outcome.
/// What: an error when the ack of `event`, a reply to `mid`, belongs to an
/// older generation of the task. The generation is the one `given`, else the
/// one the event was sent with; an event without either is old when its thread,
/// or the asker of an event never sent, lost the task. A message about no owned task is acked as before.
/// Test: `an_ack_with_an_older_generation_is_refused`,
/// `acks_need_no_generation_without_an_owner`.
pub(super) fn check_ack(
    inbox: &Inbox,
    mid: &str,
    event: &str,
    given: Option<i64>,
) -> Result<(), String> {
    let owners = Owners::load(inbox)?;
    if owners.by_task.is_empty() && given.is_none() {
        return Ok(());
    }
    let outbox = load_outbox(inbox)?;
    let sent = get(&outbox, event);
    let field = |k: &str| sent.and_then(|row| get(row, k));
    let tasks = match as_str(field("task")) {
        Some(t) => BTreeSet::from([t.to_owned()]),
        None => tasks_on_record(inbox, mid)?,
    };
    let held: Vec<(&String, &Owner)> = tasks
        .iter()
        .filter_map(|t| Some((t, owners.get(t)?)))
        .collect();
    let Some((task, owner)) = held.first() else {
        return match given {
            Some(_) => Err(format!(
                "{event} is about no task with an owner, so it has no generation"
            )),
            None => Ok(()),
        };
    };
    let sent_with = match field("generation") {
        Some(PyValue::Int(PyInt::Small(g))) => Some(*g),
        _ => None,
    };
    let to = match as_str(field("thread")) {
        Some(t) => Some(t.to_owned()),
        None => recorded_thread(inbox, mid)?.map(|a| a.thread),
    };
    let old = |o: &Owner| match given.or(sent_with) {
        Some(g) => g != o.generation,
        None => to.as_deref().is_some_and(|t| o.moved_from(t)),
    };
    if held.iter().all(|(_, o)| old(o)) {
        return Err(format!(
            "{task} is at generation {}; this ack is of another one",
            owner.generation
        ));
    }
    Ok(())
}
