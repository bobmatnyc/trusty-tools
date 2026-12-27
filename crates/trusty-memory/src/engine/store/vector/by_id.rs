//! Similarity by drawer id on [`UsearchStore`] (#14232).
//!
//! Why: the retrieval layer holds a `UsearchStore`, not the `HnswStore` under it.
//! What: [`UsearchStore::similarities`] runs the store read on the blocking
//! pool, inside the operation budget.
//! Test: `similarity_by_id_matches_search_and_leaves_out_a_drawer_without_a_vector`.

use std::collections::HashMap;

use anyhow::{Context, Result};
use uuid::Uuid;

use super::UsearchStore;

impl UsearchStore {
    /// Similarity of `query` to each drawer in `ids`; a drawer without a
    /// vector is absent.
    ///
    /// What: an error when the read fails, or when the stored vectors come
    /// from another model, whose similarities mean nothing.
    /// Test: `similarity_by_id_matches_search_and_leaves_out_a_drawer_without_a_vector`,
    /// `similarity_by_id_is_an_error_while_the_identity_is_blocked`.
    pub(crate) async fn similarities(
        &self,
        query: &[f32],
        ids: &[Uuid],
    ) -> Result<HashMap<Uuid, f32>> {
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        anyhow::ensure!(
            !self.identity_blocked(),
            "stored vectors are from another embedding model"
        );
        let inner = self.inner.clone();
        let query = query.to_vec();
        let keys: Vec<String> = ids.iter().map(Uuid::to_string).collect();
        self.inner
            .run_bounded_progress("similarities", move |_| -> Result<HashMap<Uuid, f32>> {
                inner
                    .similarities_by_drawer(&query, &keys)
                    .context("similarity by drawer id")?
                    .into_iter()
                    .map(|(key, s)| -> Result<(Uuid, f32)> { Ok((Uuid::parse_str(&key)?, s)) })
                    .collect()
            })
            .await
    }
}
