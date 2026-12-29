//! The byte budget that bounds resident index memory (#14094 C2).
//!
//! Why: the resident cap counts indexes, not bytes, and tm's active-set pins
//! bypass it, so 26 pins against a cap of 16 left the daemon at ~15.5 GB
//! (brief ts-memory-growth-2026-12-22, section 1). A byte budget that counts
//! every resident index, pins included, is what bounds the footprint.
//! What: [`ResidentBudget`] is a ledger under one `std::sync::Mutex`: the
//! charge of every resident index, the reservation of every load in flight,
//! and the last charge seen per id (the next load's estimate).
//! [`ResidentBudget::try_reserve`] admits a load only when charges plus
//! reservations plus the load fit the budget, so two loads that together
//! exceed it can never both be admitted. The lock is never held across an
//! `.await`, so admission cannot deadlock.
//!
//! Estimate method ([`estimate_resident_bytes`]): a resident index is charged
//! at its FULLY HYDRATED ceiling, `chunk_count x 10 KiB + 64 MiB`, whatever its
//! current hydration, so an in-place rehydrate never grows past its charge.
//! Basis: 8.8-8.9 KB/chunk hydrated, measured on the Studio host, plus
//! ~1.4 KB/chunk of floor ((3.5 GB floor - 24 x 64 MiB redb caches) / 1.44 M
//! chunks), and the 64 MiB redb page cache per corpus
//! (`core/corpus/tables.rs` `DEFAULT_REDB_CACHE_MB`). Admission, the
//! too-large refusal and the post-load charge all use this one formula; a
//! cold index's chunk count comes from `indexes.toml` `resident_chunks`
//! across restarts. Only an index never charged anywhere falls back to its
//! on-disk store size (see `budget_admit::pre_load_estimate`), and the load
//! itself is re-checked with the formula before it registers
//! (`budget_admit::admit_at_register`).
//! Test: `resident_budget_14094_tests`.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard};

use serde::Serialize;

/// The env var naming the resident-index byte budget, in MiB.
pub const RESIDENT_INDEX_BUDGET_MB_ENV: &str = "TRUSTY_RESIDENT_INDEX_BUDGET_MB";

/// Default budget: 8 GiB of resident index bytes.
///
/// Basis (#14094, brief ts-memory-growth-2026-12-22, sections 1 and 4a): the
/// observed footprint was ~15.5 GB with 1.09 M hydrated chunks; the brief's
/// runtime cut targets a ~11 GB process high water (90% of 12288 MB). 8 GiB of
/// index bytes plus the embedder sidecar and runtime (~1-2 GB) stays under it,
/// and still holds the two largest hydrated indexes together (380 k + 291 k
/// chunks = ~6.5 GiB at 10 KiB/chunk). `0` or `off` disables the budget.
pub const DEFAULT_RESIDENT_INDEX_BUDGET_MB: u64 = 8 * 1024;

/// Charged bytes per durable chunk at full hydration (see the module doc).
pub const BYTES_PER_CHUNK: u64 = 10 * 1024;

/// Charged bytes per resident index: its redb page cache (64 MiB default).
pub const BYTES_PER_INDEX: u64 = 64 * 1024 * 1024;

/// Seconds a caller refused for capacity is told to wait before retrying.
pub const CAPACITY_RETRY_AFTER_SECS: u64 = 5;

/// The resident charge of an index holding `chunks` durable chunks.
/// Test: `estimate_is_chunks_times_ten_kib_plus_the_redb_cache`.
pub fn estimate_resident_bytes(chunks: u64) -> u64 {
    chunks
        .saturating_mul(BYTES_PER_CHUNK)
        .saturating_add(BYTES_PER_INDEX)
}

/// Why a load was refused for capacity. Both variants are retryable: the
/// first clears when an operator raises the budget, the second when an
/// in-flight load or query finishes and frees an eviction candidate.
///
/// Test: `an_index_larger_than_the_budget_is_refused_as_too_large`,
/// `two_simultaneous_loads_over_budget_admit_one_and_refuse_the_other`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CapacityError {
    #[error(
        "index '{index_id}' needs {needed_bytes} bytes, more than the whole resident \
         index budget of {budget_bytes} bytes ({RESIDENT_INDEX_BUDGET_MB_ENV})"
    )]
    TooLarge {
        index_id: String,
        needed_bytes: u64,
        budget_bytes: u64,
    },
    #[error(
        "index '{index_id}' needs {needed_bytes} bytes; {available_bytes} of the \
         {budget_bytes}-byte resident index budget are free and nothing more can be \
         evicted now"
    )]
    Full {
        index_id: String,
        needed_bytes: u64,
        available_bytes: u64,
        budget_bytes: u64,
    },
}

/// The ledger's totals, as `/health` reports them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct BudgetTotals {
    /// `None` when the budget is disabled.
    pub budget_bytes: Option<u64>,
    pub charged_bytes: u64,
    pub reserved_bytes: u64,
}

/// The answer of [`ResidentBudget::try_reserve`].
pub enum Reserve {
    /// The load fits; hold the reservation until the load ends.
    Admitted(Reservation),
    /// Another load of the same id holds a reservation; share its load.
    Shared,
    /// The load would exceed the budget by this many bytes.
    Deficit(u64),
    /// The load alone exceeds the whole budget.
    TooLarge,
}

/// The answer of [`ResidentBudget::commit_at_register`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fit {
    /// Charged; register the index, then call [`ResidentBudget::registered`].
    Committed,
    /// The charge would exceed the budget by this many bytes.
    Deficit(u64),
    /// The charge alone exceeds the whole budget.
    TooLarge,
}

#[derive(Default)]
struct Ledger {
    charged: HashMap<String, u64>,
    reserved: HashMap<String, u64>,
    known: HashMap<String, u64>,
    /// Reservations a request made: their load may evict LRQ indexes.
    evict_ok: HashSet<String>,
    /// Charged at registration, not yet in the registry: kept by
    /// [`ResidentBudget::retain_charged`].
    registering: HashSet<String>,
    /// The last refusal at registration, for the next caller to report.
    refused: HashMap<String, CapacityError>,
}

impl Ledger {
    fn used_excluding(&self, id: &str) -> u64 {
        let charged: u64 = self
            .charged
            .iter()
            .filter(|(k, _)| k.as_str() != id)
            .map(|(_, v)| *v)
            .sum();
        charged.saturating_add(self.reserved.values().sum())
    }

    /// Charges and reservations of every id but `id`.
    fn used_by_others(&self, id: &str) -> u64 {
        let others = |m: &HashMap<String, u64>| -> u64 {
            m.iter()
                .filter(|(k, _)| k.as_str() != id)
                .map(|(_, v)| *v)
                .sum()
        };
        others(&self.charged).saturating_add(others(&self.reserved))
    }
}

/// The resident-index byte ledger. See the module doc.
pub struct ResidentBudget {
    budget_bytes: Option<u64>,
    inner: Mutex<Ledger>,
}

/// A load's claim on budget bytes; dropping it releases the claim.
///
/// What: [`Reservation::commit`] turns the claim into a resident charge under
/// the same lock, so the bytes are never uncounted between the two.
#[must_use = "a dropped reservation releases its bytes at once"]
pub struct Reservation {
    claim: Option<(Arc<ResidentBudget>, String)>,
}

impl Reservation {
    /// Charge `bytes` for the loaded index and release the reservation.
    pub fn commit(mut self, bytes: u64) {
        if let Some((budget, id)) = self.claim.take() {
            let mut ledger = budget.lock();
            ledger.reserved.remove(&id);
            ledger.evict_ok.remove(&id);
            ledger.charged.insert(id.clone(), bytes);
            ledger.known.insert(id, bytes);
        }
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        if let Some((budget, id)) = self.claim.take() {
            let mut ledger = budget.lock();
            ledger.reserved.remove(&id);
            ledger.evict_ok.remove(&id);
        }
    }
}

/// Parse a `TRUSTY_RESIDENT_INDEX_BUDGET_MB` value into bytes.
///
/// What: unset or empty is [`DEFAULT_RESIDENT_INDEX_BUDGET_MB`]; `off` or `0`
/// is `None` (disabled); a `u64` is MiB; anything else warns and uses the
/// default.
/// Test: `budget_env_parses_default_off_and_value`.
pub fn parse_budget_bytes(raw: Option<&str>) -> Option<u64> {
    let mib = match raw.map(str::trim).filter(|v| !v.is_empty()) {
        None => DEFAULT_RESIDENT_INDEX_BUDGET_MB,
        Some(v) if v.eq_ignore_ascii_case("off") => 0,
        Some(v) => v.parse::<u64>().unwrap_or_else(|_| {
            tracing::warn!(
                "{RESIDENT_INDEX_BUDGET_MB_ENV}={v:?} is not a number of MiB or `off`; \
                 using the default ({DEFAULT_RESIDENT_INDEX_BUDGET_MB} MiB)"
            );
            DEFAULT_RESIDENT_INDEX_BUDGET_MB
        }),
    };
    (mib > 0).then(|| mib.saturating_mul(1024 * 1024))
}

impl ResidentBudget {
    /// A ledger bounded by `budget_bytes`; `None` admits every load.
    pub fn new(budget_bytes: Option<u64>) -> Self {
        Self {
            budget_bytes,
            inner: Mutex::new(Ledger::default()),
        }
    }

    /// A ledger bounded by `TRUSTY_RESIDENT_INDEX_BUDGET_MB`.
    pub fn from_env() -> Self {
        Self::new(parse_budget_bytes(
            std::env::var(RESIDENT_INDEX_BUDGET_MB_ENV).ok().as_deref(),
        ))
    }

    fn lock(&self) -> MutexGuard<'_, Ledger> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The budget in bytes, or `None` when disabled.
    pub fn budget_bytes(&self) -> Option<u64> {
        self.budget_bytes
    }

    /// Claim `needed` bytes for loading `id`.
    ///
    /// What: one lock. `Shared` when `id` already holds a reservation;
    /// `TooLarge` when `needed` alone exceeds the budget; `Admitted` when the
    /// charges of every other index plus every reservation plus `needed` fit;
    /// else `Deficit` with the bytes over. A disabled budget always admits.
    /// Postcondition: after `Admitted`, charges + reservations <= budget
    /// whenever they were before.
    /// Test: `two_simultaneous_loads_over_budget_admit_one_and_refuse_the_other`,
    /// `a_second_load_of_the_same_index_shares_the_reservation`.
    pub fn try_reserve(self: &Arc<Self>, id: &str, needed: u64) -> Reserve {
        let Some(budget) = self.budget_bytes else {
            return Reserve::Admitted(Reservation { claim: None });
        };
        let mut ledger = self.lock();
        if ledger.reserved.contains_key(id) {
            return Reserve::Shared;
        }
        if needed > budget {
            return Reserve::TooLarge;
        }
        let total = ledger.used_excluding(id).saturating_add(needed);
        if total > budget {
            return Reserve::Deficit(total - budget);
        }
        ledger.reserved.insert(id.to_string(), needed);
        Reserve::Admitted(Reservation {
            claim: Some((Arc::clone(self), id.to_string())),
        })
    }

    /// Record `bytes` as the charge of resident `id`; answers whether the
    /// charge differs from the last one known.
    pub fn charge(&self, id: &str, bytes: u64) -> bool {
        let mut ledger = self.lock();
        ledger.charged.insert(id.to_string(), bytes);
        ledger.known.insert(id.to_string(), bytes) != Some(bytes)
    }

    /// Charge `bytes` for resident `id` only when it holds no charge yet.
    /// Test: `a_warm_booted_set_over_budget_then_a_cold_load_never_overshoots`.
    pub fn charge_if_absent(&self, id: &str, bytes: u64) {
        let mut ledger = self.lock();
        if !ledger.charged.contains_key(id) {
            ledger.charged.insert(id.to_string(), bytes);
            ledger.known.entry(id.to_string()).or_insert(bytes);
        }
    }

    /// Remember `bytes` as the estimate for `id` without charging it.
    pub fn note_known(&self, id: &str, bytes: u64) {
        self.lock().known.insert(id.to_string(), bytes);
    }

    /// Drop the charge of an evicted `id`; answers the bytes released. The
    /// last charge stays known as the next load's estimate.
    pub fn release(&self, id: &str) -> Option<u64> {
        self.lock().charged.remove(id)
    }

    /// Drop the charge of every id `resident` rejects, except an id being
    /// registered now.
    pub fn retain_charged(&self, resident: impl Fn(&str) -> bool) {
        let mut ledger = self.lock();
        let Ledger {
            charged,
            registering,
            ..
        } = &mut *ledger;
        charged.retain(|id, _| registering.contains(id) || resident(id));
    }

    /// Let the load holding `id`'s reservation evict LRQ indexes to fit.
    pub fn allow_evict(&self, id: &str) {
        let mut ledger = self.lock();
        if ledger.reserved.contains_key(id) {
            ledger.evict_ok.insert(id.to_string());
        }
    }

    /// Whether the load of `id` may evict LRQ indexes (a request holds it).
    pub fn may_evict(&self, id: &str) -> bool {
        self.lock().evict_ok.contains(id)
    }

    /// Charge `bytes` for `id` just before it is registered, if they fit.
    ///
    /// What (#14094 N1): one lock. Fits when the charges and reservations of
    /// every OTHER id plus `bytes` stay within the budget; `id`'s own
    /// reservation is replaced by the charge. A disabled budget always
    /// commits. On `Committed` the id is marked registering, so a stale-charge
    /// sweep before the registry insert cannot drop the charge; the caller
    /// clears the mark with [`ResidentBudget::registered`].
    /// Test: `a_restore_over_the_budget_is_never_registered`.
    pub fn commit_at_register(&self, id: &str, bytes: u64) -> Fit {
        let mut ledger = self.lock();
        if let Some(budget) = self.budget_bytes {
            if bytes > budget {
                return Fit::TooLarge;
            }
            let total = ledger.used_by_others(id).saturating_add(bytes);
            if total > budget {
                return Fit::Deficit(total - budget);
            }
        }
        ledger.reserved.remove(id);
        ledger.charged.insert(id.to_string(), bytes);
        ledger.known.insert(id.to_string(), bytes);
        ledger.registering.insert(id.to_string());
        ledger.refused.remove(id);
        Fit::Committed
    }

    /// `id` is in the registry now; its charge follows residency again.
    pub fn registered(&self, id: &str) {
        self.lock().registering.remove(id);
    }

    /// Record a refusal at registration for the next caller of `id`.
    pub fn note_refusal(&self, id: &str, err: CapacityError) {
        self.lock().refused.insert(id.to_string(), err);
    }

    /// Take the refusal recorded for `id`, if any.
    pub fn take_refusal(&self, id: &str) -> Option<CapacityError> {
        self.lock().refused.remove(id)
    }

    /// The current charge of `id`, if resident.
    pub fn charged_bytes(&self, id: &str) -> Option<u64> {
        self.lock().charged.get(id).copied()
    }

    /// The last charge seen for `id` in this process.
    pub fn known_bytes(&self, id: &str) -> Option<u64> {
        self.lock().known.get(id).copied()
    }

    /// Bytes by which charges plus reservations exceed the budget; `0` under it.
    pub fn over_by(&self) -> u64 {
        let Some(budget) = self.budget_bytes else {
            return 0;
        };
        self.lock().used_excluding("").saturating_sub(budget)
    }

    /// Free bytes under the budget (`u64::MAX` when disabled).
    pub fn available(&self) -> u64 {
        let Some(budget) = self.budget_bytes else {
            return u64::MAX;
        };
        budget.saturating_sub(self.lock().used_excluding(""))
    }

    /// The `/health` totals.
    pub fn totals(&self) -> BudgetTotals {
        let ledger = self.lock();
        BudgetTotals {
            budget_bytes: self.budget_bytes,
            charged_bytes: ledger.charged.values().sum(),
            reserved_bytes: ledger.reserved.values().sum(),
        }
    }
}
