//! `ColdIndexStore` — in-memory registry of deferred ("cold") indexes (#993).
//!
//! Why: indexes not in the top-N by recency are parked here at startup instead
//! of being loaded into `IndexRegistry`. The double-checked-lock pattern (via
//! per-index `Mutex<()>`) prevents concurrent double-loads of the same index.
//! What: two `DashMap`s — one for persisted metadata, one for loading gates.
//! Test: `cold_store_*` tests in the parent module's `tests` block.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

use dashmap::DashMap;

use crate::core::registry::IndexId;
use crate::service::persistence::{warmboot_sort_key, PersistedIndex};
use crate::service::warm_boot::BoundedRestoreOutcome;

/// Split `entries` into `(eager, cold)` based on a recency cap.
///
/// Why: the warm-boot loop in `start.rs` calls `restore_indexes` for the eager
/// slice (driven by `TRUSTY_WARMBOOT_MAX_INDEXES`) and registers the cold
/// slice into `ColdIndexStore` without loading them. Issue #2161 reuses this
/// exact ranking for a second caller: the runtime residency sweep
/// (`lazy_loader::residency::ids_to_park`) calls this with the *currently
/// resident* entries and `TRUSTY_MAX_RESIDENT_INDEXES` to decide which
/// already-loaded indexes to cold-park. Sharing one comparator means the
/// boot-time and runtime "keep the hottest N" decisions can never drift apart.
/// What: when `max_n` is `None` (env var unset), all entries are eager and the
/// cold list is empty (back-compat). When `max_n == Some(0)`, all entries go
/// cold. Otherwise the top-N most-recently-used entries are eager (sort key:
/// `max(last_queried_unix, last_indexed_unix)` descending; ties break by id
/// ascending so the split is deterministic across restarts).
/// The sort is stable: entries with the same sort key keep their original order
/// within the sorted group, then id-alpha tie-break.
/// Test: `select_warmboot_entries_*` in the parent module's `tests` block;
///       `ids_to_park_*` in `residency::tests` for the runtime-sweep reuse.
pub fn select_warmboot_entries(
    entries: Vec<PersistedIndex>,
    max_n: Option<usize>,
) -> (Vec<PersistedIndex>, Vec<PersistedIndex>) {
    let Some(n) = max_n else {
        // Back-compat: no cap → all eager, nothing cold.
        return (entries, Vec::new());
    };

    if n == 0 {
        return (Vec::new(), entries);
    }

    if entries.len() <= n {
        // All fit within the cap — nothing goes cold.
        return (entries, Vec::new());
    }

    // Sort descending by recency sort key, then ascending by id for tie-break.
    let mut sorted = entries;
    sorted.sort_by(|a, b| {
        let ka = warmboot_sort_key(a);
        let kb = warmboot_sort_key(b);
        kb.cmp(&ka).then_with(|| a.id.cmp(&b.id))
    });

    let cold = sorted.split_off(n);
    (sorted, cold)
}

/// Warm-boot's split: drop stale entries first, then apply the recency cap.
///
/// Why (#8275): the cap alone loaded the top N by recency however old the
/// stamp, so indexes untouched for days filled the boot set and the daemon
/// reached 8.7 GB six minutes after a restart. Filtering before the cut means
/// a stale index never takes a slot from a fresh one. Warm-boot only: the
/// residency sweep keeps calling [`select_warmboot_entries`] directly.
/// What: with `max_age = None` this is exactly [`select_warmboot_entries`].
/// Otherwise an entry is stale when its [`warmboot_sort_key`] is `0` (never
/// queried or indexed) or older than `now_unix - max_age`. Stale entries go
/// cold; the fresh rest go through the cap. A cold entry still lazy-loads on
/// its first query.
/// Test: `age_gate_keeps_only_the_fresh_entries_under_the_cap`,
/// `age_gate_zero_means_no_limit`, `age_gate_treats_never_queried_as_stale`
/// in `age_gate_8275_tests`.
pub fn select_fresh_warmboot_entries(
    entries: Vec<PersistedIndex>,
    max_n: Option<usize>,
    max_age: Option<std::time::Duration>,
    now_unix: u64,
) -> (Vec<PersistedIndex>, Vec<PersistedIndex>) {
    let Some(max_age) = max_age else {
        return select_warmboot_entries(entries, max_n);
    };
    let total = entries.len();
    let (fresh, mut stale): (Vec<_>, Vec<_>) = entries
        .into_iter()
        .partition(|e| used_within(e, max_age, now_unix));
    let (eager, mut cold) = select_warmboot_entries(fresh, max_n);
    cold.append(&mut stale);
    debug_assert_eq!(eager.len() + cold.len(), total, "age gate lost an entry");
    (eager, cold)
}

/// Whether `entry` was queried or indexed within `max_age` of `now_unix`; an
/// entry with no use stamp never was (#8275).
/// Test: `age_gate_treats_never_queried_as_stale`.
fn used_within(entry: &PersistedIndex, max_age: std::time::Duration, now_unix: u64) -> bool {
    let key = warmboot_sort_key(entry);
    key > 0 && key >= now_unix.saturating_sub(max_age.as_secs())
}

#[cfg(test)]
#[path = "age_gate_8275_tests.rs"]
mod age_gate_8275_tests;

/// Why an entry is parked in the cold store (#4250).
///
/// Why: the store held both populations in one `DashMap` with nothing to tell
/// them apart, so "deferred on purpose" and "failed and papered over" were the
/// same state — the same conflation PR #4718 removed from
/// `BoundedRestoreOutcome`. It is exactly why a timeout-skipped index stayed
/// dark: `list_indexes` omits every cold entry, boot reconcile walks
/// `registry.list()` and so never sees one, and only a query naming the id
/// verbatim would ever load it. A client that discovers indexes by listing
/// never names it, so it stayed invisible until a human restarted the daemon.
/// What: [`Self::TimedOut`] is a failure the daemon absorbed, and is what the
/// recovery pass drains; [`Self::ProbeSkipped`] waits for its volume. Every
/// other reason is policy: loading on first query is the correct, complete
/// behaviour. #14256: the policy reasons name which rule parked the index, for
/// the refusals. Each reason is recorded in the same insert as the entry, so no
/// reader sees an entry under another rule's reason.
/// Test: `cold_store_timed_out_cohort_excludes_deferred_entries`,
/// `a_boot_parked_index_status_names_the_boot_rule_and_says_retry`,
/// `a_cap_parked_index_status_names_the_resident_cap_and_says_retry`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColdReason {
    /// Parked on purpose, with no more specific rule recorded — lazy BY DESIGN
    /// (#993). Never proactively retried; a first query is what it waits for.
    Deferred,
    /// Not loaded at boot: older than the warm-boot age gate, or never used
    /// (#8275).
    BootStale,
    /// Not loaded at boot: outside the top-N by recency (#993).
    BootCap,
    /// Parked by the residency sweep, beyond the resident cap (#2161).
    ResidentCap,
    /// Parked by the residency sweep, idle outside the active set (#10533).
    ActiveSetGrace,
    /// Parked after its eager warm-boot restore timed out (#4087). The restore
    /// was slow, not wrong, and nothing else will come along to name this id —
    /// so it must be retried rather than left waiting for a query (#4250).
    TimedOut,
    /// Skipped at warm boot because its volume probe stalled (#12365). A lazy
    /// load re-probes the root first, so a still-stalled volume answers 503
    /// rather than hanging a request or failing the entry for good.
    ProbeSkipped,
}

impl ColdReason {
    /// The rule that parked the index, as a clause for a refusal (#14256).
    ///
    /// Test: `a_boot_parked_index_status_names_the_boot_rule_and_says_retry`,
    /// `a_cap_parked_index_status_names_the_resident_cap_and_says_retry`.
    pub fn describe(self) -> &'static str {
        match self {
            Self::Deferred => "it is loaded only when a search needs it",
            Self::BootStale => {
                "it was not loaded at daemon start because it has no recent use \
                 (TRUSTY_WARMBOOT_MAX_AGE_HOURS)"
            }
            // #6821: the boot cap falls back to the resident cap when unset.
            Self::BootCap => {
                "it was not loaded at daemon start because more recently used indexes \
                 filled the start-up cap (TRUSTY_WARMBOOT_MAX_INDEXES, or the resident \
                 cap when that is unset)"
            }
            Self::ResidentCap => {
                "it was unloaded because more recently used indexes fill the resident \
                 cap (TRUSTY_MAX_RESIDENT_INDEXES)"
            }
            Self::ActiveSetGrace => {
                "it was unloaded because it was idle and belongs to no active project \
                 (TRUSTY_RESIDENCY_GRACE_SECS)"
            }
            Self::TimedOut => {
                "its load at daemon start timed out (TRUSTY_WARMBOOT_INDEX_TIMEOUT_SECS)"
            }
            Self::ProbeSkipped => "its volume did not answer at daemon start",
        }
    }
}

/// A cold entry paired with an opaque identity token (issue #3995 round 5).
///
/// Why: `ColdIndexStore::mark_loaded`'s unconditional `entries.remove(id)` was
/// found (PR #3995 round 4 review) to blindly reap whatever is CURRENTLY
/// parked under `id` — including an entry a completely different writer
/// legitimately installed a moment ago, orphaning that writer's index in
/// neither the hot registry nor the cold store. `token` gives every insertion
/// a unique, comparable identity (`Arc::ptr_eq`, mirroring the exact
/// discipline `IndexRegistry::restore` already applies on the registry side)
/// so a caller can snapshot "the entry I observed" via `entry_token` and later
/// remove-if-unchanged via `mark_loaded_if` — never someone else's entry.
/// What: a plain `(PersistedIndex, Arc<()>)` pair; the `Arc<()>` carries no
/// data, only identity.
#[derive(Clone)]
struct ColdEntry {
    persisted: PersistedIndex,
    token: Arc<()>,
    /// #4250: why this entry is parked. Set by the store, never by a caller.
    reason: ColdReason,
}

/// In-memory registry of cold (not-yet-loaded) indexes.
///
/// Why (issue #993): indexes not in the top-N by recency are parked here at
/// startup. On first access via `get_or_load_index`, one background task loads
/// the index into the hot `IndexRegistry`. The per-index `Mutex<()>` prevents
/// concurrent double-loads.
///
/// Why (issue #1106): when `restore_fn` returns `false` (blocked volume,
/// missing root_path), the entry must be moved out of `entries` into
/// `failed_entries` so that (a) `indexes_lazy` only counts genuinely-restorable
/// pending indexes, (b) repeated queries for the same permanently-failed index
/// skip the expensive restore path and return a fast error, and (c) callers can
/// distinguish "not yet loaded" from "restore permanently failed".
///
/// What: three `DashMap`s — one for pending metadata (`entries`), one for
/// per-index loading gates, and one for permanently-failed index ids
/// (`failed_entries`). `len()` counts only `entries` (pending). `failed_len()`
/// counts `failed_entries`. Each `entries` value additionally carries an
/// identity token (issue #3995 round 5, see `ColdEntry`) so `mark_loaded_if`
/// can reap a specific, previously-observed entry without disturbing a
/// different one a concurrent writer installed under the same id since.
/// Test: `cold_store_*` tests in the parent module's `tests` block;
///       `cold_store_mark_failed_*` tests for the issue #1106 paths;
///       `cold_store_mark_loaded_if_*` for the round-5 identity guard.
#[derive(Clone, Default)]
pub struct ColdIndexStore {
    /// Persisted metadata (+ identity token) for each cold index, keyed by
    /// `IndexId`. Private: `ColdEntry` is store-internal, so cross-module
    /// readers (e.g. `loader.rs`) go through `get_persisted`/`entry_token`
    /// rather than reaching into this field directly.
    entries: Arc<DashMap<IndexId, ColdEntry>>,
    /// Per-index mutex preventing concurrent double-loads.
    loading_gates: Arc<DashMap<IndexId, Arc<tokio::sync::Mutex<()>>>>,
    /// Permanently-failed entries (issue #1106): indexes whose `restore_fn`
    /// returned `false`. These are evicted from `entries` so `len()` and
    /// `indexes_lazy` stay honest. Presence here signals "do not retry".
    ///
    /// Why: the value is `()` — we only need set semantics (O(1) membership
    /// test). A `DashMap<IndexId, ()>` gives that without an extra `HashSet`.
    /// What: populated by `mark_failed`; checked by `is_failed`.
    /// Test: `cold_store_mark_failed_*` unit tests.
    /// #5075 review MEDIUM: the value is the entry itself, not `()`. A
    /// restore-failed index used to drop its `PersistedIndex` on the floor, so
    /// `unregister_index` had no `root_path` to scrub from `roots.toml` — a
    /// colocated index reported `removed: true` and then resurrected on the
    /// next warm boot's rescan.
    failed_entries: Arc<DashMap<IndexId, PersistedIndex>>,
    /// Tracked `roots.toml` roots the warm-boot discovery scan skipped because
    /// their volume probe stalled (#12365). Their index ids are unknown until
    /// the root is scanned, so they are held by root, not by id.
    skipped_roots: Arc<DashMap<PathBuf, ()>>,
    /// #12810: ids whose restore is running, possibly detached after its
    /// deadline. Held by a [`RestoreInFlight`] guard until the restore ends.
    restores_in_flight: Arc<DashMap<IndexId, ()>>,
    /// #14256: when the first query since the park arrived, per id, until a
    /// complete reply is logged.
    first_queries: Arc<DashMap<IndexId, Instant>>,
    /// #14185: ids owed a reindex once their load ends; one task per id.
    deferred_reindexes: Arc<DashMap<IndexId, ()>>,
    /// #14194: ids whose running restore is a session warm's, with the flag
    /// `mark_failed` raises instead of latching. Held by [`WarmRestoreMark`].
    warm_restores: Arc<DashMap<IndexId, Arc<AtomicBool>>>,
}

/// Marks one id's running restore as a session warm's guess (#14194).
///
/// Why: a permanent failed mark is the answer to a search. A warm that meets
/// a volume not mounted yet must leave the later search its own try.
/// What: while it lives, [`ColdIndexStore::mark_failed`] on the id raises the
/// flag and keeps the cold entry. Dropping it restores the normal policy.
/// Test: `a_mark_during_a_warm_restore_keeps_the_cold_entry`.
pub struct WarmRestoreMark {
    set: Arc<DashMap<IndexId, Arc<AtomicBool>>>,
    id: IndexId,
}

impl Drop for WarmRestoreMark {
    fn drop(&mut self) {
        self.set.remove(&self.id);
    }
}

/// Marks one id's restore as running; dropping it clears the mark (#12810).
/// The same guard marks a deferred reindex (#14185), in a set of its own.
///
/// Why: a bounded restore keeps running on the blocking pool after its
/// deadline. A second restore started meanwhile opens the same redb file.
/// What: removes the id from the store's in-flight set on drop, so moving the
/// guard into the restore closure holds the mark until that closure ends.
/// Test: `restore_outlasting_the_deadline_answers_loading_then_serves`,
/// `cold_store_restore_in_flight_guard_clears_on_drop`.
pub struct RestoreInFlight {
    set: Arc<DashMap<IndexId, ()>>,
    id: IndexId,
}

impl Drop for RestoreInFlight {
    fn drop(&mut self) {
        self.set.remove(&self.id);
    }
}

impl ColdIndexStore {
    /// Why: zero-arg constructor for default state construction.
    /// What: creates empty DashMaps; no disk I/O.
    /// Test: `ColdIndexStore::default()`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a batch of cold entries at daemon startup.
    ///
    /// Why: `restore_indexes` calls this once with the "cold" slice returned by
    /// `select_warmboot_entries` so the store is populated before any query arrives.
    /// What: inserts each entry under its `IndexId`, each stamped with a fresh
    /// identity token (issue #3995 round 5). Idempotent (re-insert replaces —
    /// and mints a NEW token, so any `entry_token` a caller captured before
    /// this call is intentionally invalidated by it). Returns the freshly
    /// minted token for each entry, in the same order as `entries` — most
    /// callers (the bulk boot-time path) ignore this; `cold_park_index_inner`
    /// uses it to track its own single insertion (see `mark_loaded_if`).
    /// Test: `cold_store_register_and_contains`.
    pub fn register_cold_entries(&self, entries: Vec<PersistedIndex>) -> Vec<Arc<()>> {
        // #4250: everything through this door is deliberate deferral. The only
        // route to `ColdReason::TimedOut` is `park_if_parkable`, which already
        // gates on the typed restore outcome — so no caller can mislabel a
        // failure as policy or the reverse.
        self.register_with_reason(entries, ColdReason::Deferred)
    }

    /// Register the boot's cold slice, each entry under the rule that parked
    /// it (#14256).
    ///
    /// What: [`ColdReason::BootStale`] for an entry outside `max_age`, else
    /// [`ColdReason::BootCap`]; `max_age` and `now_unix` are the values
    /// [`select_fresh_warmboot_entries`] split on.
    /// Test: `a_boot_parked_index_status_names_the_boot_rule_and_says_retry`.
    pub fn register_boot_cold_entries(
        &self,
        entries: Vec<PersistedIndex>,
        max_age: Option<std::time::Duration>,
        now_unix: u64,
    ) {
        let (capped, stale) = entries
            .into_iter()
            .partition(|e| max_age.is_none_or(|age| used_within(e, age, now_unix)));
        self.register_with_reason(capped, ColdReason::BootCap);
        self.register_with_reason(stale, ColdReason::BootStale);
    }

    /// Why `id` is parked; `None` when it is not (#14256).
    pub fn park_reason(&self, id: &IndexId) -> Option<ColdReason> {
        self.entries.get(id).map(|kv| kv.value().reason)
    }

    /// Record `started` as the first query on parked `id` (#14256).
    ///
    /// What: no-op when `id` is not parked, or an earlier query is recorded.
    /// Test: `the_first_complete_reply_logs_its_time_from_the_first_query`.
    pub fn note_first_query(&self, id: &IndexId, started: Instant) {
        if self.contains(id) {
            self.first_queries.entry(id.clone()).or_insert(started);
        }
    }

    /// Take `id`'s first-query time, so it is reported once per park (#14256).
    pub fn take_first_query(&self, id: &IndexId) -> Option<Instant> {
        self.first_queries.remove(id).map(|(_, started)| started)
    }

    /// Insert entries under an explicit reason (#4250).
    ///
    /// Why: module-private so each public entry point hard-codes its own reason;
    /// #14256: `cold_park_index_inner` passes the rule its caller parks under.
    /// What: as `register_cold_entries`, stamping `reason` on each insertion.
    /// Test: `cold_store_timed_out_cohort_excludes_deferred_entries`.
    pub(super) fn register_with_reason(
        &self,
        entries: Vec<PersistedIndex>,
        reason: ColdReason,
    ) -> Vec<Arc<()>> {
        entries
            .into_iter()
            .map(|entry| {
                let id = IndexId::new(entry.id.clone());
                let token = Arc::new(());
                // #14256: a new park starts a new first-query clock.
                self.first_queries.remove(&id);
                self.entries.insert(
                    id,
                    ColdEntry {
                        persisted: entry,
                        token: token.clone(),
                        reason,
                    },
                );
                token
            })
            .collect()
    }

    /// Snapshot every entry parked because its eager restore TIMED OUT (#4250).
    ///
    /// Why: this is the cohort the recovery pass drains. Deferred entries are
    /// deliberately excluded — retrying them would defeat
    /// `TRUSTY_WARMBOOT_MAX_INDEXES`, loading exactly the indexes an operator
    /// asked the daemon not to load.
    /// What: clones out the persisted metadata of `TimedOut` entries only.
    /// Test: `cold_store_timed_out_cohort_excludes_deferred_entries`.
    pub fn timed_out_entries(&self) -> Vec<PersistedIndex> {
        self.entries
            .iter()
            .filter(|kv| kv.value().reason == ColdReason::TimedOut)
            .map(|kv| kv.value().persisted.clone())
            .collect()
    }

    /// How many entries are still parked from a restore timeout (#4250).
    ///
    /// Why: `/health` derives `warm_boot_degraded` from this LIVE count instead
    /// of the frozen boot-time `indexes_skipped_timeout`. Before this, the flag
    /// latched at boot and stayed true for the daemon's whole life even after
    /// every affected index came back — and, symmetrically, an index that never
    /// came back had no live signal of its own.
    /// What: counts `TimedOut` entries in `entries` (so it drops to zero as the
    /// recovery pass drains them). Excludes `failed_entries`, which
    /// `indexes_failed` already reports.
    /// Test: `cold_store_timed_out_cohort_excludes_deferred_entries`,
    /// `warm_boot_degraded_clears_once_the_timeout_cohort_drains`.
    pub fn timed_out_len(&self) -> usize {
        self.entries
            .iter()
            .filter(|kv| kv.value().reason == ColdReason::TimedOut)
            .count()
    }

    /// Park an index whose eager warm-boot restore timed out (#4087).
    ///
    /// Why: a warm-boot restore timeout previously tallied a counter and did
    /// NOTHING else. The entry reached neither the registry nor this store, so
    /// for the remainder of that boot the index simply did not exist:
    /// `list_indexes` omitted it, `search` 404'd it, and `search_all` could not
    /// even count it as skipped. A live daemon lost 11 indexes this way,
    /// recoverable only by a restart. A timeout is the *most* transient failure
    /// the daemon has — the restore was slow, not wrong — so dropping it is the
    /// least appropriate response available. Parking makes it recoverable
    /// through the machinery that already exists for deferred indexes:
    /// `get_or_load_index` lazy-loads it on first query, and [`Self::len`]
    /// folds it into `search_all`'s `cold_indexes_skipped` so an incomplete
    /// fan-out stays visible.
    ///
    /// **The parking DECISION lives here, not at the call site** (#4087 review
    /// BLOCK). The first version of this fix exposed a bare `park_timed_out` and
    /// let the warm-boot loops decide when to call it, which they did on
    /// `!completed` — i.e. on a panic as well as a timeout. That parked a
    /// genuinely broken index and let `/health` report it as lazy and therefore
    /// recoverable: exactly the "broken index masquerading as fine" failure
    /// #4087 exists to remove. Taking the typed
    /// [`BoundedRestoreOutcome`] and gating internally means no caller can make
    /// that mistake again — there is no longer a call site with a choice.
    ///
    /// What: parks `entry` iff `outcome.is_parkable()` (i.e. `TimedOut` only),
    /// logging a WARN that names the state change. `Completed` and `Panicked`
    /// are no-ops — the latter deliberately, so real breakage keeps failing
    /// loudly. Idempotent by replacement, so a second timeout for the same id
    /// simply re-parks it. Deliberately does NOT retry the restore inline — the
    /// abandoned blocking thread from the timeout may still hold the redb file,
    /// and the lazy-load path already handles that via the `DatabaseAlreadyOpen`
    /// retry and the #3659 open gate.
    /// Test: `timed_out_entry_is_parked_in_cold_store`,
    /// `panicked_restore_is_not_parked_in_cold_store`, and
    /// `completed_restore_is_not_parked_in_cold_store` in
    /// `service::server::tests_4087`.
    pub fn park_if_parkable(&self, entry: PersistedIndex, outcome: BoundedRestoreOutcome) {
        if !outcome.is_parkable() {
            return;
        }
        let id = entry.id.clone();
        // #4250: stamped `TimedOut`, not `Deferred`. Parking made the index
        // reachable by a query naming this id and by nothing else, which is not
        // recovery — `list_indexes` omits cold entries, so a client that
        // discovers indexes by listing never learns the id exists. The reason
        // is what lets `timeout_recovery` find it and drive it back.
        self.register_with_reason(vec![entry], ColdReason::TimedOut);
        tracing::warn!(
            index_id = %id,
            "warm-boot: index '{id}' timed out during eager restore — PARKED in the cold \
             store instead of being dropped for the rest of this boot (issue #4087), and \
             recorded as a TIMEOUT so the recovery pass retries it on a backoff rather \
             than waiting for a query that may never name it (issue #4250)."
        );
    }

    /// Park entries whose warm-boot volume probe stalled (#12365).
    ///
    /// Why: the boot used to drop these entries outright, so they reached
    /// neither the registry nor this store and answered index-not-found until
    /// a restart — on Linux, where every path shares one volume key, that was
    /// every index after one stall.
    /// What: inserts each entry as [`ColdReason::ProbeSkipped`] and logs one
    /// WARN per entry. `resolve_or_load_index` re-probes the root before it
    /// loads one of these.
    /// Test: `probe_stalled_entry_is_parked_cold_not_dropped`,
    /// `probe_skipped_index_waits_for_its_volume_then_loads`.
    pub fn park_probe_skipped(&self, entries: Vec<PersistedIndex>) {
        for entry in &entries {
            tracing::warn!(
                index_id = %entry.id,
                "warm-boot: index '{}' skipped because its volume probe stalled — PARKED \
                 cold; the first request after the volume answers loads it (#12365)",
                entry.id,
            );
        }
        self.register_with_reason(entries, ColdReason::ProbeSkipped);
    }

    /// True when `id` is parked because its warm-boot volume probe stalled.
    ///
    /// Test: `probe_skipped_index_waits_for_its_volume_then_loads`.
    pub fn is_probe_skipped(&self, id: &IndexId) -> bool {
        self.entries
            .get(id)
            .is_some_and(|e| e.value().reason == ColdReason::ProbeSkipped)
    }

    /// How many indexes and roots a warm-boot probe stall still holds back.
    ///
    /// Why (#12365): `/health` reports `indexes_skipped_tcc` from this live
    /// count, so an index that came back stops being reported as skipped.
    /// What: `ProbeSkipped` entries plus skipped `roots.toml` roots not yet
    /// rescanned; a loaded, failed or rescanned one has left.
    /// Test: `health_clears_the_probe_skip_once_the_index_loads`,
    /// `stalled_colocated_root_is_counted_then_rescanned`.
    pub fn probe_skipped_len(&self) -> usize {
        let entries = self
            .entries
            .iter()
            .filter(|kv| kv.value().reason == ColdReason::ProbeSkipped)
            .count();
        entries + self.skipped_roots.len()
    }

    /// How many of [`Self::probe_skipped_len`] sit on an external volume.
    ///
    /// Why (#12587): the probe-skip count also holds stalls on the boot volume
    /// and on Linux, where Full Disk Access is never the cause. Warm boot and
    /// `/health` name Full Disk Access only when this is non-zero.
    /// What: the same `ProbeSkipped` entries and skipped roots, filtered by
    /// [`crate::service::warm_boot::fda::is_external_root`], which reads no
    /// filesystem state.
    /// Test: `health_counts_only_external_probe_skips_as_external`.
    pub fn probe_skipped_external_len(&self) -> usize {
        use crate::service::warm_boot::fda::is_external_root;
        let entries = self
            .entries
            .iter()
            .filter(|kv| kv.value().reason == ColdReason::ProbeSkipped)
            .filter(|kv| is_external_root(&kv.value().persisted.root_path))
            .count();
        let roots = self
            .skipped_roots
            .iter()
            .filter(|kv| is_external_root(kv.key()))
            .count();
        entries + roots
    }

    /// Hold tracked roots whose boot discovery scan a probe stall skipped.
    ///
    /// Test: `stalled_colocated_root_is_counted_then_rescanned`.
    pub fn park_skipped_roots(&self, roots: Vec<PathBuf>) {
        for root in roots {
            tracing::warn!(
                root = %root.display(),
                "warm-boot: colocated root skipped because its volume probe stalled — \
                 held for a rescan once the volume answers (#12365)"
            );
            self.skipped_roots.insert(root, ());
        }
    }

    /// Snapshot the skipped roots still awaiting a rescan (#12365).
    pub fn skipped_roots(&self) -> Vec<PathBuf> {
        self.skipped_roots
            .iter()
            .map(|kv| kv.key().clone())
            .collect()
    }

    /// Forget a skipped root once it has been rescanned (#12365).
    pub fn clear_skipped_root(&self, root: &Path) {
        self.skipped_roots.remove(root);
    }

    /// True when `id` is in the cold store (registered but not yet loaded).
    ///
    /// Why: `get_or_load_index` uses this to decide whether a 404 is a genuine
    /// unknown index or a not-yet-loaded cold index. Returns `false` for
    /// permanently-failed entries (issue #1106) so callers do not re-enter the
    /// expensive restore path.
    /// What: O(1) DashMap lookup on `entries` only (not `failed_entries`).
    /// Test: `cold_store_register_and_contains`.
    pub fn contains(&self, id: &IndexId) -> bool {
        self.entries.contains_key(id)
    }

    /// True when `id` has previously failed to restore (issue #1106).
    ///
    /// Why: distinguishes "not registered at all" from "registered but
    /// permanently unrestorable". Callers use this to return a fast 503
    /// (`index_restore_failed`) without re-entering the expensive restore path.
    /// What: O(1) DashMap lookup on `failed_entries`.
    /// Test: `cold_store_mark_failed_is_failed` unit test.
    pub fn is_failed(&self, id: &IndexId) -> bool {
        self.failed_entries.contains_key(id)
    }

    /// Total number of cold (not-yet-loaded) entries.
    ///
    /// Why: reported on `GET /health` as `indexes_lazy` so operators can see how
    /// many indexes are still pending their first load. Does NOT include
    /// permanently-failed entries (issue #1106) — those are counted separately
    /// by `failed_len()` so the metric stays honest.
    /// What: `DashMap::len()` on `entries` only.
    /// Test: `cold_store_len`.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// True when no entries remain PENDING their first load.
    ///
    /// Why: cheap O(1) check used by callers that want to know whether the cold
    /// store has been drained of pending entries.
    /// What: checks only `entries` (pending). Does NOT account for permanently-
    /// failed entries — those are absent from `entries` and already counted
    /// separately by `failed_len()`. In other words, `is_empty()` returning
    /// `true` does NOT imply `failed_len() == 0`; it only means every registered
    /// cold entry has either been successfully loaded (via `mark_loaded`) or
    /// permanently failed (via `mark_failed`).
    /// Test: `cold_store_register_and_contains` and `cold_store_mark_failed_*`.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Number of indexes that permanently failed to restore (issue #1106).
    ///
    /// Why: reported on `GET /health` as `indexes_failed` so operators can
    /// distinguish "pending lazy load" from "restore permanently failed" —
    /// e.g. blocked volume or deleted root_path. Before this fix both appeared
    /// as "lazy pending", making the metric misleading.
    /// What: `DashMap::len()` on `failed_entries`.
    /// Test: `cold_store_mark_failed_failed_len` unit test.
    pub fn failed_len(&self) -> usize {
        self.failed_entries.len()
    }

    /// Count how many cold entries are in the provided id set.
    ///
    /// Why: `global_search_report` (PR #1103) needs to count cold indexes
    /// that a restricted fan-out caller requested but that were skipped because
    /// they are not yet hot. Providing a method here keeps the caller from
    /// iterating `entries` directly and coupling to the internal DashMap type.
    /// What: O(|ids|) DashMap lookups.
    /// Test: exercised by `test_global_search_surfaces_cold_indexes_skipped`.
    pub fn count_matching<I>(&self, ids: I) -> usize
    where
        I: IntoIterator,
        I::Item: AsRef<str>,
    {
        ids.into_iter()
            .filter(|s| self.entries.contains_key(&IndexId::new(s.as_ref())))
            .count()
    }

    /// Snapshot every currently-cold (pending) entry's persisted metadata.
    ///
    /// Why (issue #3993 second round — adversarial BLOCK): the write-side
    /// `root_path` collision guard (`find_root_path_collision`, shared by
    /// `create_index_report`, `relocate_index_report`, and the reindex
    /// `root_path` override) must treat a cold/unloaded entry's root_path as
    /// already claimed, exactly like a live handle's — otherwise a new
    /// registration can silently steal a pre-existing but not-yet-restored
    /// index's on-disk corpus with no race required at all (the cold entry
    /// just sits parked, untouched, before the write call arrives).
    /// What: clones every `entries` value out into a `Vec` (tens to low
    /// hundreds of entries in practice — the same order of magnitude
    /// `find_root_path_collision` already linear-scans for live handles, so
    /// this adds no new complexity class). Does NOT include `failed_entries`
    /// — a permanently-failed cold entry no longer owns a live claim on its
    /// root_path (its restore will never be retried, and its on-disk corpus,
    /// if any, is not held open by anything).
    /// Test: `create_index_rejects_root_path_owned_by_cold_entry`,
    /// `relocate_index_rejects_root_path_owned_by_cold_entry`,
    /// `reindex_root_override_rejects_collision_with_cold_entry` in
    /// `collision_3993_tests.rs`.
    pub fn snapshot(&self) -> Vec<PersistedIndex> {
        self.entries
            .iter()
            .map(|kv| kv.value().persisted.clone())
            .collect()
    }

    /// Fetch the persisted metadata for a single cold entry, if present.
    ///
    /// Why: `get_or_load_index` (`loader.rs`) needs the `PersistedIndex` to
    /// pass into `restore_fn`. `ColdEntry` (the `entries` value type) is
    /// private to this module — issue #3995 round 5 added the identity token
    /// alongside the persisted metadata — so cross-module readers go through
    /// this accessor instead of reaching into the field directly.
    /// What: O(1) DashMap lookup; clones the `PersistedIndex` out, dropping
    /// the identity token (irrelevant to this caller).
    /// Test: exercised by `get_or_load_index_loads_cold_index` (via
    /// `get_or_load_index`, the only caller).
    /// #5075 review MEDIUM: falls back to `failed_entries`, so a
    /// permanently-failed index still yields its `root_path` for the delete
    /// path's `roots.toml` scrub. `get_or_load_index` is unaffected — it only
    /// reaches this after `is_failed` has already short-circuited.
    pub(crate) fn get_persisted(&self, id: &IndexId) -> Option<PersistedIndex> {
        self.entries
            .get(id)
            .map(|kv| kv.value().persisted.clone())
            .or_else(|| self.failed_entries.get(id).map(|kv| kv.value().clone()))
    }

    /// The root of `id`'s pending cold entry; `None` for a failed or absent one.
    ///
    /// Why (#13265): a create on a parked id compares roots, and a failed entry
    /// must keep the re-create path, so [`Self::get_persisted`] does not fit.
    /// Test: `create_on_a_parked_id_answers_created_false_and_opens_no_second_indexer`,
    /// `create_over_a_failed_cold_entry_still_registers`.
    pub(crate) fn pending_root(&self, id: &IndexId) -> Option<PathBuf> {
        self.entries
            .get(id)
            .map(|kv| kv.value().persisted.root_path.clone())
    }

    /// Snapshot the identity token of `id`'s current cold entry, if any
    /// (issue #3995 round 5).
    ///
    /// Why: a caller about to perform a write that might race a concurrent
    /// cold-store mutation (e.g. the residency-sweep park, or a
    /// create/relocate/reindex handler about to reap what it believes is its
    /// own stale leftover) captures this token FIRST — before its own write —
    /// then passes it to `mark_loaded_if` afterward. This mirrors
    /// `IndexRegistry::get`'s role as the `expected` snapshot in the
    /// registry-side `Arc::ptr_eq` guard (`cold_park_index_inner`, round 4):
    /// the eventual reap only ever removes the SAME entry observed here —
    /// never a different one a concurrent writer installed in between.
    /// What: O(1) DashMap lookup; `None` means no cold entry was present at
    /// the moment of the call.
    /// Test: `cold_store_mark_loaded_if_*`.
    pub fn entry_token(&self, id: &IndexId) -> Option<Arc<()>> {
        self.entries.get(id).map(|kv| kv.value().token.clone())
    }

    /// Remove `id`'s cold entry only if it is still the exact entry
    /// identified by `expected_token` (issue #3995 round 5 CRITICAL).
    ///
    /// Why: `mark_loaded`'s unconditional removal is unsafe whenever the
    /// caller cannot prove the entry currently parked under `id` is the same
    /// one it intends to reap — see `mark_loaded`'s doc for the concrete
    /// orphan this closes. This is the identity-guarded counterpart,
    /// mirroring `IndexRegistry::restore`'s `Arc::ptr_eq` discipline on the
    /// registry side.
    /// What: `expected_token` is what `entry_token` (or the token returned by
    /// `register_cold_entries`) observed earlier. Removal proceeds only when
    /// the CURRENT token is `Arc::ptr_eq` to `expected_token` (both `Some`),
    /// or when both are `None` (nothing to remove either way — a harmless
    /// no-op). Any other combination means the entry changed since it was
    /// observed — e.g. a concurrent write installed a fresh entry, or a
    /// concurrent reap already removed the one that was there — so this call
    /// leaves the current state untouched rather than risk deleting an entry
    /// it does not recognize. The loading gate is always cleared regardless:
    /// it is a coordination mutex, not data, and a new one is lazily
    /// recreated on next access if still needed.
    /// Test: `cold_store_mark_loaded_if_removes_matching_token`,
    /// `cold_store_mark_loaded_if_leaves_mismatched_token`,
    /// `cold_store_mark_loaded_if_none_expected_and_none_present_is_noop`,
    /// `cold_store_mark_loaded_if_none_expected_but_entry_present_leaves_it`;
    /// end-to-end race reproduction in
    /// `cold_park_index_restores_concurrently_swapped_handle_instead_of_orphaning`
    /// and the create/relocate/reindex handler tests in
    /// `collision_3993_tests.rs`.
    pub fn mark_loaded_if(&self, id: &IndexId, expected_token: Option<Arc<()>>) {
        let current_token = self.entries.get(id).map(|kv| kv.value().token.clone());
        let should_remove = match (&current_token, &expected_token) {
            (Some(current), Some(expected)) => Arc::ptr_eq(current, expected),
            (None, None) => true,
            _ => false,
        };
        if should_remove {
            self.entries.remove(id);
        }
        self.loading_gates.remove(id);
    }

    /// Remove a cold entry after it has been successfully loaded into the hot registry.
    ///
    /// Why: once the index is in `IndexRegistry`, future `get_or_load_index` calls
    /// hit the hot-path branch and the cold entry is no longer needed.
    ///
    /// **CAUTION (issue #3995 round 4/5):** this removal is UNCONDITIONAL — it
    /// reaps whatever happens to be parked under `id` right now, with no way
    /// to tell "the stale leftover I mean to clean up" apart from "an entry a
    /// completely different concurrent writer legitimately installed a moment
    /// ago". Round 4 review proved this orphans an index (removed from the
    /// hot registry by a concurrent `cold_park_index`, then its freshly
    /// parked cold entry reaped right back out from under it by this call) in
    /// 2 of 10 possible interleavings between this method's callers
    /// (`create_index_report` / `relocate_index_report` / `reindex_report`'s
    /// override) and the residency-sweep park. Only call this UNGUARDED when
    /// the caller can prove no concurrent writer can be racing this exact
    /// `id` (e.g. `get_or_load_index`'s call is protected by the per-index
    /// `loading_gate` mutex AND `cold_park_index_inner`'s own in-flight guard,
    /// which refuses to park any id still present in the cold store — see
    /// `cold_park_index`'s doc). Every OTHER caller must use
    /// [`Self::mark_loaded_if`] with a token captured via [`Self::entry_token`]
    /// (or returned by [`Self::register_cold_entries`]) BEFORE its own write,
    /// so the reap only ever removes the entry it actually observed.
    /// What: removes the entry and its loading gate.
    /// Test: exercised by `get_or_load_index_loads_cold_index`.
    pub fn mark_loaded(&self, id: &IndexId) {
        self.entries.remove(id);
        self.loading_gates.remove(id);
    }

    /// Record that a cold index permanently failed to restore (issue #1106).
    ///
    /// Why: when `restore_fn` returns `false` (blocked volume, deleted
    /// root_path, or panic→false), the entry must be evicted from `entries`
    /// so that (a) `len()` / `indexes_lazy` decrements and stays honest, (b)
    /// the search handler's `cold_store.contains()` returns `false` preventing
    /// it from re-entering the expensive restore path, and (c) callers can
    /// detect the failure via `is_failed()` and return a fast, accurate 503.
    ///
    /// Policy: failure is permanent for the daemon's lifetime. If the underlying
    /// cause is transient (e.g. a volume that was temporarily unmounted), the
    /// operator should restart the daemon or use `POST /indexes` to re-register
    /// the index. This is conservative but safe: it prevents unbounded restore
    /// retry storms on every query.
    ///
    /// What: moves the id from `entries` to `failed_entries`, CARRYING the
    /// entry across (#5075 review MEDIUM) so the delete path can still recover
    /// its `root_path`; also removes the loading gate so it can be reclaimed.
    /// An id absent from `entries` (already failed, or never parked) leaves
    /// `failed_entries` untouched rather than inserting a rootless placeholder.
    /// Test: `cold_store_mark_failed_*` and
    ///       `get_or_load_index_restore_false_marks_failed` unit tests.
    /// #14194: during a [`WarmRestoreMark`] it only raises that mark's flag.
    pub fn mark_failed(&self, id: &IndexId) {
        if let Some(failed) = self.warm_restores.get(id) {
            failed.store(true, Ordering::Relaxed);
            return;
        }
        let removed = self.entries.remove(id);
        self.loading_gates.remove(id);
        if let Some((_, parked)) = removed {
            self.failed_entries.insert(id.clone(), parked.persisted);
        }
    }

    /// Forget an id completely — cold entry, failed marker, and loading gate.
    ///
    /// Why (#5075): `unregister_index` dropped the hot registration and the
    /// `indexes.toml` row but left this store's records behind, so the three
    /// cold-store guards #5057 added (`status.rs`, `files.rs`) kept answering
    /// `503 index_not_resident` / `index_restore_failed` forever for an id that
    /// no longer exists anywhere. That inverts the #5057 invariant that 404
    /// means "absent from every store" — after a DELETE the index IS absent, so
    /// a later `create_index` + reindex could never be reported as
    /// `INDEX_NOT_READY` again (the #4715 scenario).
    /// What: removes the id from `entries`, `failed_entries`, and
    /// `loading_gates`. Idempotent — an id in none of the three is a no-op, so
    /// the delete path can call it unconditionally. Deliberately NOT identity-
    /// guarded (unlike [`Self::mark_loaded_if`]): deregistration is a terminal
    /// operation on the id itself, so there is no newer record worth keeping.
    /// Test: `purge_removes_cold_and_failed_records` (also covers the
    /// unknown-id no-op) and `deleted_cold_parked_index_is_404_not_a_permanent_503`.
    pub fn purge(&self, id: &IndexId) {
        self.entries.remove(id);
        self.failed_entries.remove(id);
        self.loading_gates.remove(id);
        self.first_queries.remove(id);
    }

    /// Claim the in-flight mark for `id`'s restore (#12810).
    ///
    /// Why: see [`RestoreInFlight`]. What: `None` when a restore of `id` is
    /// already running; otherwise the guard that holds the mark.
    /// Test: `cold_store_restore_in_flight_guard_clears_on_drop`.
    pub fn begin_restore(&self, id: &IndexId) -> Option<RestoreInFlight> {
        Self::claim(&self.restores_in_flight, id)
    }

    /// Claim the one deferred reindex `id` may have (#14185); `None` while a
    /// task already owes it.
    /// Test: `a_second_refusal_starts_no_second_task_14185`.
    pub(crate) fn begin_deferred_reindex(&self, id: &IndexId) -> Option<RestoreInFlight> {
        Self::claim(&self.deferred_reindexes, id)
    }

    /// Insert `id` into `set`, or `None` when it is already there.
    fn claim(set: &Arc<DashMap<IndexId, ()>>, id: &IndexId) -> Option<RestoreInFlight> {
        match set.entry(id.clone()) {
            dashmap::mapref::entry::Entry::Occupied(_) => None,
            dashmap::mapref::entry::Entry::Vacant(v) => {
                v.insert(());
                Some(RestoreInFlight {
                    set: Arc::clone(set),
                    id: id.clone(),
                })
            }
        }
    }

    /// Mark `id`'s restore as a session warm's; the caller holds the
    /// [`RestoreInFlight`] guard and drops this one first. See
    /// [`WarmRestoreMark`].
    /// Test: `a_mark_during_a_warm_restore_keeps_the_cold_entry`.
    pub fn begin_warm_restore(&self, id: &IndexId, failed: Arc<AtomicBool>) -> WarmRestoreMark {
        self.warm_restores.insert(id.clone(), failed);
        WarmRestoreMark {
            set: Arc::clone(&self.warm_restores),
            id: id.clone(),
        }
    }

    /// Whether a restore of `id` is running (#12810).
    pub fn is_restore_in_flight(&self, id: &IndexId) -> bool {
        self.restores_in_flight.contains_key(id)
    }

    /// Drop a stale failed mark once `id` registered successfully (#12810).
    ///
    /// Why: a failed mark used to outlive the registration that disproved it,
    /// so the next residency park made every query answer
    /// `index_restore_failed` until a restart.
    /// Test: `on_demand_registration_clears_a_stale_failed_mark`.
    pub fn clear_failed(&self, id: &IndexId) {
        self.failed_entries.remove(id);
    }

    /// Acquire or create the per-index loading gate.
    ///
    /// Why: double-checked lock — two concurrent queries for the same cold index
    /// must not both try to restore it simultaneously. The first acquires the
    /// Mutex; the second blocks until the first finishes, then re-checks the hot
    /// registry and returns immediately.
    /// What: inserts a fresh `Arc<Mutex<()>>` if not already present; returns the
    /// existing one otherwise. Returns `None` when the id is not in the cold store.
    /// Test: exercised by concurrent-load tests.
    pub fn loading_gate(&self, id: &IndexId) -> Option<Arc<tokio::sync::Mutex<()>>> {
        if !self.entries.contains_key(id) {
            return None;
        }
        Some(
            self.loading_gates
                .entry(id.clone())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
                .clone(),
        )
    }
}
