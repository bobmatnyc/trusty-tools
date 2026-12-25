//! What keeps an index resident while work is owed to a live job (#14094).
//!
//! Why: every unload path asked only whether `reindex_progress` read
//! `Running`. An index was unloaded in the middle of its embed pass, and the
//! pass went on writing to an indexer no request could reach. No existing
//! signal covers a job from end to end: the per-index permit misses a queued,
//! paused or claimed job, and the queue misses a component catch-up and the
//! end of a reindex.
//! What: a process-global table of holds. [`hold_index`] adds one and the
//! returned [`UnloadHold`] removes it on drop, so a return, an error, a
//! dropped task and a panic all release it. [`unload_hold`] answers who holds
//! an index; a held per-index permit counts too. [`detach_unless_held`] runs
//! the last check and the detach as one step.
//! Lock order: the table lock is taken first and released before any await.
//! Under it only the per-index permit map and the index registry are read, and
//! no caller takes a hold while it has a guard on either.
//! Test: this module's `tests`; end to end in
//! `service::server::embed_hold_14094_tests`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use super::permit_holder::index_permit_holder;
use super::semaphore::index_task_in_flight;
use crate::core::registry::IndexId;

/// The job a hold belongs to; the label is what logs name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HoldReason {
    /// A reindex, from its claim until its embed pass is queued.
    Reindex,
    /// An embed pass or catch-up: about to be queued, queued, paused, running.
    Embedding,
    /// A restore between registering its index and queueing the owed pass.
    Restore,
}

impl HoldReason {
    fn label(self) -> &'static str {
        match self {
            Self::Reindex => "reindex",
            Self::Embedding => "embedding",
            Self::Restore => "restore",
        }
    }
}

#[derive(Debug)]
struct Hold {
    id: IndexId,
    reason: HoldReason,
    since: Instant,
}

type Holds = HashMap<u64, Hold>;

/// The table, recovered from poisoning: a hold must always be removable, or
/// its index could never be unloaded again.
fn holds() -> MutexGuard<'static, Holds> {
    static HOLDS: OnceLock<Mutex<Holds>> = OnceLock::new();
    HOLDS
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// Keeps one index resident until it drops (#14094).
#[must_use = "the index may be unloaded as soon as this guard drops"]
#[derive(Debug)]
pub struct UnloadHold(u64);

impl Drop for UnloadHold {
    fn drop(&mut self) {
        holds().remove(&self.0);
    }
}

/// Keep `id` resident until the returned guard drops (#14094).
///
/// What: holds stack, so two jobs on one index each keep it.
/// Test: `a_hold_lasts_until_its_last_guard_drops`,
/// `a_panicking_holder_releases_its_index`.
pub fn hold_index(id: &IndexId, reason: HoldReason) -> UnloadHold {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let key = NEXT.fetch_add(1, Ordering::Relaxed);
    let hold = Hold {
        id: id.clone(),
        reason,
        since: Instant::now(),
    };
    holds().insert(key, hold);
    UnloadHold(key)
}

/// Why an index may not be unloaded now, and for how long that has held.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct HeldIndex {
    pub(crate) reason: &'static str,
    /// `None` when only the per-index permit shows the job; it has no start time.
    pub(crate) held_for: Option<Duration>,
}

impl std::fmt::Display for HeldIndex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.held_for {
            Some(held) => write!(f, "{} for {}s", self.reason, held.as_secs()),
            None => f.write_str(self.reason),
        }
    }
}

/// The oldest hold on `id`, else the task holding its per-index permit.
fn held_in(table: &Holds, id: &IndexId) -> Option<HeldIndex> {
    let oldest = table
        .values()
        .filter(|h| &h.id == id)
        .min_by_key(|h| h.since);
    if let Some(hold) = oldest {
        return Some(HeldIndex {
            reason: hold.reason.label(),
            held_for: Some(hold.since.elapsed()),
        });
    }
    index_task_in_flight(id).then(|| HeldIndex {
        reason: index_permit_holder(id).unwrap_or("index_task"),
        held_for: None,
    })
}

/// What keeps `id` resident now, or `None` when it may be unloaded (#14094).
///
/// Test: `a_hold_lasts_until_its_last_guard_drops`,
/// `a_held_permit_counts_as_a_hold_and_names_its_holder`.
pub(crate) fn unload_hold(id: &IndexId) -> Option<HeldIndex> {
    held_in(&holds(), id)
}

/// Run `detach` unless `id` is held; the check and the detach are one step.
///
/// Why: a check followed by a separate detach leaves room for a job to start
/// between them. Here a hold is either seen, or taken after the detach.
/// What: runs `detach` under the table lock, so it must be short, must not
/// await, and must not take or read a hold.
/// Test: `a_held_index_is_never_detached`.
pub(crate) fn detach_unless_held<T>(
    id: &IndexId,
    detach: impl FnOnce() -> T,
) -> Result<T, HeldIndex> {
    let table = holds();
    match held_in(&table, id) {
        Some(held) => Err(held),
        None => Ok(detach()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::reindex::{index_semaphore, mark_index_permit_holder};

    /// Two holds on one index keep it until both drop; another index is free.
    #[test]
    fn a_hold_lasts_until_its_last_guard_drops() {
        let id = IndexId::new("unload-hold-stack-14094");
        assert_eq!(unload_hold(&id), None);
        let first = hold_index(&id, HoldReason::Reindex);
        let second = hold_index(&id, HoldReason::Embedding);
        let held = unload_hold(&id).expect("held");
        assert_eq!(held.reason, "reindex", "the oldest hold is named");
        assert!(held.held_for.is_some(), "a hold reports how long");
        assert!(held.to_string().starts_with("reindex for "), "{held}");
        assert_eq!(unload_hold(&IndexId::new("unload-hold-other-14094")), None);

        drop(first);
        assert_eq!(unload_hold(&id).expect("held").reason, "embedding");
        drop(second);
        assert_eq!(unload_hold(&id), None);
    }

    /// A holder that panics releases its index, so no index is held forever.
    #[test]
    fn a_panicking_holder_releases_its_index() {
        let id = IndexId::new("unload-hold-panic-14094");
        let inner = id.clone();
        let ended = std::thread::spawn(move || {
            let _hold = hold_index(&inner, HoldReason::Restore);
            panic!("injected holder panic (#14094)");
        })
        .join();
        assert!(ended.is_err(), "premise: the holder panicked");
        assert_eq!(unload_hold(&id), None);
    }

    /// A task that shows only as the per-index permit holds its index too.
    #[tokio::test]
    async fn a_held_permit_counts_as_a_hold_and_names_its_holder() {
        let id = IndexId::new("unload-hold-permit-14094");
        let permit = index_semaphore(&id).acquire_owned().await.expect("permit");
        let anonymous = unload_hold(&id).expect("held");
        assert_eq!(anonymous.to_string(), "index_task");
        assert_eq!(anonymous.held_for, None);
        {
            let _mark = mark_index_permit_holder(&id, "migration");
            assert_eq!(unload_hold(&id).expect("held").reason, "migration");
        }
        drop(permit);
        assert_eq!(unload_hold(&id), None);
    }

    /// The detach runs only when nothing holds the index.
    #[test]
    fn a_held_index_is_never_detached() {
        let id = IndexId::new("unload-hold-detach-14094");
        let hold = hold_index(&id, HoldReason::Embedding);
        let refused = detach_unless_held(&id, || 7);
        assert_eq!(refused.expect_err("refused").reason, "embedding");
        drop(hold);
        assert_eq!(detach_unless_held(&id, || 7), Ok(7));
    }
}
