//! `VectorStore` trait implementation for `UsearchStore`.
//!
//! Why: separates the high-level VectorStore contract from the struct
//! definition and internal helpers so both files stay under the 500-line cap.
//! What: implements all `VectorStore` methods on `UsearchStore` — upsert,
//! search, remove, len, save_to, rewrite_keys_to_relative, and the optimised
//! bulk `upsert_batch`.
//! Test: see `super::tests`.

use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Instant;

use anyhow::{anyhow, Result};
use async_trait::async_trait;

use super::super::store_config::VectorQuant;
use super::search_split::{record, VectorSplit};
use super::types::StagedSwapOutcome;
use super::types::VectorHit;
use super::types::VectorStore;
use super::types::{CompactMode, CompactReport, ReindexProbe, RequantizeReport};
use super::usearch_store::{
    dedupe_last_by_id, hnsw_max_elements, validate_embedding, UsearchStore,
};

#[async_trait]
impl VectorStore for UsearchStore {
    // #10195: the promote count the search timings compare.
    fn promotions(&self) -> u64 {
        self.promotions.load(Ordering::Relaxed)
    }

    async fn upsert(&self, id: &str, embedding: Vec<f32>) -> Result<()> {
        let _mutation_guard = self.save_lock.lock().await;
        self.refuse_if_closed("upsert")?;
        if embedding.len() != self.dim {
            return Err(anyhow!(
                "embedding dim mismatch: got {}, expected {}",
                embedding.len(),
                self.dim
            ));
        }

        // Promote view → mutable on first write. No-op when already mutable.
        self.ensure_mutable().await?;

        // Resolve or allocate the u64 key under a write lock.
        let key = {
            let mut id_to_key = self.id_to_key.write().await;
            if let Some(&existing) = id_to_key.get(id) {
                existing
            } else {
                let key = self.next_key.fetch_add(1, Ordering::Relaxed);
                id_to_key.insert(id.to_string(), key);
                self.key_to_id.write().await.insert(key, id.to_string());
                key
            }
        };

        let index = self.index.write().await;

        // If the key already existed, remove the old vector first so `add` doesn't
        // collide. usearch's `multi=false` index treats duplicate keys as errors.
        if index.contains(key) {
            index
                .remove(key)
                .map_err(|e| anyhow!("usearch remove (for upsert) failed: {e}"))?;
            // #9450: a replacement unlinks the old node like a removal does.
            self.compact.record(1);
        }

        UsearchStore::ensure_capacity(&index)?;
        index
            .add(key, &embedding)
            .map_err(|e| anyhow!("usearch add failed: {e}"))?;
        // The in-memory graph now differs from the on-disk snapshot (issue
        // #2164) — the idle-demote sweep must skip this store until the next
        // `save()` flushes it.
        self.compact.note_growth(); // #14095
        self.mark_dirty();
        Ok(())
    }

    async fn search(&self, query: &[f32], top_k: usize) -> Result<Vec<VectorHit>> {
        if query.len() != self.dim {
            return Err(anyhow!(
                "query dim mismatch: got {}, expected {}",
                query.len(),
                self.dim
            ));
        }
        if top_k == 0 {
            return Ok(Vec::new());
        }

        // #12108: lap each sub-step so a cold query says where its time went.
        let mut split = VectorSplit::default();
        let started = Instant::now();
        // #10193, #14095: a usearch slot, taken before any lock and held to the end of
        // the traversal even when the caller gives up.
        let slot = self.slots.query().await?;
        // #10303: read before the graph lock (lock order).
        let tombstoned = self.has_tombstones().await;
        // #10193: owned guards, so the traversal can run on the blocking pool.
        let index = Arc::clone(&self.index).read_owned().await;
        // #8232: checked under the read lock the close's reset waits on.
        self.refuse_if_closed("search")?;
        self.refuse_if_graph_lost(&index).await?; // #14338
        split.on_view = self.is_view.load(Ordering::Acquire);
        // #10303: a tombstoned key is unmapped; keep it from taking a slot.
        let live_keys = if tombstoned {
            Some(Arc::clone(&self.key_to_id).read_owned().await)
        } else {
            None
        };
        split.lock_wait = started.elapsed();
        // #9414: ask for at least the size-scaled beam (usearch searches
        // with max(expansion_search, count)); hits are truncated below.
        let count = super::hnsw_tuning::search_count(top_k, index.size());
        let query = query.to_vec();
        // #10193: the FFI traversal page-faults on a cold mmap view for up to
        // tens of seconds. On the blocking pool it no longer holds an async
        // worker, so the caller's deadline can fire. A caller that gives up
        // leaves this closure running to the end of the traversal; it then
        // drops both read guards, so a queued writer waits at most that long.
        let (matches, traverse) = tokio::task::spawn_blocking(move || {
            let _slot = slot; // #10193: freed on return, error or panic.
            let traverse_at = Instant::now();
            let matches = match &live_keys {
                Some(key_to_id) => index.filtered_search(&query[..], count, |key: usearch::Key| {
                    key_to_id.contains_key(&key)
                }),
                None => index.search(&query[..], count),
            };
            (matches, traverse_at.elapsed())
        })
        .await
        .map_err(|e| anyhow!("usearch search task failed: {e}"))?;
        let matches = matches.map_err(|e| anyhow!("usearch search failed: {e}"))?;
        let map_at = Instant::now();
        split.traverse = traverse;

        let key_to_id = self.key_to_id.read().await;
        let mut hits = Vec::with_capacity(matches.keys.len());
        for (key, dist) in matches.keys.iter().zip(matches.distances.iter()) {
            if let Some(chunk_id) = key_to_id.get(key) {
                // Cosine distance ∈ [0, 2]; convert to similarity ∈ [-1, 1] so callers
                // can RRF/fuse with BM25 scores where "higher = better".
                let score = 1.0 - *dist;
                hits.push(VectorHit {
                    chunk_id: chunk_id.clone(),
                    score,
                });
            }
            // Silently skip orphaned keys (e.g. removed mid-search) — the alternative
            // of erroring would tear down a valid query for a benign race.
        }
        // #9414: the floor may have fetched more than the caller asked for.
        hits.truncate(top_k);
        split.map = map_at.elapsed();
        record(split);
        Ok(hits)
    }

    /// Predicate-pushed HNSW traversal (issue #3401). See
    /// [`VectorStore::search_filtered`] for why this must happen DURING
    /// traversal rather than as a post-hoc filter, and for why the filter is
    /// plain data (`path_prefix` / `repos`) rather than a `dyn Fn` closure.
    ///
    /// Why: `usearch::Index::filtered_search` takes a `Fn(Key) -> bool`
    /// closure evaluated by the underlying C++ search itself, so it keeps
    /// expanding the graph until `top_k` matches pass the predicate (or the
    /// graph is exhausted) — genuinely no different, recall-wise, from an
    /// unfiltered search over the subgraph the predicate admits. The closure
    /// only has the `u64` HNSW key, so it resolves each candidate key back to
    /// its chunk id via `key_to_id` and checks it against `path_prefix` /
    /// `repos` via [`super::path_match::matches_chunk_id`].
    /// What: holds `index` and `key_to_id` under READ locks for the duration
    /// of the (synchronous) `filtered_search` FFI call, which runs on the
    /// blocking pool (#10193) — safe to hold both
    /// simultaneously because no code path in this store acquires them as
    /// writes together (see `upsert`/`upsert_batch`, which take them
    /// sequentially, never nested) — then maps `(key, dist)` matches back to
    /// `VectorHit`s exactly like [`Self::search`].
    /// Test: `test_filtered_search_finds_match_ranked_below_top_k`,
    /// `test_filtered_search_excludes_non_matching_keys`.
    async fn search_filtered(
        &self,
        query: &[f32],
        top_k: usize,
        path_prefix: Option<&str>,
        repos: &[String],
        shapes: crate::core::chunk_id::ChunkIdShapes,
    ) -> Result<Vec<VectorHit>> {
        if query.len() != self.dim {
            return Err(anyhow!(
                "query dim mismatch: got {}, expected {}",
                query.len(),
                self.dim
            ));
        }
        if top_k == 0 {
            return Ok(Vec::new());
        }

        // #12108: the same split as `search`; the key map is read once, so
        // its lock wait counts as graph lock wait.
        let started = Instant::now();
        // #10193, #14095: the same slot rule as `search`; both share the one limit.
        let slot = self.slots.query().await?;
        // #10193: owned guards and owned filter data, so the traversal and the
        // key mapping run on the blocking pool; see `search` for what happens
        // to the guards when the caller gives up.
        let index = Arc::clone(&self.index).read_owned().await;
        self.refuse_if_closed("search")?;
        self.refuse_if_graph_lost(&index).await?; // #14338
        let key_to_id = Arc::clone(&self.key_to_id).read_owned().await;
        let on_view = self.is_view.load(Ordering::Acquire);
        let lock_wait = started.elapsed();
        // #9414: the same size-scaled floor as `search`, truncated below.
        let count = super::hnsw_tuning::search_count(top_k, index.size());
        let query = query.to_vec();
        let path_prefix = path_prefix.map(str::to_owned);
        let repos = repos.to_vec();
        let (hits, traverse, map) = tokio::task::spawn_blocking(move || -> Result<_> {
            let _slot = slot; // #10193: freed on return, error or panic.
            let traverse_at = Instant::now();
            // `key_to_id` resolves to chunk ids, not bare file paths — use
            // `matches_chunk_id` (see `path_match` module docs for why the
            // colon-suffix allowance it has must not leak into a bare-file-path
            // check).
            let filter = |key: usearch::Key| {
                key_to_id.get(&key).is_some_and(|id| {
                    super::path_match::matches_chunk_id(
                        id.as_str(),
                        path_prefix.as_deref(),
                        &repos,
                        shapes,
                    )
                })
            };
            let matches = index
                .filtered_search(&query[..], count, filter)
                .map_err(|e| anyhow!("usearch filtered_search failed: {e}"))?;
            let map_at = Instant::now();
            let mut hits = Vec::with_capacity(matches.keys.len());
            for (key, dist) in matches.keys.iter().zip(matches.distances.iter()) {
                if let Some(chunk_id) = key_to_id.get(key) {
                    let score = 1.0 - *dist;
                    hits.push(VectorHit {
                        chunk_id: chunk_id.clone(),
                        score,
                    });
                }
            }
            hits.truncate(top_k);
            Ok((hits, map_at - traverse_at, map_at.elapsed()))
        })
        .await
        .map_err(|e| anyhow!("usearch filtered_search task failed: {e}"))??;
        record(VectorSplit {
            lock_wait,
            traverse,
            map,
            on_view,
        });
        Ok(hits)
    }

    async fn remove(&self, id: &str) -> Result<()> {
        let _mutation_guard = self.save_lock.lock().await;
        self.refuse_if_closed("remove")?;
        // #10303: a view-mode removal writes a tombstone instead of a heap copy.
        if self.is_view.load(Ordering::Acquire) {
            return self.tombstone_remove_locked(&[id.to_string()]).await;
        }
        self.remove_mutable_locked(id).await
    }

    // #10303: one tombstone write for the whole batch in view mode.
    async fn remove_many(&self, ids: &[String]) -> Result<()> {
        let _mutation_guard = self.save_lock.lock().await;
        self.refuse_if_closed("remove")?;
        if self.is_view.load(Ordering::Acquire) {
            return self.tombstone_remove_locked(ids).await;
        }
        let mut failed = 0usize;
        let mut first: Option<anyhow::Error> = None;
        for id in ids {
            if let Err(e) = self.remove_mutable_locked(id).await {
                failed += 1;
                first.get_or_insert(e);
            }
        }
        match first {
            None => Ok(()),
            Some(e) => Err(e.context(format!("{failed} of {} vector deletes failed", ids.len()))),
        }
    }

    async fn len(&self) -> Result<usize> {
        let index = self.index.read().await;
        self.refuse_if_closed("len")?;
        // #10303: tombstoned vectors are still mapped but no longer counted.
        Ok(index
            .size()
            .saturating_sub(self.tombstones_in_graph(&index).await))
    }

    /// Issue #2984 Phase 1 HIGH finding 3: single-id membership check backed
    /// by `id_to_key` (the authoritative chunk-id → HNSW-key map).
    /// What: one read-lock acquisition.
    /// Test: `tests::test_contains_reports_membership`.
    async fn contains(&self, id: &str) -> bool {
        self.id_to_key.read().await.contains_key(id)
    }

    /// Issue #2984 Phase 1 HIGH finding 3: bulk membership check under a
    /// SINGLE `id_to_key` read lock, avoiding one lock acquisition per id.
    /// Test: `tests::test_contains_many_reports_membership`.
    async fn contains_many(&self, ids: &[String]) -> Vec<bool> {
        let id_to_key = self.id_to_key.read().await;
        ids.iter().map(|id| id_to_key.contains_key(id)).collect()
    }

    // #10110: lets a batch-removal retry find vectors whose rows are gone.
    async fn ids_where(
        &self,
        keep: &(dyn for<'a> Fn(&'a str) -> bool + Send + Sync),
    ) -> Result<Vec<String>> {
        let id_to_key = self.id_to_key.read().await;
        Ok(id_to_key.keys().filter(|id| keep(id)).cloned().collect())
    }

    async fn save_to(&self, path: &Path) -> Result<()> {
        self.save(path).await
    }

    // #14269: a refused save must not vouch for the vectors.
    async fn save_to_checked(&self, path: &Path) -> Result<bool> {
        self.save_with_publisher(path, super::snapshot_publish::publish_snapshot)
            .await
    }

    /// Rewrite the in-memory `id_to_key` / `key_to_id` maps under one write-lock
    /// pair, applying `remap` to every stored id. Returns the count rewritten.
    ///
    /// Why (#6581): M003 relativizes ids and M005 re-points them at the ids a
    /// re-chunk produced. Both are the same lock/swap over the same two maps, so
    /// there is one implementation and the caller supplies the mapping. The
    /// `.usearch` binary needs no rewrite either way — it is keyed by `u64` and
    /// never encodes a chunk id.
    /// What: under a single write-lock pair on `id_to_key` and `key_to_id`,
    /// collects `(old, new, key)` for every id `remap` renames, then replaces
    /// the entry in both maps. Idempotent by construction: `remap` returning
    /// `None` (or an unchanged id) rewrites nothing.
    /// Issue #2179: when any rewrite happened, promotes the store view →
    /// mutable via [`Self::ensure_mutable`] (rather than flipping the
    /// `is_view` flag directly) so the flag never claims "mutable" while the
    /// underlying `usearch::Index` is still literally an mmap view — see
    /// [`Self::ensure_mutable`]'s doc comment for why that mismatch is unsafe
    /// (a subsequent write path would skip promotion and mutate the view).
    /// Test: `tests::test_rewrite_keys_to_relative`,
    /// `tests::test_rewrite_keys_to_relative_promotes_view_to_mutable`,
    /// `tests::test_rewrite_keys_applies_an_arbitrary_mapping`,
    /// `a_rewrite_onto_a_mapped_id_saves_a_pair_that_reloads`,
    /// `collapsing_and_chained_rewrites_keep_graph_and_sidecar_equal`.
    async fn rewrite_keys(
        &self,
        remap: &(dyn for<'a> Fn(&'a str) -> Option<String> + Sync),
    ) -> Result<usize> {
        let _mutation_guard = self.save_lock.lock().await;
        let mut id_map = self.id_to_key.write().await;
        let mut key_map = self.key_to_id.write().await;

        // Collect rewrites first to avoid mutating the map while iterating.
        // Each entry: (old_id, new_id, u64_key).
        let mut rewrites: Vec<(String, String, u64)> = Vec::new();
        for (id, &key) in id_map.iter() {
            // `None` means "leave it alone" — an already-migrated id, or one
            // the mapping does not cover. That is what makes a second pass a
            // no-op for every caller.
            if let Some(new_id) = remap(id.as_str()) {
                if new_id != *id {
                    rewrites.push((id.clone(), new_id, key));
                }
            }
        }

        let count = rewrites.len();
        // #8778: two phases, so a chain (`a → b`, `b → c`) never reads `b` as
        // taken. Then a rename onto an id that is still mapped — another
        // rewrite's target, or an id the mapping left alone — replaces that
        // entry. The replaced key keeps its vector in the graph, so the saved
        // binary held more vectors than its sidecar, and every boot discarded
        // the pair as torn (#3970). Collect those keys and drop their vectors.
        for (old_id, _, _) in &rewrites {
            id_map.remove(old_id);
        }
        let mut displaced: Vec<u64> = Vec::new();
        for (_, new_id, key) in rewrites {
            if let Some(prior) = id_map.insert(new_id.clone(), key) {
                if prior != key {
                    displaced.push(prior);
                }
            }
            key_map.insert(key, new_id);
        }
        for key in &displaced {
            key_map.remove(key);
        }
        // Release the id-map locks before touching the HNSW index lock inside
        // `ensure_mutable` below — the two lock pairs are never held together
        // elsewhere in this store, and doing so here would be a new (and
        // unnecessary) lock-ordering dependency.
        drop(id_map);
        drop(key_map);

        // Issue #2179: the in-memory maps now differ from the on-disk
        // sidecar, so `save()` must not treat the snapshot as clean and skip
        // the flush. Previously this set `is_view = false` directly, which
        // left the flag claiming "mutable" while the underlying
        // `usearch::Index` handle was still literally an mmap view whenever
        // this ran against a warm-booted (view-mode) store — a later write
        // path (`upsert`/`remove`/`upsert_batch`) would then see `is_view ==
        // false`, skip `ensure_mutable`'s promotion, and mutate the view
        // directly, which usearch documents as erroring or UB. Routing
        // through `ensure_mutable()` instead performs the real `Index::load`
        // promotion when the store was a view (no-op when it was already
        // mutable), keeping `is_view` truthful in both cases.
        if count > 0 {
            self.ensure_mutable().await?;
            let index = self.index.write().await;
            // #8778: see the displaced-key note above.
            for &key in &displaced {
                if index.contains(key) {
                    index.remove(key).map_err(|e| {
                        anyhow!("usearch remove (displaced by rewrite) failed: {e}")
                    })?;
                    self.removed_since_save.fetch_add(1, Ordering::Relaxed);
                    // #9450: counted toward the next graph compaction.
                    self.compact.record(1);
                }
            }
            self.mark_dirty();
        }

        Ok(count)
    }

    /// Bulk-upsert override that minimises the time the HNSW write lock is held.
    ///
    /// Why: per-vector `upsert` acquires three write locks (`id_to_key`,
    /// `key_to_id`, `index`) for each call, and the original batch path held
    /// the HNSW write lock while calling `index.contains()` on every key —
    /// blocking concurrent searches for the entire batch. For a 640-vector
    /// batch on a hot daemon that was ~640 sequential C FFI calls (plus the
    /// pre-existence probe) under exclusive lock, which serialised all
    /// concurrent queries behind the indexer. usearch 2.25's Rust API exposes
    /// no multi-vector batch insert, so the wins come from (a) doing the
    /// `contains` probe under a read lock so the write lock only does work,
    /// and (b) decoupling the id-map locks from the HNSW write lock so the
    /// hot loop never touches `id_to_key`.
    /// What: four phases —
    /// 1. Validate dims (no locks). 2. Allocate keys for any new IDs under a
    /// single id-map write-lock pair, then drop those locks. 3. Snapshot
    /// `(key, &embedding)` pairs and pre-compute the existing-key set under a
    /// **read** lock on the HNSW index. 4. Acquire the HNSW write lock once,
    /// reserve capacity, remove pre-existing keys, then add every vector.
    /// Search results are identical to the previous implementation because
    /// the same `(key, vector)` pairs are inserted in the same order; only
    /// lock-hold duration changes.
    ///
    /// Per-item error isolation (issue #128): a single bad embedding — most
    /// commonly a NaN or all-zero vector emitted by the CoreML execution
    /// provider — used to make `index.add` fail and abort the whole call,
    /// silently dropping every other vector in a 128-file batch. Phase 4 now
    /// isolates failures: each `add` is attempted independently, the bad
    /// chunk id is logged at `warn`, and the offending item's key map entry
    /// is rolled back so it isn't left orphaned. The remaining vectors are
    /// committed normally. The call only returns `Err` when **every** add
    /// failed, which indicates a systemic problem (corrupt index, dim drift)
    /// rather than one stray vector.
    /// Test: `tests::test_upsert_and_search`, `test_upsert_replaces_existing`,
    /// `test_concurrent_reads`, and `test_upsert_batch_isolates_bad_vector`
    /// cover ordering, idempotent overwrite, reader parallelism, and the
    /// per-item isolation path.
    async fn upsert_batch(&self, items: &[(String, Vec<f32>)]) -> Result<()> {
        let _mutation_guard = self.save_lock.lock().await;
        self.refuse_if_closed("upsert")?;
        if items.is_empty() {
            return Ok(());
        }
        // #6571: one vector per chunk id is this store's contract, and a batch
        // carrying an id twice used to break it. Both occurrences resolved to
        // the same usearch key; the first `add` landed and every later one
        // failed with "Duplicate keys not allowed in high-level wrappers", after
        // which the failure rollback deleted the id→key mapping the successful
        // add had installed — orphaning a live vector and making the file
        // unsearchable. Collapsing here keeps the contract at the boundary that
        // enforces it, whatever the caller sends.
        let items: Vec<(&str, &[f32])> = dedupe_last_by_id(items);
        // Promote view → mutable on first write. No-op when already mutable.
        // Done before any other work so we never half-commit against a view.
        self.ensure_mutable().await?;
        // #14095: usearch cannot change a live graph's connectivity.
        self.widen_open_build().await;
        // Phase 1: validate dims up front so we don't half-commit on a bad batch.
        for (_, v) in &items {
            if v.len() != self.dim {
                return Err(anyhow!(
                    "embedding dim mismatch: got {}, expected {}",
                    v.len(),
                    self.dim
                ));
            }
        }

        // Phase 2: assign keys for any new IDs under a single id-map write-lock
        // pair, then drop the locks before touching the HNSW index. Snapshot the
        // resolved keys so phases 3 and 4 don't re-acquire `id_to_key`.
        let resolved_keys: Vec<u64> = {
            let mut id_map = self.id_to_key.write().await;
            let mut key_map = self.key_to_id.write().await;
            let mut out = Vec::with_capacity(items.len());
            for (id, _) in &items {
                let key = if let Some(&k) = id_map.get(*id) {
                    k
                } else {
                    let k = self.next_key.fetch_add(1, Ordering::Relaxed);
                    id_map.insert((*id).to_string(), k);
                    key_map.insert(k, (*id).to_string());
                    k
                };
                out.push(key);
            }
            out
        };

        // Phase 3: under a READ lock, determine which keys already exist in the
        // HNSW so the write lock only has to do the actual mutation. Concurrent
        // searches can still run during this probe.
        let existing: std::collections::HashSet<u64> = {
            let index = self.index.read().await;
            resolved_keys
                .iter()
                .copied()
                .filter(|k| index.contains(*k))
                .collect()
        };

        // Phase 4: acquire the HNSW write lock once. Reserve capacity, remove
        // pre-existing keys, then add every vector. The write lock now only
        // does the work that actually requires exclusive access — no
        // `contains` probes inside the hot loop.
        let index = self.index.write().await;
        let max_elem = hnsw_max_elements();
        if index.size() >= max_elem {
            return Err(anyhow!(
                "usearch index at TRUSTY_MAX_CHUNKS cap ({} elements) — refusing batch upsert",
                max_elem
            ));
        }
        // Reserve once for the worst case (every item is new). `existing.len()`
        // items will be removed first, but reserving for the full batch size
        // is a safe upper bound and avoids re-entering reserve mid-loop.
        let want = index.size().saturating_add(items.len());
        if want > index.capacity() {
            let mut new_cap = index.capacity().max(1);
            while new_cap < want {
                new_cap = new_cap.saturating_mul(2);
            }
            if new_cap > max_elem {
                new_cap = max_elem;
            }
            super::search_slots::reserve(&index, new_cap)?;
        }
        for &key in &existing {
            index
                .remove(key)
                .map_err(|e| anyhow!("usearch remove (for upsert) failed: {e}"))?;
            // #9450: each replacement unlinks the old node.
            self.compact.record(1);
        }

        // Per-item error isolation (issue #128). Each vector is screened and
        // added independently: a single bad embedding (NaN / zero vector from
        // CoreML) must not abort the whole batch. We collect the chunk ids
        // of any failures, then roll their key-map entries back (below)
        // after releasing the HNSW write lock, so a failed chunk leaves no
        // orphaned `id_to_key` / `key_to_id` entry that a later search would
        // try (and fail) to resolve.
        let mut failed: Vec<(String, String)> = Vec::new();
        for (key, (id, embedding)) in resolved_keys.iter().zip(items.iter()) {
            let id = *id;
            // Screen the vector first: a NaN/zero vector is not reliably
            // rejected by usearch's `add`, but it poisons cosine search if it
            // lands in the graph. Catching it here keeps the index clean.
            if let Err(reason) = validate_embedding(embedding) {
                failed.push((id.to_string(), format!("embedding {reason}")));
                continue;
            }
            if let Err(e) = index.add(*key, embedding) {
                failed.push((id.to_string(), e.to_string()));
            }
        }
        // The graph was mutated above (removes and/or adds attempted) — mark
        // dirty so the idle-demote sweep skips this store until the next
        // `save()` flush (issue #2164). Set while still holding the write
        // lock so a racing `try_demote_to_view` re-check under the same lock
        // always observes it.
        self.compact.note_growth(); // #14095
        self.mark_dirty();
        // Drop the HNSW write lock before touching the id maps so we don't
        // hold two write locks at once.
        drop(index);

        if failed.is_empty() {
            return Ok(());
        }

        // Roll back the key-map entries for the failed items so they don't
        // dangle. We only remove an `id_to_key` entry when it still points at
        // the key we allocated in phase 2 — an entry that already existed
        // (and whose old vector was removed above) is left as-is rather than
        // silently deleted, since its previous state was already lost and
        // re-removing the mapping wouldn't help.
        {
            let failed_ids: std::collections::HashSet<&str> =
                failed.iter().map(|(id, _)| id.as_str()).collect();
            let mut id_map = self.id_to_key.write().await;
            let mut key_map = self.key_to_id.write().await;
            for (id, key) in resolved_keys
                .iter()
                .zip(items.iter())
                .filter(|(_, (id, _))| failed_ids.contains(id))
                .map(|(key, (id, _))| (*id, key))
            {
                if !existing.contains(key) && id_map.get(id) == Some(key) {
                    id_map.remove(id);
                    key_map.remove(key);
                }
            }
        }

        let succeeded = items.len() - failed.len();
        for (id, err) in &failed {
            // #6571: report the error the add actually returned. This line used
            // to append "likely a NaN or zero embedding vector" to every
            // failure, which sent #6571 after an embedder defect for a batch
            // whose real error text was "Duplicate keys not allowed in
            // high-level wrappers". A degenerate vector already arrives here
            // with its own reason from `validate_embedding`.
            tracing::warn!(
                "usearch upsert_batch: skipped chunk '{id}' — add failed ({err}). \
                 The rest of the batch was indexed."
            );
        }

        if succeeded == 0 {
            // Every add failed — this is a systemic problem (corrupt index,
            // dimension drift), not one stray vector. Surface it so the
            // reindex orchestrator can abort rather than silently produce an
            // empty index.
            return Err(anyhow!(
                "usearch upsert_batch: all {} vectors failed to add — \
                 systemic failure, not isolated bad input (first error: {})",
                items.len(),
                failed.first().map(|(_, e)| e.as_str()).unwrap_or("<none>")
            ));
        }

        tracing::warn!(
            "usearch upsert_batch: {succeeded}/{} vectors indexed; {} skipped due to \
             add failures (see warnings above)",
            items.len(),
            failed.len()
        );
        Ok(())
    }

    /// See [`VectorStore::close`]; delegates to
    /// [`UsearchStore::close_and_unmap`] (#8167, #8232).
    async fn close(&self) -> Result<()> {
        self.close_and_unmap().await
    }

    /// See [`VectorStore::demote_to_view`]; delegates to
    /// [`UsearchStore::try_demote_to_view`] (issue #2164).
    async fn demote_to_view(&self) -> Result<bool> {
        self.try_demote_to_view().await
    }

    /// #10193: see [`VectorStore::view_snapshot_path`]. A racing promote can
    /// make the answer stale; the caller only reads the file ahead.
    async fn view_snapshot_path(&self) -> Option<std::path::PathBuf> {
        if !self.is_view.load(Ordering::Acquire) {
            return None;
        }
        self.hnsw_path.read().await.clone()
    }

    /// See [`VectorStore::persist_and_demote_after_write_cooldown`]; delegates
    /// to [`UsearchStore::try_demote_after_write_cooldown`] (issue #6826).
    async fn persist_and_demote_after_write_cooldown(
        &self,
        cooldown: std::time::Duration,
    ) -> Result<Option<super::types::DemoteStats>> {
        self.try_demote_after_write_cooldown(cooldown).await
    }

    /// #9450: see [`UsearchStore::try_demote_after_write_cooldown_with_compaction`].
    async fn persist_and_demote_after_write_cooldown_with_compaction(
        &self,
        cooldown: std::time::Duration,
        compact: bool,
    ) -> Result<Option<super::types::DemoteStats>> {
        self.try_demote_after_write_cooldown_with_compaction(cooldown, compact)
            .await
    }

    /// Issue #6299: keep `hnsw_path` / `is_view` truthful across a reindex's
    /// staged→live HNSW swap. See
    /// [`UsearchStore::resolve_staged_snapshot_inner`] for the mechanics.
    async fn resolve_staged_snapshot(
        &self,
        staged: &Path,
        live: &Path,
        outcome: StagedSwapOutcome,
    ) -> Result<()> {
        self.resolve_staged_snapshot_inner(staged, live, outcome)
            .await
    }

    /// #6822: report the precision the LIVE index holds. See
    /// [`UsearchStore::live_quant`].
    async fn vector_quant_label(&self) -> Option<&'static str> {
        self.live_quant().await.map(|q| q.label())
    }

    /// #9450: see [`UsearchStore::spawn_heal_on_load`]. Fully qualified so
    /// this never resolves back to itself.
    fn spawn_heal_on_load(self: std::sync::Arc<Self>, index_id: String, reindexing: ReindexProbe) {
        UsearchStore::spawn_heal_on_load(self, index_id, reindexing);
    }

    /// #9450: see [`UsearchStore::spawn_compact_once_quiet`]. Fully qualified
    /// so this never resolves back to itself.
    fn spawn_compact_once_quiet(
        self: std::sync::Arc<Self>,
        index_id: String,
        reindexing: ReindexProbe,
    ) {
        UsearchStore::spawn_compact_once_quiet(self, index_id, reindexing);
    }

    /// #9450: rebuild the graph. See [`UsearchStore::compact_graph_now`].
    async fn compact_graph(&self, mode: CompactMode) -> Result<Option<CompactReport>> {
        self.compact_graph_now(mode).await
    }

    /// #6822: the operator-run scalar-precision backfill. See
    /// [`UsearchStore::requantize`].
    async fn requantize(
        &self,
        target: VectorQuant,
        dry_run: bool,
    ) -> Result<Option<RequantizeReport>> {
        // Fully qualified so this never resolves back to itself.
        UsearchStore::requantize(self, target, dry_run)
            .await
            .map(Some)
    }
}
