//! The `GET /api/<coll>` response memo: the early ETag check and the
//! memoised view body (#13585).
//!
//! Why: with the parsed lists memoised (`store::py::memo`), a poll still
//! copied every doc of the view, annotated it, serialised it and hashed it
//! before it could answer 304; the history view did so over every closed
//! item (#13585, parent #12717).
//! What: [`ViewMemo`] keeps, per collection and sorted query, the last body
//! and ETag with the list-memo generation they were built from. An entry
//! answers only while that generation is still the memo's and for at most
//! [`LIST_MAX_AGE_NS`] after it was built, so it inherits the list memo's
//! settle, age, single-revalidate and invalidate-on-write contract and adds
//! no staleness of its own beyond the 30 s age bound on the computed
//! `project` field. A response that annotates an open task (movement, the
//! messages scan) is time-dependent and never memoised ([`memoisable`]).
//! Test: `a_matching_etag_is_a_304_without_building_the_body`,
//! `repeated_history_polls_build_the_body_once`,
//! `a_dispatch_write_yields_a_fresh_etag`, `a_changed_store_yields_a_fresh_etag`,
//! `a_failed_rebuild_never_answers_from_the_old_entry`,
//! `an_aged_entry_is_rebuilt`, `an_open_task_view_is_not_memoised`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use crate::dashboard::store::py::{LIST_MAX_AGE_NS, PyDocOut};
use crate::pyjson_load::PyValue;
use crate::pyval::{get, truthy};
use crate::tasks::track::annotate::CLOSED_STATUSES;

/// Distinct queries kept before the memo starts over (a client can vary the
/// query freely; the page sends a handful).
const MAX_ENTRIES: usize = 64;

/// One memoised response.
#[derive(Clone)]
pub(crate) struct Entry {
    /// The list-memo generation the body was built from.
    pub(crate) generation: u64,
    /// The memo clock when the build began.
    pub(crate) built: i128,
    pub(crate) etag: String,
    pub(crate) body: Arc<[u8]>,
}

/// The memoised `GET /api/<coll>` responses of one server.
#[derive(Default)]
pub(crate) struct ViewMemo {
    entries: Mutex<HashMap<String, Entry>>,
}

impl ViewMemo {
    /// Why: the early ETag check answers before any doc is read (#13585).
    /// What: the entry under `key` when it was built from `generation` less
    /// than [`LIST_MAX_AGE_NS`] before `now`.
    /// Test: `a_matching_etag_is_a_304_without_building_the_body`,
    /// `an_aged_entry_is_rebuilt`.
    pub(crate) fn get(&self, key: &str, generation: u64, now: i128) -> Option<Entry> {
        let entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        entries
            .get(key)
            .filter(|e| e.generation == generation && now - e.built < LIST_MAX_AGE_NS)
            .cloned()
    }

    /// Keeps `entry` under `key`; call only after the body was built whole.
    pub(crate) fn put(&self, key: String, entry: Entry) {
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        if entries.len() >= MAX_ENTRIES && !entries.contains_key(&key) {
            entries.clear();
        }
        entries.insert(key, entry);
    }

    /// Drops every entry (a write through dispatch; the generations already
    /// moved, this frees the bodies).
    pub(crate) fn invalidate(&self) {
        self.entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }
}

/// `Movement::annotate`'s open task: `kind == "task"`, status not closed.
fn open_task(d: &PyDocOut) -> bool {
    let text = |k: &str| match get(&d.data, k) {
        Some(PyValue::Str(s)) => Some(s.as_str()),
        _ => None,
    };
    text("kind") == Some("task") && !text("status").is_some_and(|s| CLOSED_STATUSES.contains(&s))
}

/// Why: a body that carries movement depends on the clock, not only on the
/// list (#13585).
/// What: true unless the view holds an open task or any doc came back with
/// a truthy `movement`.
/// Test: `an_open_task_view_is_not_memoised`.
pub(crate) fn memoisable<D: AsRef<PyDocOut>>(docs: &[D], movement: &[PyValue]) -> bool {
    !docs.iter().any(|d| open_task(d.as_ref())) && !movement.iter().any(truthy)
}
