//! The `GET /api/<coll>` response memo: the early ETag check and the
//! memoised view body (#13585).
//!
//! Why: with the parsed lists memoised (`store::py::memo`), a poll still
//! copied every doc of the view, annotated it, serialised it and hashed it
//! before it could answer 304; the history view did so over every closed
//! item (#13585, parent #12717).
//! What: [`ViewMemo`] keeps, per collection and sorted query, the last body
//! and ETag with the list-memo generation and the stat of the annotation's
//! file inputs ([`stamps`]) they were built from. An entry answers only
//! while that generation is still the memo's, the inputs' stat is unchanged
//! (the project mapping, seen on the next request), and for at most
//! [`LIST_MAX_AGE_NS`] after it was built, so it inherits the list memo's
//! settle, age, single-revalidate and invalidate-on-write contract. A
//! response that annotates an open task (movement, the messages scan) is
//! time-dependent and never memoised ([`memoisable`]). [`query_basis`] is
//! the unambiguous query text the ETag hashes; the key is the raw query.
//! The memo holds at most [`MAX_BYTES`] of body; an insert that would pass
//! it starts the memo over, and a larger body is never memoised.
//! Test: `a_matching_etag_is_a_304_without_building_the_body`,
//! `repeated_history_polls_build_the_body_once`,
//! `a_dispatch_write_yields_a_fresh_etag`, `a_changed_store_yields_a_fresh_etag`,
//! `a_failed_rebuild_never_answers_from_the_old_entry`,
//! `an_aged_entry_is_rebuilt`, `an_open_task_view_is_not_memoised`,
//! `a_project_mapping_change_is_seen_on_the_next_get`,
//! `a_missing_mapping_file_is_a_stable_key`, `colliding_queries_get_their_own_bodies`,
//! `repeated_keys_in_another_order_get_their_own_bodies`,
//! `the_view_memo_never_holds_more_than_its_byte_cap`,
//! `a_body_over_the_byte_cap_is_not_memoised`.

use std::collections::HashMap;
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use crate::dashboard::store::py::{LIST_MAX_AGE_NS, PyDocOut};
use crate::pyjson_load::PyValue;
use crate::pyval::{get, truthy};
use crate::tasks::track::annotate::CLOSED_STATUSES;

/// Distinct queries kept, a secondary bound behind [`MAX_BYTES`] (a client
/// can vary the query freely; the page sends a handful).
const MAX_ENTRIES: usize = 64;

/// Why: 64 history bodies at ~22 MB each would hold ~1.4 GB of memory.
// #13585: total body bytes held, past which an insert starts the memo over.
const MAX_BYTES: usize = 100 * 1024 * 1024;

/// A file's `(mtime_ns, size, inode)`; `None` when it cannot be stat'ed.
pub(crate) type Stamp = Option<(i128, u64, u64)>;

/// Why: the computed `project` field reads files outside the store; their
/// change must miss the memo on the next request (#13585).
/// What: each path's stat; a missing or unstatable file is `None`, the
/// value its reader also treats as "no mapping", never an error.
/// Test: `a_missing_mapping_file_is_a_stable_key`.
pub(crate) fn stamps(paths: &[PathBuf]) -> Vec<Stamp> {
    paths
        .iter()
        .map(|p| {
            let m = std::fs::metadata(p).ok()?;
            let ns = i128::from(m.mtime()) * 1_000_000_000 + i128::from(m.mtime_nsec());
            Some((ns, m.len(), m.ino()))
        })
        .collect()
}

/// `%`, `&` and `=` percent-encoded: a pair's text no other pair shares.
fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '%' | '&' | '=' => out.push_str(&format!("%{:02X}", c as u32)),
            _ => out.push(c),
        }
    }
    out
}

/// Why: decoded `status=a%26view%3Dhistory` and `status=a&view=history`
/// joined to one text, so one query could get the other's body or 304
/// (#13585).
/// What: the sorted `k=v` pairs joined by `&`, as the oracle's ETag hashed
/// them, when that text is unambiguous (no `&` or `=` in a key, no `&` in a
/// value), so every such ETag is unchanged; otherwise `&` and the sorted
/// pairs with `%`, `&`, `=` percent-encoded. The plain form never starts
/// with `&`, so the two forms cannot meet.
/// Test: `colliding_queries_get_their_own_bodies`.
pub(crate) fn query_basis(q: &[(String, Vec<String>)]) -> String {
    let plain = q
        .iter()
        .all(|(k, vs)| !k.contains(['&', '=']) && vs.iter().all(|v| !v.contains('&')));
    let mut pairs: Vec<String> = q
        .iter()
        .flat_map(|(k, vs)| {
            vs.iter().map(move |v| match plain {
                true => format!("{k}={v}"),
                false => format!("{}={}", escape(k), escape(v)),
            })
        })
        .collect();
    pairs.sort();
    let joined = pairs.join("&");
    if plain { joined } else { format!("&{joined}") }
}

/// One memoised response.
#[derive(Clone)]
pub(crate) struct Entry {
    /// The list-memo generation the body was built from.
    pub(crate) generation: u64,
    /// The memo clock when the build began.
    pub(crate) built: i128,
    /// [`stamps`] of the annotation inputs, taken before the build.
    pub(crate) inputs: Vec<Stamp>,
    pub(crate) etag: String,
    pub(crate) body: Arc<[u8]>,
}

/// The entries and their total body bytes, under one lock.
#[derive(Default)]
struct Inner {
    entries: HashMap<String, Entry>,
    /// Running sum of every entry's `body.len()`; never above the byte cap.
    bytes: usize,
}

/// The memoised `GET /api/<coll>` responses of one server.
pub(crate) struct ViewMemo {
    inner: Mutex<Inner>,
    /// The byte cap: [`MAX_BYTES`], smaller only under test.
    max_bytes: usize,
}

impl Default for ViewMemo {
    fn default() -> Self {
        Self::with_max_bytes(MAX_BYTES)
    }
}

impl ViewMemo {
    /// A memo holding at most `max_bytes` of body (the test seam for the cap).
    pub(crate) fn with_max_bytes(max_bytes: usize) -> Self {
        Self {
            inner: Mutex::default(),
            max_bytes,
        }
    }

    /// The total body bytes held, summed over the entries.
    #[cfg(test)]
    pub(crate) fn bytes(&self) -> usize {
        let m = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        m.entries.values().map(|e| e.body.len()).sum()
    }

    /// Why: the early ETag check answers before any doc is read (#13585).
    /// What: the entry under `key` when it was built from `generation` and
    /// `inputs`, less than [`LIST_MAX_AGE_NS`] before `now`.
    /// Test: `a_matching_etag_is_a_304_without_building_the_body`,
    /// `an_aged_entry_is_rebuilt`, `a_project_mapping_change_is_seen_on_the_next_get`.
    pub(crate) fn get(
        &self,
        key: &str,
        generation: u64,
        inputs: &[Stamp],
        now: i128,
    ) -> Option<Entry> {
        let m = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        m.entries
            .get(key)
            .filter(|e| {
                e.generation == generation && e.inputs == inputs && now - e.built < LIST_MAX_AGE_NS
            })
            .cloned()
    }

    /// Why: a client can fill the memo with junk-query variants of a ~22 MB
    /// history body (#13585).
    /// What: drops any entry under `key`; a body over the byte cap is then
    /// not kept, so a refused insert is a miss. Otherwise clears the memo
    /// when [`MAX_ENTRIES`] is reached or the body would pass the byte cap,
    /// then inserts. Call only after the body was built whole.
    /// Test: `the_view_memo_never_holds_more_than_its_byte_cap`,
    /// `a_body_over_the_byte_cap_is_not_memoised`.
    pub(crate) fn put(&self, key: String, entry: Entry) {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let m = &mut *guard;
        if let Some(old) = m.entries.remove(&key) {
            m.bytes -= old.body.len();
        }
        let size = entry.body.len();
        if size > self.max_bytes {
            return;
        }
        if m.entries.len() >= MAX_ENTRIES || m.bytes + size > self.max_bytes {
            m.entries.clear();
            m.bytes = 0;
        }
        m.bytes += size;
        m.entries.insert(key, entry);
    }

    /// Drops every entry (a write through dispatch; the generations already
    /// moved, this frees the bodies).
    pub(crate) fn invalidate(&self) {
        let mut m = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        m.entries.clear();
        m.bytes = 0;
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
