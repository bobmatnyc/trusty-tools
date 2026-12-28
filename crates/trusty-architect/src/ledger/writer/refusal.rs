//! The size-bar refusal (LDG-2.8.5): what the caller can do about it (#12622).
//!
//! Why: the refused state is never written, and the writer's own prune has
//! already left the done records out of it, so advice read off that state
//! offered a prune that freed nothing and ids that were not in the store.
//! What: [`Refused::message`] tries each step on a copy of the refused state,
//! measures it, and names a step only when the same write then fits.
//! Test: the `ledger_writer_size_refusal_*` tests in `tests/ledger_writer.rs`.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

use crate::error::LedgerError;
use crate::ledger::limits::SIZE_REFUSE;
use crate::ledger::model::{Archived, ItemStatus, State};
use crate::ledger::ops;
use crate::ledger::rpc::Op;
use crate::pyjson::to_python_json;

/// How many prunable ids a refusal names before it gives a count.
const NAMED: usize = 5;

/// A write the size bar refused.
pub(super) struct Refused<'a> {
    /// `state.json` as on disk.
    pub raw: &'a str,
    /// The state the write would have left, after the writer's own prune.
    pub st: &'a State,
    /// `st`'s size in bytes.
    pub size: usize,
    /// The write's ops.
    pub ops: &'a [Op],
    /// The last `answered` time per id.
    pub answered: &'a BTreeMap<String, f64>,
    /// The commit's clock reading.
    pub now: f64,
}

impl Refused<'_> {
    /// The refusal text: the first of these that makes the write fit, a
    /// prune, else closing records of the store; else that none does.
    ///
    /// The records to close are answered ones first (their decision is
    /// made), then the largest. A record the write's own ops name is never
    /// offered: without it the repeated write is an unknown id.
    ///
    /// # Errors
    /// A store or state that does not convert to or from JSON.
    pub fn message(&self) -> Result<String, LedgerError> {
        let head = format!(
            "state.json would be {} B (> {SIZE_REFUSE} B bar)",
            self.size
        );
        let used: BTreeSet<&str> = self
            .ops
            .iter()
            .filter_map(|op| match op {
                Op::Add(a) => a.id.as_deref(),
                Op::Update(u) => Some(u.id.as_str()),
                Op::Close(c) => Some(c.id.as_str()),
                Op::Session(_) | Op::Prune(_) => None,
            })
            .collect();
        let mut disk = State::from_json(self.raw)?;
        let on_disk: BTreeMap<String, String> = records(&disk).into_iter().collect();
        let ready = ops::prune_state(&mut disk, self.answered, 0.0, false, self.now);
        let ready: Vec<(&str, &str)> = ready.iter().map(id_and_status).collect();
        let gone: BTreeSet<&str> = ready.iter().map(|(id, _)| *id).collect();
        if gone.is_disjoint(&used) && self.fits(self.size_without(&gone, 1)?) {
            return Ok(format!(
                "{head}; prunable now: {} done or answered ({}); run prune --answered-hours 0 to archive them, then repeat this write",
                ready.len(),
                first_named(&ready)
            ));
        }
        let mut gone = BTreeSet::new();
        let mut named = Vec::new();
        let mut left = self.size;
        let closable = self.closable(&on_disk, &used);
        for (id, status, bytes) in &closable {
            gone.insert(id.as_str());
            named.push(format!("{id} {status} ({bytes} B)"));
            left = self.size_without(&gone, gone.len())?;
            if self.fits(left) {
                return Ok(format!(
                    "{head}; prune alone cannot make this write fit; finish the records below, run close <id> --outcome <text> on each, then repeat this write: {}",
                    named.join(", ")
                ));
            }
        }
        Ok(format!(
            "{head}; no prune or close can make this write fit: {}",
            self.too_large(&on_disk, left)
        ))
    }

    fn fits(&self, size: usize) -> bool {
        size as u64 <= SIZE_REFUSE
    }

    /// The refused state's size had the records in `gone` been archived
    /// first, in `writes` writes (each adds one to `v`).
    fn size_without(&self, gone: &BTreeSet<&str>, writes: usize) -> Result<usize, LedgerError> {
        let mut st = self.st.clone();
        st.items.retain(|i| !gone.contains(i.id.as_str()));
        st.tasks.retain(|t| !gone.contains(t.id.as_str()));
        st.v += writes as u64;
        Ok(st.to_json()?.len())
    }

    /// The items and tasks `close` can archive from the store and the write
    /// does not need: id, status and size, in the order to offer them.
    fn closable(
        &self,
        on_disk: &BTreeMap<String, String>,
        used: &BTreeSet<&str>,
    ) -> Vec<(String, String, usize)> {
        let items = self.st.items.iter().map(|i| (&i.id, ops::name(&i.status)));
        let tasks = self.st.tasks.iter().map(|t| (&t.id, ops::name(&t.status)));
        let mut out: Vec<(String, String, usize)> = items
            .chain(tasks)
            .filter(|(id, _)| !used.contains(id.as_str()))
            .filter_map(|(id, status)| Some((id.clone(), status, on_disk.get(id)?.len())))
            .collect();
        out.sort_by_key(|(id, status, bytes)| (status != "answered", Reverse(*bytes), id.clone()));
        out
    }

    /// Why nothing helps, when `left` bytes remain with every closable record
    /// gone: the write itself, or the goals and session record, which neither
    /// prune nor close removes. The larger of the two is the one to shorten.
    /// No command changes a goal's `finish` or `maps`, so shortening the
    /// goals and session record is never promised to be enough.
    fn too_large(&self, on_disk: &BTreeMap<String, String>, left: usize) -> String {
        let mut wrote: Vec<(usize, String)> = records(self.st)
            .into_iter()
            .filter_map(|(id, json)| match on_disk.get(&id) {
                None => Some((
                    json.len(),
                    format!("new record {id} ({} B), not in the store", json.len()),
                )),
                Some(old) if *old != json => Some((
                    json.len(),
                    format!("{id} as it changes it ({} B)", json.len()),
                )),
                Some(_) => None,
            })
            .collect();
        let mut session = 0;
        if self.ops.iter().any(|op| matches!(op, Op::Session(_))) {
            session = to_python_json(&self.st.session, false).map_or(0, |t| t.len());
            wrote.push((session, format!("the session record ({session} B)")));
        }
        let written: usize = wrote.iter().map(|(bytes, _)| bytes).sum();
        let rest = left.saturating_sub(written);
        // The text names the session record, so it counts one this write changes.
        let kept = rest + session;
        let parts = wrote.len();
        match wrote.into_iter().max() {
            Some((_, largest)) if written >= rest => {
                let split = if parts > 1 { " or split it" } else { "" };
                format!(
                    "it is too large by itself ({left} B with every other record closed); shorten it{split}; its largest part is {largest}"
                )
            }
            _ => format!(
                "the goals and the session record take {kept} B, so this write cannot fit in the store as it is; shortening goal titles or the session record may not be enough, since no command changes a goal's finish or maps"
            ),
        }
    }
}

/// Every goal, item and task of `st`: its id and its JSON as stored.
fn records(st: &State) -> Vec<(String, String)> {
    fn row<T: serde::Serialize>(id: &str, record: &T) -> (String, String) {
        // A record that cannot be written has no size; `to_json` reports it.
        let json = to_python_json(record, false).unwrap_or_default();
        (id.to_owned(), json)
    }
    let goals = st.goals.iter().map(|g| row(&g.id, g));
    let items = st.items.iter().map(|i| row(&i.id, i));
    let tasks = st.tasks.iter().map(|t| row(&t.id, t));
    goals.chain(items).chain(tasks).collect()
}

fn id_and_status(a: &Archived) -> (&str, &'static str) {
    match a {
        Archived::Item(i) if i.status == ItemStatus::Answered => (&i.id, "answered"),
        Archived::Item(i) => (&i.id, "done"),
        Archived::Task(t) => (&t.id, "done"),
    }
}

/// At most [`NAMED`] of `ready` as `id status`, then a count of the rest.
fn first_named(ready: &[(&str, &str)]) -> String {
    let mut named: Vec<String> = ready
        .iter()
        .take(NAMED)
        .map(|(id, status)| format!("{id} {status}"))
        .collect();
    if ready.len() > NAMED {
        named.push(format!("+{} more", ready.len() - NAMED));
    }
    named.join(", ")
}

/// The three largest records of `st`, as the prototype's `_largest` names them.
pub(super) fn largest(st: &State) -> String {
    let mut objs: Vec<(usize, String)> = records(st)
        .into_iter()
        .map(|(id, json)| (json.len(), id))
        .collect();
    objs.sort_by(|a, b| b.cmp(a));
    let named: Vec<String> = objs
        .iter()
        .take(3)
        .map(|(bytes, id)| format!("{id} ({bytes} B)"))
        .collect();
    named.join(", ")
}
