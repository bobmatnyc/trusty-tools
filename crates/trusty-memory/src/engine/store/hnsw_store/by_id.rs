//! Similarity of named drawers, whatever their search rank (#14232).
//!
//! Why: an exact match is scored by its true similarity, and the drawer that
//! holds the name asked for is often outside the nearest rows a search
//! returns. The store had no read by drawer id.
//! What: [`HnswStore::similarities_by_drawer`] reads each drawer's rows from
//! `VECTORS`, the authority on what a drawer holds, in one read transaction.
//! Test: `similarity_by_id_matches_search_and_leaves_out_a_drawer_without_a_vector`.

use std::collections::HashMap;

use hnsw_rs::prelude::{DistCosine, Distance};
use redb::{ReadableDatabase, ReadableTable};

use super::{HnswStore, HnswStoreError, Result};
use crate::engine::store::kg_store::{VECTOR_KEYS, VECTORS};
use crate::engine::store::vector_key;

impl HnswStore {
    /// Cosine similarity of `query` to each drawer in `drawers`, in `[0, 1]`.
    ///
    /// Why: see the module doc.
    /// What: a drawer scores by its best row, as search does. A drawer with no
    /// row is absent from the map. A key whose vector row is missing, a row
    /// that does not decode, and a wrong dimension are errors, never "no
    /// vector".
    /// Test: `similarity_by_id_matches_search_and_leaves_out_a_drawer_without_a_vector`,
    /// `similarity_by_id_refuses_a_query_of_another_dimension`.
    pub(crate) fn similarities_by_drawer(
        &self,
        query: &[f32],
        drawers: &[String],
    ) -> Result<HashMap<String, f32>> {
        if query.len() != self.dim {
            return Err(HnswStoreError::DimensionMismatch {
                expected: self.dim,
                got: query.len(),
            });
        }
        let rtx = self.db.begin_read()?;
        let keys = rtx.open_table(VECTOR_KEYS)?;
        let vectors = rtx.open_table(VECTORS)?;
        let mut out = HashMap::with_capacity(drawers.len());
        for drawer in drawers {
            let mut ids: Vec<u64> = Vec::new();
            if let Some(id) = keys.get(drawer.as_str())? {
                ids.push(id.value());
            }
            let (lo, hi) = vector_key::group_range(drawer);
            for entry in keys.range(lo.as_str()..hi.as_str())? {
                let (key, id) = entry?;
                // A malformed chunk key names no drawer; search skips it too.
                if vector_key::split(key.value()).is_some() {
                    ids.push(id.value());
                }
            }
            let mut best: Option<f32> = None;
            for id in ids {
                let row = vectors.get(id)?.ok_or_else(|| {
                    HnswStoreError::from_internal(anyhow::anyhow!(
                        "vector row {id} of drawer {drawer} is missing"
                    ))
                })?;
                let vector: Vec<f32> = postcard::from_bytes(row.value())?;
                if vector.len() != self.dim {
                    return Err(HnswStoreError::DimensionMismatch {
                        expected: self.dim,
                        got: vector.len(),
                    });
                }
                // The same distance and scale as `UsearchStore::search`.
                let similarity = (1.0_f32 - DistCosine.eval(query, &vector)).clamp(0.0, 1.0);
                best = Some(best.map_or(similarity, |b| b.max(similarity)));
            }
            if let Some(similarity) = best {
                out.insert(drawer.clone(), similarity);
            }
        }
        Ok(out)
    }
}
