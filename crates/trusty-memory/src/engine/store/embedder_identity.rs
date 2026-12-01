//! Which embedder produced a palace's vectors, and whether it is the running one (#12271).
//!
//! Why: a palace can hold INT8 MiniLM vectors while the daemon embeds queries
//! with fp32 MiniLM, or another model of the same dimension. The open checked
//! only the dimension, so nothing failed and nothing detected the change.
//! What: the palace stamp ([`EMBEDDER_STAMP`]) and a per-vector precision side
//! table ([`VECTOR_PRECISION`]), both in the vector redb; [`IdentityCheck`],
//! which copies trusty-search's comparison (`core/embedder_identity.rs`,
//! owner ruling Dbj): a model or dimension difference blocks vector recall, a
//! precision-only difference warns, a missing or unreadable stamp never
//! blocks; [`IdentityGate`], the per-store state recall and writes consult.
//! Test: `engine::store::embedder_identity_tests`.

use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use parking_lot::{Mutex, RwLock};
use redb::{
    Database, ReadableDatabase, ReadableTable, ReadableTableMetadata, TableDefinition, TableError,
    WriteTransaction,
};

pub use trusty_common::embedder::EmbedderIdentity;

use super::hnsw_store::{HnswStoreError, Result};
use super::kg_store::{DELETED_VECTORS, VECTOR_KEYS, VECTORS};

/// The palace's embedder stamp: one row under [`STAMP_KEY`], JSON-encoded.
pub(crate) const EMBEDDER_STAMP: TableDefinition<&str, &[u8]> =
    TableDefinition::new("embedder_stamp");

/// The one key of [`EMBEDDER_STAMP`].
pub(crate) const STAMP_KEY: &str = "palace";

/// Precision of each vector row, by vector id; next to `VECTORS`, whose
/// on-disk format is unchanged (#12271 design default 2).
pub(crate) const VECTOR_PRECISION: TableDefinition<u64, &str> =
    TableDefinition::new("vector_precision");

/// How long a failed rebuild waits before the next recall or write on the
/// blocked palace schedules another (`PalaceHandle::ensure_embedder_identity`).
const REBUILD_RETRY_AFTER: Duration = Duration::from_secs(600);

/// What a palace holds under the stamp key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StampRead {
    /// No stamp: vectors built before #12271, or none built yet.
    Absent,
    /// A stamp that decoded.
    Stamped(EmbedderIdentity),
    /// The stamp could not be read or decoded; the string says why.
    Unreadable(String),
}

/// The result of comparing a stored stamp with the running embedder.
///
/// Why: a read or decode failure must never read as a match, and a palace with
/// no stamp must not read as a mismatch.
/// What: one variant per outcome, as trusty-search's `IdentityCheck`.
/// Test: `compare_covers_every_outcome`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdentityCheck {
    /// Stored and running identity are equal in every field.
    Match(EmbedderIdentity),
    /// Stored and running identity differ in at least one field.
    Mismatch {
        stored: EmbedderIdentity,
        active: EmbedderIdentity,
    },
    /// No stamp is stored ("unstamped").
    Unknown,
    /// The stamp exists but could not be read or decoded.
    Unreadable(String),
    /// A stamp is stored but the running embedder exposes no identity.
    ActiveUnknown(EmbedderIdentity),
}

impl IdentityCheck {
    /// Compare `stored` with `active` by exact equality of all fields.
    ///
    /// What: absent → `Unknown`; unreadable → `Unreadable`; no active
    /// identity → `ActiveUnknown`; equal → `Match`; otherwise `Mismatch`.
    /// Test: `compare_covers_every_outcome`.
    pub fn compare(stored: StampRead, active: Option<EmbedderIdentity>) -> Self {
        match (stored, active) {
            (StampRead::Absent, _) => Self::Unknown,
            (StampRead::Unreadable(reason), _) => Self::Unreadable(reason),
            (StampRead::Stamped(stored), None) => Self::ActiveUnknown(stored),
            (StampRead::Stamped(stored), Some(active)) if stored == active => Self::Match(stored),
            (StampRead::Stamped(stored), Some(active)) => Self::Mismatch { stored, active },
        }
    }

    /// Whether this outcome takes the palace's vector recall away.
    ///
    /// Why: owner ruling Dbj keeps the trusty-search rule — vectors from
    /// another model or dimension rank noise; a precision difference alone
    /// (fp32 vs int8 of one model, or the ort/python swap) is a warning.
    /// What: `true` only for a `Mismatch` whose model or dimension differs.
    /// Test: `blocks_vectors_only_on_model_or_dimension`.
    pub fn blocks_vectors(&self) -> bool {
        matches!(self, Self::Mismatch { stored, active }
            if stored.model != active.model || stored.dimension != active.dimension)
    }

    #[cfg_attr(not(feature = "server"), allow(dead_code))] // #12271: read by tools and doctor
    /// The status label: `match`, `mismatch`, `unstamped`, `unreadable` or `active_unknown`.
    pub fn status(&self) -> &'static str {
        match self {
            Self::Match(_) => "match",
            Self::Mismatch { .. } => "mismatch",
            Self::Unknown => "unstamped",
            Self::Unreadable(_) => "unreadable",
            Self::ActiveUnknown(_) => "active_unknown",
        }
    }

    /// The stored stamp, when one decoded.
    #[cfg_attr(not(feature = "server"), allow(dead_code))] // #12271: read by tools and doctor
    pub fn stored(&self) -> Option<&EmbedderIdentity> {
        match self {
            Self::Match(s) | Self::ActiveUnknown(s) | Self::Mismatch { stored: s, .. } => Some(s),
            Self::Unknown | Self::Unreadable(_) => None,
        }
    }

    /// Log the outcome of a check: one WARN for a mismatch or an unreadable
    /// stamp, nothing otherwise.
    /// Test: `blocks_vectors_only_on_model_or_dimension`.
    pub fn log_at_load(&self, palace: &str) {
        match self {
            Self::Mismatch { stored, active } if self.blocks_vectors() => tracing::warn!(
                palace,
                "#12271: embedder identity mismatch for palace '{palace}': vectors were \
                 stamped by [{stored}], the running embedder is [{active}]. Vector recall \
                 is off for this palace and a full re-embed is queued"
            ),
            Self::Mismatch { stored, active } => tracing::warn!(
                palace,
                "#12271: embedder precision differs for palace '{palace}': vectors were \
                 stamped by [{stored}], the running embedder is [{active}]. Recall is \
                 unchanged; `palace_reembed` with force=true re-stamps it"
            ),
            Self::Unreadable(reason) => tracing::warn!(
                palace,
                "#12271: embedder stamp for palace '{palace}' is unreadable ({reason}); \
                 not treated as a match. Recall is unchanged"
            ),
            Self::Match(_) | Self::Unknown | Self::ActiveUnknown(_) => {}
        }
    }
}

/// Read the palace stamp from `db`.
///
/// What: a missing table or row is `Absent`; a read or JSON failure is
/// `Unreadable`, never `Absent`.
/// Test: `stamp_round_trips_through_the_vector_redb`.
pub(crate) fn read_stamp(db: &Database) -> StampRead {
    let read = || -> std::result::Result<Option<Vec<u8>>, String> {
        let rtx = db.begin_read().map_err(|e| e.to_string())?;
        let table = match rtx.open_table(EMBEDDER_STAMP) {
            Ok(t) => t,
            Err(TableError::TableDoesNotExist(_)) => return Ok(None),
            Err(e) => return Err(e.to_string()),
        };
        let row = table.get(STAMP_KEY).map_err(|e| e.to_string())?;
        Ok(row.map(|g| g.value().to_vec()))
    };
    match read() {
        Ok(None) => StampRead::Absent,
        Ok(Some(bytes)) => match serde_json::from_slice(&bytes) {
            Ok(id) => StampRead::Stamped(id),
            Err(e) => StampRead::Unreadable(format!("decode: {e}")),
        },
        Err(e) => StampRead::Unreadable(e),
    }
}

/// Stamp `active` inside `wtx` when the store has no stamp and no live row.
///
/// Why: AC1 — without it only a full rebuild wrote a stamp, so a palace built
/// by ordinary writes was never stamped and a later model swap went unseen. A
/// legacy palace that already holds unstamped vectors stays unstamped: their
/// provenance is unknown (#12271 design default 5).
/// What: a no-op for `None`, an existing stamp, a key row, or an untombstoned
/// `VECTORS` row; otherwise writes the stamp. Call it before the write's own
/// rows. Returns whether it stamped.
/// Test: `the_first_remember_into_a_fresh_palace_stamps_it`,
/// `a_write_into_an_unstamped_palace_with_vectors_does_not_stamp`.
pub(crate) fn stamp_if_fresh(
    wtx: &WriteTransaction,
    active: Option<&EmbedderIdentity>,
) -> Result<bool> {
    let Some(active) = active else {
        return Ok(false);
    };
    if wtx.open_table(EMBEDDER_STAMP)?.get(STAMP_KEY)?.is_some()
        || !wtx.open_table(VECTOR_KEYS)?.is_empty()?
    {
        return Ok(false);
    }
    let tombstones = wtx.open_table(DELETED_VECTORS)?;
    for entry in wtx.open_table(VECTORS)?.iter()? {
        if tombstones.get(entry?.0.value())?.is_none() {
            return Ok(false);
        }
    }
    drop(tombstones);
    write_stamp(wtx, Some(active))?;
    Ok(true)
}

/// Write (or, for `None`, remove) the palace stamp inside `wtx`.
pub(crate) fn write_stamp(wtx: &WriteTransaction, stamp: Option<&EmbedderIdentity>) -> Result<()> {
    let mut table = wtx.open_table(EMBEDDER_STAMP)?;
    match stamp {
        Some(id) => {
            let bytes = serde_json::to_vec(id).map_err(|e| HnswStoreError::Other(Box::new(e)))?;
            table.insert(STAMP_KEY, bytes.as_slice())?;
        }
        None => {
            table.remove(STAMP_KEY)?;
        }
    }
    Ok(())
}

/// How many live vectors carry each recorded precision.
///
/// Why: AC3 — mixed precision inside one index must be detected from the
/// vectors themselves, not inferred from the stamp.
/// What: `counts` by precision label over live rows (mapped in `VECTOR_KEYS`,
/// not tombstoned); `unrecorded` counts live rows with no precision row
/// (written before #12271, or by an embedder with no identity).
/// Test: `mixed_precision_is_reported`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PrecisionCensus {
    pub counts: BTreeMap<String, usize>,
    pub unrecorded: usize,
}

impl PrecisionCensus {
    /// Whether live rows carry more than one precision, counting a row with
    /// none recorded as unverifiable against a recorded one.
    ///
    /// Why: AC3 — new fp32 rows written into a legacy palace (every older row
    /// unrecorded) read as healthy when only recorded labels were compared.
    /// What: two or more recorded labels, or one recorded label with
    /// `unrecorded > 0` (see [`Self::is_unverifiable`]). A precision-class
    /// difference: reported, never a block.
    /// Test: `mixed_precision_is_reported`,
    /// `a_legacy_palace_with_new_fp32_rows_is_reported_as_mixed`.
    pub fn is_mixed(&self) -> bool {
        self.counts.len() > 1 || self.is_unverifiable()
    }

    /// Whether recorded rows sit beside rows with no recorded precision.
    pub fn is_unverifiable(&self) -> bool {
        !self.counts.is_empty() && self.unrecorded > 0
    }

    /// `fp32 12, int8 3` (plus `unrecorded N` when any), for logs and doctor.
    pub fn summary(&self) -> String {
        let mut parts: Vec<String> = self
            .counts
            .iter()
            .map(|(p, n)| format!("{p} {n}"))
            .collect();
        if self.unrecorded > 0 {
            parts.push(format!("unrecorded {}", self.unrecorded));
        }
        if parts.is_empty() {
            return "no vectors".to_string();
        }
        parts.join(", ")
    }
}

/// Count the recorded precision of every live vector row in `db`.
/// Test: `mixed_precision_is_reported`.
pub(crate) fn precision_census(db: &Database) -> Result<PrecisionCensus> {
    let rtx = db.begin_read()?;
    let keys = rtx.open_table(VECTOR_KEYS)?;
    let tombstones = rtx.open_table(DELETED_VECTORS)?;
    let precision = match rtx.open_table(VECTOR_PRECISION) {
        Ok(t) => Some(t),
        Err(TableError::TableDoesNotExist(_)) => None,
        Err(e) => return Err(e.into()),
    };
    let mut census = PrecisionCensus::default();
    let mut seen = HashSet::new();
    for entry in keys.iter()? {
        let id = entry?.1.value();
        if !seen.insert(id) || tombstones.get(id)?.is_some() {
            continue;
        }
        let label = match &precision {
            Some(t) => t.get(id)?.map(|g| g.value().to_string()),
            None => None,
        };
        match label {
            Some(p) => *census.counts.entry(p).or_default() += 1,
            None => census.unrecorded += 1,
        }
    }
    Ok(census)
}

/// Per-store identity state: whether a check ran, the vector-recall block, the
/// active identity a write records and stamps, and the rebuild slot (#12271).
///
/// Why: the block must be seen by every vector search on the store, and the
/// precision by every write, without threading the embedder through them.
/// What: `checked` and `blocked` are atomics read on each search; the rest is
/// behind short locks. A rebuild clears `blocked` only after its commit.
/// Test: `a_same_dimension_model_change_blocks_then_rebuilds`.
#[derive(Debug, Default)]
pub(crate) struct IdentityGate {
    checked: AtomicBool,
    blocked: AtomicBool,
    active: RwLock<Option<EmbedderIdentity>>,
    rebuild: Mutex<RebuildSlot>,
}

/// Whether a rebuild runs, and when a failed one may be retried.
#[derive(Debug, Default)]
struct RebuildSlot {
    running: bool,
    retry_at: Option<Instant>,
}

impl IdentityGate {
    /// Whether vector recall is blocked on this store.
    pub(crate) fn is_blocked(&self) -> bool {
        self.blocked.load(Ordering::Acquire)
    }

    /// Whether a check has run on this store.
    pub(crate) fn is_checked(&self) -> bool {
        self.checked.load(Ordering::Acquire)
    }

    /// The identity of the embedder last checked against this store, if known;
    /// a write records its precision and stamps a fresh store with it.
    pub(crate) fn active_identity(&self) -> Option<EmbedderIdentity> {
        self.active.read().clone()
    }

    /// Record a check: its outcome, the block it implies, and the active identity.
    pub(crate) fn record(&self, check: IdentityCheck, active: Option<&EmbedderIdentity>) {
        *self.active.write() = active.cloned();
        self.blocked
            .store(check.blocks_vectors(), Ordering::Release);
        self.checked.store(true, Ordering::Release);
    }

    /// Claim the rebuild slot: `false` while one runs, or within
    /// [`REBUILD_RETRY_AFTER`] of a failed one.
    pub(crate) fn try_claim_rebuild(&self) -> bool {
        let mut slot = self.rebuild.lock();
        let cooling = slot.retry_at.is_some_and(|t| Instant::now() < t);
        if slot.running || cooling {
            return false;
        }
        slot.running = true;
        true
    }

    /// Release the rebuild slot; a failure starts the retry wait.
    pub(crate) fn finish_rebuild(&self, ok: bool) {
        let mut slot = self.rebuild.lock();
        slot.running = false;
        slot.retry_at = (!ok).then(|| Instant::now() + REBUILD_RETRY_AFTER);
    }

    /// Test seam: end the retry wait of a failed rebuild now.
    #[cfg(test)]
    pub(crate) fn expire_rebuild_backoff_for_test(&self) {
        let mut slot = self.rebuild.lock();
        slot.retry_at = slot.retry_at.map(|_| Instant::now());
    }

    /// Whether a rebuild is running now.
    #[cfg_attr(not(feature = "server"), allow(dead_code))] // #12271: read by tools and doctor
    pub(crate) fn rebuild_running(&self) -> bool {
        self.rebuild.lock().running
    }
}

/// One palace's stamp and precision census, read for `trusty-memory doctor`.
#[cfg(feature = "server")]
#[derive(Debug)]
pub(crate) struct PalaceIdentityReport {
    pub(crate) stamp: StampRead,
    pub(crate) census: std::result::Result<PrecisionCensus, String>,
}

/// Read the stamp and census of the vector redb at `path` through a copy.
///
/// Why: the daemon holds the live file's lock; an observer copy reads it
/// without taking that lock (#9659).
/// What: `Err` when the file does not exist or the copy fails to open.
/// Test: `doctor_reports_identity_status_per_palace`.
#[cfg(feature = "server")]
pub(crate) fn palace_identity_report(
    path: &std::path::Path,
) -> anyhow::Result<PalaceIdentityReport> {
    let (db, _guard, _mode) = super::observer_open::open_observer_copy(path)?;
    Ok(PalaceIdentityReport {
        stamp: read_stamp(&db),
        census: precision_census(&db).map_err(|e| e.to_string()),
    })
}
