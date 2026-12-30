//! Who gets a reply about a task with an ownership record (#14516, criterion 10).
//!
//! Why: the outcome belongs to the owner of the task, and every thread that
//! asked still learns it, without a doubt about who acts on it.
//! What: [`route`] names the thread in charge and says whether the asking
//! thread gets a copy for its information. [`check_ack`] refuses an ack of
//! another generation of the task.
//! Test: `tests/codex_owner.rs`.

use std::collections::BTreeSet;

use super::claims::load_outbox;
use super::owed::tasks_on_record;
use super::owners::{Owner, Owners};
use super::wake::recorded_thread;
use crate::inbox::cursor::Inbox;
use crate::profiles::odict::as_str;
use crate::pyjson_load::{PyInt, PyValue};
use crate::pyval::get;

/// Where a reply goes.
#[derive(Debug)]
pub(super) struct Route {
    /// The thread in charge, when it is to get the reply.
    pub main: Option<String>,
    /// Whether the asking thread gets a copy marked as information.
    pub info: bool,
    /// Whether nobody is in charge because the task was given up.
    pub vacant: bool,
    /// The one task it is about, when that has an ownership record.
    pub task: Option<String>,
    /// The generation of `task`, when `main` owns it.
    pub generation: Option<i64>,
}

/// Why: a thread that does not own the task must neither act on its outcome nor miss it.
/// What: the route of a reply to `mid`, asked by `asker`. `named` is the task
/// the reply names; without one, the tasks on record for the message count.
///
/// | `asker` and the task | in charge | copy for information |
/// |---|---|---|
/// | no record, or `asker` owns it | `asker` | no |
/// | `asker` had it, another thread owns it | the owner | yes |
/// | `asker` had it, it was given up | nobody | yes |
/// | `asker` never had it | nobody here | yes |
///
/// Tasks with two routes are an error, not a guess. The caller holds the lock.
///
/// Test: `an_owed_outcome_goes_once_to_the_new_owner`,
/// `a_reply_without_a_task_goes_to_the_new_owner_too`,
/// `a_thread_that_never_owned_the_task_gets_its_answer_for_information`,
/// `a_reply_without_an_owner_informs_the_asker_and_waits_for_the_owner`,
/// `an_unreadable_owner_record_sends_nothing_and_keeps_the_reply`.
pub(super) fn route(
    inbox: &Inbox,
    owners: &Owners,
    mid: &str,
    asker: &str,
    named: Option<&str>,
) -> Result<Route, String> {
    let tasks: BTreeSet<String> = match named {
        _ if owners.is_empty() => BTreeSet::new(),
        Some(t) => BTreeSet::from([t.to_owned()]),
        None => tasks_on_record(inbox, mid)?,
    };
    let one = |t: &String| match owners.get(t).filter(|o| !o.is_owned_by(asker)) {
        None => (Some(asker), false, false),
        Some(o) if o.moved_from(asker) => (o.thread.as_deref(), true, o.thread.is_none()),
        Some(_) => (None, true, false),
    };
    let routes: BTreeSet<_> = tasks.iter().map(one).collect();
    if routes.len() > 1 {
        return Err(format!(
            "the tasks of {mid} belong to different threads; name one with --task or --done"
        ));
    }
    let (main, info, vacant) = routes
        .first()
        .copied()
        .unwrap_or((Some(asker), false, false));
    let on_record = tasks
        .first()
        .filter(|_| tasks.len() == 1)
        .and_then(|t| Some((t, owners.get(t)?)));
    Ok(Route {
        main: main.map(str::to_owned),
        info,
        vacant,
        task: on_record.map(|(t, _)| t.clone()),
        generation: on_record
            .filter(|(_, o)| main.is_some_and(|m| o.is_owned_by(m)))
            .map(|(_, o)| o.generation),
    })
}

/// Why: a thread that lost the task must not confirm its outcome.
/// What: an error when the ack of `event`, a reply to `mid`, belongs to an
/// older generation of the task. The generation is the one `given`, else the
/// one the event was sent with; an event without either is old when its thread,
/// or the asker of an event never sent, lost the task to another thread. Who gave
/// the task up can still ack what it got, until there is a new owner. A message
/// about no owned task is acked as before.
/// Test: `an_ack_with_an_older_generation_is_refused`,
/// `acks_need_no_generation_without_an_owner`,
/// `who_gave_the_task_up_can_still_ack_what_it_got`.
pub(super) fn check_ack(
    inbox: &Inbox,
    mid: &str,
    event: &str,
    given: Option<i64>,
) -> Result<(), String> {
    let owners = Owners::load(inbox)?;
    if owners.is_empty() && given.is_none() {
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
        None => to
            .as_deref()
            .is_some_and(|t| o.moved_from(t) && !o.given_up_by(t)),
    };
    if held.iter().all(|(_, o)| old(o)) {
        return Err(format!(
            "{task} is at generation {}; this ack is of another one",
            owner.generation
        ));
    }
    Ok(())
}
