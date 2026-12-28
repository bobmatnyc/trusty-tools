//! In-place reachability repair at the end of a full index build (#14095).
//!
//! Why: a store filled from empty strands nodes as it grows: 1,106 of 150K
//! dim-384 keys missed their own query at connectivity 16, and 128-142 at 32.
//! A rebuild (`usearch_compact`) would cure that with a second full graph in
//! memory. Repairing the live graph needs none.
//! What: a store made by `UsearchStore::new` is an *open build*
//! ([`CompactState::build_open`]). Each growing write leaves its heal marker
//! at 0, so every checkpoint tells the next load that the repair is due.
//! - [`UsearchStore::widen_open_build`] moves the graph to the connectivity
//!   `hnsw_tuning` gives once it outgrows [`LARGE_INDEX_KEYS`]; usearch cannot
//!   change it in place. It runs once, while the graph is ~50K keys.
//! - [`UsearchStore::finish_build`] (`CompactMode::BuildEnd`) runs
//!   [`UsearchStore::repair_in_place`] and closes the build.
//!
//! The repair holds the graph lock for one slice at a time, so searches and
//! writes run between slices.
//! Test: `super::build_repair_14095_tests`.

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Instant;

use anyhow::{anyhow, Result};

use super::hnsw_tuning::{connectivity_for, LARGE_INDEX_KEYS};
use super::types::CompactReport;
use super::usearch_compact::{compact_threshold, CompactState, GRAPH_HEAL_EPOCH};
use super::usearch_relink::{
    finish, reinsert_all, repair_steps, sweep, Outcome, Sweep, VectorLost, MAX_PASSES,
};
use super::usearch_requant::{no_fault, rebuild_threads, RebuildFault};
use super::usearch_store::UsearchStore;

/// Keys swept under one hold of the graph read lock. A writer waiting for the
/// lock holds up new searches, so a hold must stay well under a second.
const SWEEP_SLICE: usize = 4096;

/// Keys re-inserted under one hold of the mutation gate and graph write lock.
const REINSERT_SLICE: usize = 32;

impl CompactState {
    /// Note a write that grew the graph: an open build is unrepaired again.
    pub(super) fn note_growth(&self) {
        if self.build_open() {
            self.set_heal_epoch(0);
        }
    }

    /// `true` for an open build whose graph changed since its last repair.
    pub(super) fn build_repair_due(&self) -> bool {
        self.build_open() && self.heal_epoch() < GRAPH_HEAL_EPOCH
    }
}

impl UsearchStore {
    /// Give an open build the connectivity its size calls for (#14095).
    ///
    /// Why: `new` cannot know the final size and picks 16; 32 is what
    /// `hnsw_tuning` gives above [`LARGE_INDEX_KEYS`]. Doing it here costs one
    /// ~50K-key copy; doing it at the end would need a second full graph.
    /// What: a no-op unless this is an open build past the size step on a
    /// narrower graph. Otherwise copies the graph into a wider one and swaps.
    /// Searches use the old graph meanwhile. A failure logs a WARN, keeps the
    /// old graph and is not retried; `finish_build` then rebuilds instead.
    /// Precondition: the caller holds `save_lock` and the graph is mutable.
    /// Test: `super::build_repair_14095_tests::a_large_build_is_widened_and_every_key_finds_itself`.
    pub(super) async fn widen_open_build(&self) {
        if !self.compact.build_open() || self.compact.widen_failed.load(Ordering::Acquire) {
            return;
        }
        let kind = {
            let index = self.index.read().await;
            let size = index.size();
            if size <= LARGE_INDEX_KEYS || index.connectivity() >= connectivity_for(size) {
                return;
            }
            index.scalar_kind()
        };
        let mapped = self.id_to_key.read().await.len();
        let started = Instant::now();
        let rebuilt = match self.rebuild_at(kind, "build widening", no_fault()).await {
            Ok((rebuilt, 0)) if rebuilt.size() == mapped => rebuilt,
            other => {
                self.compact.widen_failed.store(true, Ordering::Release);
                let why = match other {
                    Ok((_, missing)) => format!("{missing} vectors unreadable"),
                    Err(e) => format!("{e:#}"),
                };
                tracing::warn!("usearch: could not widen a growing graph ({why}) (#14095)");
                return;
            }
        };
        let old = {
            let mut index = self.index.write().await;
            let old = std::mem::replace(&mut *index, rebuilt);
            self.mark_dirty();
            old
        };
        // Free the old graph off the runtime and outside the graph lock.
        let _ = tokio::task::spawn_blocking(move || drop(old)).await;
        tracing::info!(
            "usearch: widened a growing graph at {mapped} vectors in {} ms (#14095)",
            started.elapsed().as_millis()
        );
    }

    /// End a full build: repair the graph and close the build (#14095).
    ///
    /// Why: see the module docs.
    /// What: `Ok(None)` when no build is open, the store is empty, or the
    /// graph is already repaired. A churned graph, or one whose connectivity
    /// does not fit its size, is rebuilt (`compact_with_fault`); any other is
    /// repaired in place. The build closes only when the last full check found
    /// every key; otherwise the marker stays 0 and the next load tries again.
    /// Writes nothing to disk; the caller saves.
    /// Precondition: the caller holds the daemon-wide heal gate.
    /// Test: `super::build_repair_14095_tests::every_key_finds_itself_after_a_full_build`,
    /// `super::build_repair_14095_tests::a_failed_reinsert_keeps_the_vector_and_the_repair_due`.
    pub(super) async fn finish_build(&self, fault: RebuildFault) -> Result<Option<CompactReport>> {
        if !self.compact.build_open() {
            return Ok(None);
        }
        let (live, connectivity) = {
            let index = self.index.read().await;
            (index.size(), index.connectivity())
        };
        if live == 0 {
            return Ok(None);
        }
        let report = if !self.compact.build_repair_due() {
            None
        } else if self.compact.churn() >= compact_threshold(live)
            || connectivity != connectivity_for(live)
        {
            Some(self.compact_with_fault(fault).await?)
        } else {
            Some(self.repair_in_place(fault).await?)
        };
        let _gate = self.save_lock.lock().await;
        if !self.compact.build_repair_due() {
            self.compact.set_build_open(false);
        }
        Ok(report)
    }

    /// Sweep every mapped key and re-link the stranded ones in the live graph,
    /// at most [`MAX_PASSES`] times; the last step is always a full sweep.
    ///
    /// Postcondition: the heal marker is current only when that last sweep
    /// found every key and no write landed since before it copied its keys; a
    /// remainder is logged with its count and index path. A vector whose
    /// re-insert fails is put back and the call returns `Err`.
    /// Test: `super::build_repair_14095_tests::every_key_finds_itself_after_a_full_build`,
    /// `super::build_repair_14095_tests::a_vector_that_cannot_be_put_back_is_unmapped_and_reported`,
    /// `super::repair_races_14095_tests::a_write_during_the_last_sweep_keeps_the_repair_due`.
    pub(super) async fn repair_in_place(&self, fault: RebuildFault) -> Result<CompactReport> {
        let started = Instant::now();
        {
            let _gate = self.save_lock.lock().await;
            self.refuse_if_closed("repair")?;
            self.ensure_mutable().await?;
        }
        let vectors_before = self.index.read().await.size();
        let mut out = Outcome::default();
        let mut swept = (0, 0);
        for pass in 0..=MAX_PASSES {
            swept = {
                let _gate = self.save_lock.lock().await;
                self.graph_version()
            };
            let found = self.sweep_live().await?;
            if pass == 0 {
                out.duplicate_ties = found.duplicate_ties;
            }
            out.passes.push(found.stranded.len());
            if found.stranded.is_empty() || pass == MAX_PASSES {
                break;
            }
            let stranded: Vec<u64> = found.stranded.into_iter().map(|(_, key)| key).collect();
            out.relinked += stranded.len();
            let slots = self.slots.sweep().await?;
            let index = self.index.clone().read_owned().await;
            let steps = tokio::task::spawn_blocking(move || {
                let _slots = slots;
                repair_steps(&index, stranded, pass)
            })
            .await
            .map_err(|e| anyhow!("usearch repair plan panicked: {e}"))??;
            for (keys, beam) in steps {
                for slice in keys.chunks(REINSERT_SLICE) {
                    self.reinsert_live(slice.to_vec(), beam, &fault).await?;
                }
            }
        }
        let path = self.snapshot_path_label().await;
        finish(&out, "the end of a build", &path, started);
        let stranded = out.left();
        let _gate = self.save_lock.lock().await;
        self.refuse_if_closed("repair")?;
        // A view load may have demoted the store between slices; the marker
        // only reaches disk from a mutable store.
        self.ensure_mutable().await?;
        // The last sweep did not check a write that landed after it began.
        let written = self.graph_version() != swept;
        if stranded == 0 && !written {
            self.compact.set_heal_epoch(GRAPH_HEAL_EPOCH);
        } else if written {
            tracing::info!(
                path = %path,
                "usearch: the graph was written during the last repair sweep, so the repair \
                 stays due (#14095)"
            );
        }
        self.mark_dirty();
        Ok(CompactReport {
            vectors_before,
            vectors_after: self.index.read().await.size(),
            churn_cleared: 0,
            missing: 0,
            stranded,
            elapsed_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        })
    }

    /// Moves on every change to the graph: `graph_epoch`, and the churn count
    /// for a replacement whose add then failed. Read it under `save_lock`.
    fn graph_version(&self) -> (u64, u64) {
        (self.graph_epoch(), self.compact.churn())
    }

    /// Search every mapped key with its stored vector, one slice of keys per
    /// hold of the graph read lock. A key removed meanwhile is skipped.
    async fn sweep_live(&self) -> Result<Sweep> {
        let keys: Vec<u64> = self.id_to_key.read().await.values().copied().collect();
        let (keys, dim) = (Arc::new(keys), self.dim);
        let threads = rebuild_threads(keys.len());
        let mut all = Sweep::default();
        for start in (0..keys.len()).step_by(SWEEP_SLICE) {
            let slots = self.slots.sweep().await?;
            let index = self.index.clone().read_owned().await;
            self.refuse_if_closed("repair")?;
            let keys = Arc::clone(&keys);
            let part = tokio::task::spawn_blocking(move || {
                let _slots = slots;
                let slice = &keys[start..keys.len().min(start + SWEEP_SLICE)];
                sweep(&index, slice.len(), dim, threads, &|i, buffer| {
                    let got = index
                        .get(slice[i], buffer)
                        .map_err(|e| anyhow!("usearch read of key {} failed: {e}", slice[i]))?;
                    Ok((got > 0).then_some(slice[i]))
                })
            })
            .await
            .map_err(|e| anyhow!("usearch repair sweep panicked: {e}"))??;
            all.stranded.extend(part.stranded);
            all.duplicate_ties += part.duplicate_ties;
        }
        Ok(all)
    }

    /// Re-insert `keys` under one hold of the mutation gate and graph lock.
    ///
    /// What: on an error the failing vector is back in the graph, or, if that
    /// failed too, its chunk id is unmapped so the next embed pass owes it.
    async fn reinsert_live(
        &self,
        keys: Vec<u64>,
        beam: Option<usize>,
        fault: &RebuildFault,
    ) -> Result<()> {
        let fault = fault.clone();
        let _gate = self.save_lock.lock().await;
        self.refuse_if_closed("repair")?;
        self.ensure_mutable().await?;
        let index = self.index.clone().write_owned().await;
        let done = tokio::task::spawn_blocking(move || reinsert_all(&index, &keys, beam, &fault))
            .await
            .map_err(|e| anyhow!("usearch re-link task panicked: {e}"));
        self.mark_dirty();
        let done = done?;
        if let Some(VectorLost { key, .. }) = done.as_ref().err().and_then(|e| e.downcast_ref()) {
            if let Some(id) = self.key_to_id.write().await.remove(key) {
                self.id_to_key.write().await.remove(&id);
            }
            self.removed_since_save.fetch_add(1, Ordering::AcqRel);
        }
        done
    }
}
