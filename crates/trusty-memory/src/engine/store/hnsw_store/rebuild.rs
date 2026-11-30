//! Whole-palace vector replacement and the embedder stamp (#12271).
//!
//! Why: a palace whose vectors came from another embedder must be re-embedded
//! as a whole, and fail closed — a rebuild that stops partway must leave the
//! old vectors and the old stamp, so the block stays and nothing mixed is served.
//! What: [`HnswStore::replace_all`] writes every drawer's rows, tombstones the
//! rows of drawers no longer live, and writes the stamp, all in ONE redb write
//! transaction, then rebuilds the in-memory graph from redb. [`load_live`] is
//! the row read that `open` and the rebuild share.
//! Test: `stamp_round_trips_through_the_vector_redb`,
//! `replace_all_rewrites_every_row_and_stamps`, `mixed_precision_is_reported`.

use std::collections::HashSet;

use redb::{Database, ReadableDatabase, ReadableTable};

use super::groups::{check_drawer_key, encode_rows, remove_drawer_rows, write_group_rows};
use super::{
    DELETED_VECTORS, HnswStore, HnswStoreError, Result, VECTOR_KEYS, VECTORS, replay, stranded,
};
use crate::engine::store::embedder_identity::{
    EmbedderIdentity, IdentityGate, PrecisionCensus, StampRead, precision_census, read_stamp,
    write_stamp,
};
use crate::engine::store::vector_key::{self, MAX_CHUNKS_PER_DRAWER};

/// Live `(vector, graph id)` rows, as the graph replay takes them.
pub(super) type LiveRows = Vec<(Vec<f32>, usize)>;

/// Every live `(vector, id)` row in `db`, and the largest id in `VECTORS`.
///
/// What: reads tombstones first, so a deleted point is never returned; a row
/// whose length is not `dim` is [`HnswStoreError::DimensionMismatch`].
/// Test: `hydration_restores_index`, `replace_all_rewrites_every_row_and_stamps`.
pub(super) fn load_live(db: &Database, dim: usize) -> Result<(LiveRows, u64)> {
    let rtx = db.begin_read()?;
    let mut tombstones = HashSet::new();
    for entry in rtx.open_table(DELETED_VECTORS)?.iter()? {
        tombstones.insert(entry?.0.value());
    }
    let mut max_seen: u64 = 0;
    let mut live = Vec::new();
    for entry in rtx.open_table(VECTORS)?.iter()? {
        let (k, v) = entry?;
        let id = k.value();
        max_seen = max_seen.max(id);
        if tombstones.contains(&id) {
            continue;
        }
        let vec: Vec<f32> = postcard::from_bytes(v.value())?;
        if vec.len() != dim {
            return Err(HnswStoreError::DimensionMismatch {
                expected: dim,
                got: vec.len(),
            });
        }
        live.push((vec, id as usize));
    }
    Ok((live, max_seen))
}

impl HnswStore {
    /// The store's identity gate (#12271).
    pub(crate) fn identity_gate(&self) -> &IdentityGate {
        &self.identity
    }

    /// The palace stamp as stored in this store's redb.
    pub(crate) fn read_stamp(&self) -> StampRead {
        read_stamp(&self.db)
    }

    /// The recorded precision of every live row.
    pub(crate) fn precision_census(&self) -> Result<PrecisionCensus> {
        precision_census(&self.db)
    }

    /// Replace the vectors of every drawer in `groups`, drop the rows of every
    /// drawer not in `live`, and write `stamp` — in one write transaction.
    ///
    /// Why (#12271): a forced re-embed and the identity rebuild must replace
    /// ALL vectors and stamp them together; a failure before the commit leaves
    /// the old rows and the old stamp, so a blocked palace stays blocked.
    /// What: validates every group (drawer key, chunk count, dimension) before
    /// any write. Then writes each group with its stamp's precision, tombstones
    /// each row whose drawer is not in `live` (a drawer added since the caller's
    /// snapshot is in `live` and keeps its rows), writes or removes the stamp,
    /// commits, and rebuilds the graph from redb. Returns the rows written.
    /// Test: `replace_all_rewrites_every_row_and_stamps`,
    /// `forced_reembed_replaces_vectors_that_were_not_missing`.
    pub(crate) fn replace_all(
        &self,
        groups: &[(String, Vec<Vec<f32>>)],
        live: &HashSet<String>,
        stamp: Option<&EmbedderIdentity>,
    ) -> Result<usize> {
        if self.read_only {
            return Err(HnswStoreError::ReadOnly);
        }
        for (drawer, vectors) in groups {
            check_drawer_key(drawer)?;
            if vectors.is_empty() || vectors.len() > MAX_CHUNKS_PER_DRAWER {
                return Err(HnswStoreError::ChunkCount {
                    got: vectors.len(),
                    max: MAX_CHUNKS_PER_DRAWER,
                });
            }
            if let Some(bad) = vectors.iter().find(|v| v.len() != self.dim) {
                return Err(HnswStoreError::DimensionMismatch {
                    expected: self.dim,
                    got: bad.len(),
                });
            }
        }
        let encoded = groups
            .iter()
            .map(|(drawer, vectors)| Ok((drawer.as_str(), encode_rows(vectors)?)))
            .collect::<Result<Vec<_>>>()?;
        let precision = stamp.map(|s| s.precision.as_str());
        let wtx = self.db.begin_write()?;
        let mut rows = 0;
        for (drawer, enc) in &encoded {
            rows += write_group_rows(&wtx, drawer, enc, precision)?.len();
        }
        {
            let mut keys = wtx.open_table(VECTOR_KEYS)?;
            let mut tombstones = wtx.open_table(DELETED_VECTORS)?;
            let mut gone = Vec::new();
            for entry in keys.iter()? {
                let key = entry?.0.value().to_string();
                let drawer = vector_key::group_key(&key).to_string();
                if !live.contains(&drawer) && !gone.contains(&drawer) {
                    gone.push(drawer);
                }
            }
            let mut freed = Vec::new();
            for drawer in gone {
                remove_drawer_rows(&mut keys, &mut tombstones, &drawer, &mut freed)?;
            }
        }
        write_stamp(&wtx, stamp)?;
        wtx.commit()?;
        self.keys.invalidate(); // #9141
        self.reload_graph()?;
        Ok(rows)
    }

    /// Rebuild the in-memory graph from redb and swap it in.
    ///
    /// Why: after [`Self::replace_all`] every graph point is stale; shadowing
    /// each one (#5171) would double the graph, so the graph is rebuilt as
    /// `open` builds it.
    /// What: builds the new graph and its stranded set with no lock held, then
    /// swaps both under the insert gate and the graph write lock (graph, then
    /// set, the order `ranked` takes) and clears the shadow set.
    fn reload_graph(&self) -> Result<()> {
        let (live, _) = load_live(&self.db, self.dim)?;
        let index = replay::new_index();
        replay::replay(&index, &live).map_err(HnswStoreError::StdoutGuard)?;
        let stranded = stranded::stranded_points(&index);
        let _gate = self.insert_gate.lock();
        let mut graph = self.index.write();
        *graph = index;
        *self.stranded.write() = stranded;
        self.shadowed.write().clear();
        drop(graph);
        self.keys.invalidate();
        Ok(())
    }
}
