//! Dream cycle passes: content-prune, dedup, prune, compact, closet refresh.
//!
//! Why: Extracted from dream.rs to keep each file under the 500-SLOC cap
//! (#607). Each pass is a focused async function called by `Dreamer::dream_cycle`.
//! The inference-backed semantic half moved on to `semantic.rs` in #7106 so the
//! chunked-embedding rewrite below had room to land.
//! What: `content_prune_pass`, `dedup_pass`, `prune_pass`, `compact_pass`,
//! `refresh_closets`.
//! Test: `dream_cycle_merges_duplicates`, `dream_cycle_prunes_low_importance`,
//! `closet_refresh_builds_index`,
//! `concurrency_tests::dedup_embeds_in_bounded_chunks`.

use super::helpers::{
    build_closet_index, is_low_quality_content, persist_merge, rebuild_index_from_drawers,
};
use crate::engine::decay::DecayConfig;
use crate::engine::embed::Embedder;
use crate::engine::excluded_rooms::ExcludedRoomIds;
use crate::engine::maintenance_log::DeletionReason;
use crate::engine::palace::Drawer;
use crate::engine::retrieval::{PalaceHandle, shared_embedder};
use crate::engine::store::vector::VectorStore;
use crate::engine::timeouts;
use anyhow::{Context, Result};
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

/// Drawers embedded per `embed_batch` call inside [`dedup_pass`] (#7106).
///
/// Why: the pass used to embed a palace's entire corpus in ONE call. Between
/// the caller's `Vec<String>`, `FastEmbedder`'s cache-miss list, the owned copy
/// it hands the blocking task, and the returned vectors, one cycle held roughly
/// six copies of the corpus at peak — multiplied by however many cycles ran at
/// once. Chunking bounds every one of those copies to this many drawers,
/// regardless of palace size.
/// What: 16 drawers per call — the same figure the embedder now enforces on
/// every ONNX inference (`DEFAULT_EMBED_ONNX_BATCH`). The two must match: this
/// pass checks its wall-clock budget BETWEEN calls, so a chunk larger than the
/// embedder's own batch would hide several inferences inside one uninterruptible
/// step, and a smaller one would only add `spawn_blocking` hops. 256 was this
/// constant's first value; it bounded how much of the corpus the pass held, but
/// not the inference underneath, which is the allocation that actually reached
/// 21.3 GB.
/// Test: `concurrency_tests::dedup_embeds_in_bounded_chunks`.
pub(super) const DREAM_EMBED_CHUNK: usize = 16;

/// Drop drawers whose content is recognisably noise.
///
/// Why: The write-path blocklist (PR #221) only gates new writes. Pre-
/// existing drawers that slipped through before the gate need periodic
/// cleanup; the dream cycle is the right place for retroactive quality
/// enforcement so palaces self-heal without admin migrations.
/// What: Snapshots the in-memory drawer table, applies the same content
/// rule the write path uses (`filter::blocklist_match` — a prefix-anchored
/// `starts_with` check against `BLOCKLIST_PATTERNS`, not a substring match)
/// plus a word-count floor, and forgets each matching drawer via
/// `PalaceHandle::forget`. Respects the per-cycle wall-clock `budget`
/// deadline.
///
/// #7106: the scan reads the drawer table under its read lock and collects only
/// the victim ids, instead of cloning every `Drawer` in the palace. The scan
/// body is pure — no `.await` runs while the lock is held.
/// Test: `dream_content_prune_drops_blocklist_drawer`,
/// `dream_content_prune_drops_short_drawer`,
/// `dream_content_prune_keeps_good_drawer`.
pub(super) async fn content_prune_pass(
    handle: &Arc<PalaceHandle>,
    started: std::time::Instant,
    budget: Duration,
    min_words: usize,
) -> Result<usize> {
    let victims: Vec<Uuid> = {
        let drawers = handle.drawers.read();
        let mut victims: Vec<Uuid> = Vec::new();
        for drawer in drawers.iter() {
            if started.elapsed() >= budget {
                break;
            }
            // spec-001: Task drawers are protected — never evicted by any pass.
            if drawer.drawer_type.is_protected() {
                continue;
            }
            if is_low_quality_content(drawer.content(), min_words) {
                victims.push(drawer.id);
            }
        }
        victims
    };

    // #5231: report drawers actually dropped. This loop can also exit early on
    // the wall-clock budget, so `victims.len()` over-reported even when every
    // attempted forget succeeded.
    let mut count = 0usize;
    for id in victims {
        if started.elapsed() >= budget {
            break;
        }
        // #8732: recorded as a maintenance deletion, not a bare forget.
        match handle
            .forget_for_maintenance(id, DeletionReason::DreamContentPrune, None)
            .await
        {
            Ok(outcome) if outcome.is_deleted() => count += 1,
            Ok(_) => {}
            Err(e) => tracing::warn!(?id, "dream content prune: forget failed: {e:#}"),
        }
    }
    Ok(count)
}

/// Remove orphaned vectors from the HNSW index whose drawer row no longer exists.
///
/// Why: Dedup and prune remove drawers via `handle.forget`, which removes
/// the matching vector. But over a palace's lifetime, vectors can also be
/// orphaned by partial writes, schema migrations, or pre-fix bugs that
/// dropped drawer rows without removing the corresponding vector. This
/// pass closes the gap and clears the `index_vectors >> drawer_records`
/// cold-start warning (issue #33).
/// What: Snapshots drawer ids into a `HashSet`, asks the vector store for
/// every id it currently tracks, and removes any vector whose id is not
/// in the drawer set. Respects the per-cycle wall-clock budget. Returns 0
/// silently when the vector store can't enumerate ids (e.g. cold reload
/// before any upsert this session).
/// Test: `dream_cycle_compacts_orphaned_vectors`.
pub(super) async fn compact_pass(
    handle: &Arc<PalaceHandle>,
    started: std::time::Instant,
    budget: Duration,
) -> Result<usize> {
    let mut removed: usize = 0;
    // #6208: snapshot the drawer set and reclaim orphans while holding the
    // palace write mutex — the same lock `remember`/`forget` hold. Without it,
    // a `remember` mid-flight (vector upserted at handle.rs:~686, drawer not yet
    // pushed at ~708) exposes a vector with no matching drawer, which this pass
    // would remove as a false orphan and lose permanently. The guard makes that
    // intermediate state unobservable here; it is released before the rebuild
    // below, which re-takes it independently (no reentrancy — tokio::Mutex is
    // not reentrant). `remember` never holds this across `compact_pass`, and the
    // idle dreamer holds only the `is_compacting` flag, so this cannot deadlock.
    let (drawer_count, index_entries) = {
        let _write_guard = timeouts::lock_with_timeout(
            &handle.write_mutex,
            timeouts::write_lock_timeout(),
            handle.id.as_str(),
        )
        .await?;
        let drawer_ids: HashSet<Uuid> = handle.drawers.read().iter().map(|d| d.id).collect();

        // Addressable pass: walk every id our key_map knows about and drop
        // anything missing from the drawer table.
        let vector_ids = handle.vector_store.all_ids();
        for vid in vector_ids {
            if started.elapsed() >= budget {
                break;
            }
            if drawer_ids.contains(&vid) {
                continue;
            }
            match handle.vector_store.remove(vid).await {
                Ok(()) => removed += 1,
                Err(e) => tracing::warn!(?vid, "dream compact: vector remove failed: {e:#}"),
            }
        }
        // #9275: a chunked drawer's rows count once (a rebuild would drop
        // every chunk but the first); rows naming no drawer still count.
        let index_entries = handle
            .vector_store
            .entry_count()
            .context("dream compact: count vector entries")?;
        (drawer_ids.len(), index_entries)
    };

    // Fallback rebuild: if the index still reports significantly more
    // vectors than the drawer table holds (e.g. keyless rows, or keys that
    // name no drawer, which the addressable pass cannot enumerate), reset the
    // index and re-upsert every drawer from scratch. Costly but bounded — only runs when the divergence is
    // material, and re-embedding 100s of drawers takes <1s on the local
    // ONNX model.
    // Only rebuild when we have drawers to re-embed AND the index has at
    // least 1 + 2*drawer_count entries (well past noise). Avoids tight
    // rebuild loops on a healthy small palace.
    if drawer_count > 0 && index_entries > drawer_count.saturating_mul(2) + 1 {
        let report = rebuild_index_from_drawers(handle, started, budget)
            .await
            .map_err(|e| e.context("dream compact rebuild"))?;
        // #9275: each skipped drawer is logged by the rebuild; this is the sum.
        if report.skipped > 0 {
            tracing::warn!(
                palace = %handle.id, skipped = report.skipped,
                "#9275: dream rebuild left drawers with no vector; embed health reports them"
            );
        }
        let rebuilt = report.rebuilt;
        // `rebuilt` counts every drawer we re-upserted; the number of
        // orphans removed via rebuild is `index_size_before - drawer_count`.
        // Surface a conservative `removed` increment by counting the
        // delta as orphans dropped from the index.
        let delta = index_entries.saturating_sub(rebuilt);
        removed = removed.saturating_add(delta);
    }

    Ok(removed)
}

/// What one dedup pass did (#9391).
///
/// Why: a merge whose persist or loser-evict failed is logged and skipped so
/// the rest of the pass still runs. The cycle must still learn of it: a pass
/// that left a duplicate pair behind must not settle the palace.
/// What: `merged` counts merges whose text persisted; `failed` counts merges
/// whose persist failed plus losers that could not be evicted.
/// Test: `settled_corpus_tests::a_failed_merge_persist_does_not_settle_the_palace`,
/// `settled_corpus_tests::a_failed_loser_evict_does_not_settle_the_palace`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct DedupOutcome {
    pub(super) merged: usize,
    pub(super) failed: usize,
}

/// Find near-duplicates and merge survivors; returns a [`DedupOutcome`].
///
/// Why: The previous implementation initialised `FastEmbedder` once but
/// then called `recall_deep` per drawer — each call does a fresh embed
/// (50–100ms on the local ONNX model) plus an L3 search. On a palace with
/// ~100 drawers that's >5s, which exceeded the per-cycle budget (issue
/// #55). Batch-embedding all drawer contents upfront turns the inner loop
/// into pure vector arithmetic via `vector_store.search`, which is
/// sub-millisecond per query.
/// What: Snapshots drawers once, then walks the snapshot in
/// [`DREAM_EMBED_CHUNK`]-sized chunks — embedding one chunk, using those
/// vectors to search the HNSW index for near-duplicates, and dropping them
/// before the next chunk. `vector_store.search` returns pure cosine similarity
/// (1 - distance), so no importance-renormalisation is required. Survivors are
/// picked by `helpers::pick_survivor` (#9172); each merge is persisted before
/// its loser is forgotten.
///
/// #7106: the chunking is the memory fix. The single whole-corpus `embed_batch`
/// this replaced held the entire palace, in about six copies, for the length of
/// one ONNX call — and every concurrent cycle held its own set.
/// Test: `dream_cycle_merges_duplicates`,
/// `concurrency_tests::dedup_embeds_in_bounded_chunks`.
pub(super) async fn dedup_pass(
    handle: &Arc<PalaceHandle>,
    started: std::time::Instant,
    budget: Duration,
    dedup_threshold: f32,
    embedder: Option<Arc<dyn Embedder + Send + Sync>>,
) -> Result<DedupOutcome> {
    // Reuse the process-wide shared embedder instead of constructing a
    // fresh ONNX session for every dream cycle (issue #57). The previous
    // per-cycle construction multiplied the daemon's memory footprint by
    // the number of palaces. #9391: `Some` is a test dreamer's own embedder.
    let embedder = match embedder {
        Some(embedder) => embedder,
        None => shared_embedder()
            .await
            .context("acquire shared embedder for dream dedup")?,
    };
    dedup_pass_with_embedder(
        handle,
        started,
        budget,
        dedup_threshold,
        embedder.as_ref(),
        timeouts::embed_batch_timeout(),
    )
    .await
}

/// [`dedup_pass`] against a caller-supplied embedder.
///
/// Why: the pass's contract with the embedder — chunk size, and that the
/// wall-clock budget is checked BEFORE each chunk is paid for — is exactly what
/// #7106 changed, and it cannot be observed through the process-wide
/// `shared_embedder` singleton, which a test cannot re-seed per case. Taking
/// the embedder as a parameter gives that contract a direct test seam without
/// putting a test-only hook on the production path.
/// What: identical to [`dedup_pass`] with the embedder and its per-call ceiling
/// already resolved. `embed_timeout` bounds each chunk; a chunk that exceeds it
/// ends the pass with an error rather than holding the cycle's concurrency
/// permit on a wedged embedder. Production passes
/// `timeouts::embed_batch_timeout()`; taking it as a parameter is what lets the
/// timeout be tested without mutating the process environment.
/// Test: `concurrency_tests::dedup_embeds_in_bounded_chunks`,
/// `concurrency_tests::the_cycle_budget_stops_dedup_between_chunks`,
/// `concurrency_tests::a_wedged_embedder_ends_the_dedup_pass_with_an_error`,
/// `dedup_never_merges_a_prompts_drawer`.
pub(super) async fn dedup_pass_with_embedder(
    handle: &Arc<PalaceHandle>,
    started: std::time::Instant,
    budget: Duration,
    dedup_threshold: f32,
    embedder: &(dyn Embedder + Send + Sync),
    embed_timeout: Duration,
) -> Result<DedupOutcome> {
    // #9389: a write-only drawer is neither a merge source nor a neighbour
    // (`dedup_one` resolves neighbours from this snapshot), so its text is
    // never folded into a readable drawer.
    let excluded = ExcludedRoomIds::resolve(&handle.kg);
    let snapshot: Vec<Drawer> = handle
        .drawers
        .read()
        .iter()
        .filter(|d| !excluded.contains(d.room_id))
        .cloned()
        .collect();
    if snapshot.len() < 2 {
        return Ok(DedupOutcome::default());
    }

    let mut outcome = DedupOutcome::default();
    let mut already_removed: HashSet<Uuid> = HashSet::new();

    for chunk in snapshot.chunks(DREAM_EMBED_CHUNK) {
        // #7106: the budget is spent BETWEEN chunks, before this chunk's embed
        // is paid for. The pre-fix check sat after one whole-corpus call, so a
        // cycle could blow its budget by a factor of minutes in a single step.
        if started.elapsed() >= budget {
            break;
        }
        let contents: Vec<String> = chunk.iter().map(|d| d.content().to_string()).collect();
        // #7106: every other `embed_batch` caller in this crate wraps the call
        // in the shared ceiling (`deferred_embed`, `write_pipeline`,
        // `share::import`). An unwrapped one here would let a wedged embedder
        // hold a dream permit indefinitely, which is exactly the blocking the
        // permit exists to bound. A timed-out chunk ends the pass with an
        // error, so the cycle writes no partial stats and drops its permit.
        let vectors = tokio::time::timeout(embed_timeout, embedder.embed_batch(&contents))
            .await
            .map_err(|_| {
                anyhow::anyhow!(
                    "embed_batch of {} drawers timed out after {embed_timeout:?} \
                     during dream dedup",
                    contents.len()
                )
            })?
            .map_err(|e| e.context("batch embed drawers for dream dedup"))?;
        drop(contents);

        if vectors.len() != chunk.len() {
            // Defensive: embedder must return one vector per input.
            anyhow::bail!(
                "embedder returned {} vectors for {} drawers",
                vectors.len(),
                chunk.len()
            );
        }

        for (drawer, query_vec) in chunk.iter().zip(vectors.iter()) {
            if started.elapsed() >= budget {
                break;
            }
            if already_removed.contains(&drawer.id) {
                continue;
            }
            // spec-001: never merge away a protected Task drawer.
            if drawer.drawer_type.is_protected() {
                continue;
            }
            dedup_one(
                handle,
                &snapshot,
                drawer,
                query_vec,
                MergeRule {
                    threshold: dedup_threshold,
                    embedder,
                    embed_timeout,
                },
                &mut already_removed,
                &mut outcome,
            )
            .await?;
        }
        // `vectors` drops here — the next chunk never overlaps this one's.
    }
    Ok(outcome)
}

/// How [`dedup_one`] merges: the score floor, and the embedder and per-chunk
/// ceiling that re-embed a changed survivor (#9275).
#[derive(Clone, Copy)]
struct MergeRule<'a> {
    threshold: f32,
    embedder: &'a (dyn Embedder + Send + Sync),
    embed_timeout: Duration,
}

/// Merge `drawer`'s nearest duplicate, if it has one above the threshold.
///
/// Why: the chunked rewrite (#7106) nests a chunk loop around what used to be
/// one flat loop; hoisting the per-drawer body keeps both [`dedup_pass`] and
/// this file inside their size budgets and leaves the merge rule in one place.
/// What: searches the HNSW index with `query_vec`, takes the first neighbour
/// that is a different, not-yet-removed, unprotected drawer scoring at least
/// `rule.threshold`, persists the merge via `helpers::persist_merge` (which
/// re-embeds a changed survivor with `rule`'s embedder and ceiling), then
/// forgets the loser. Adds to `outcome` — at most one merge per source, which
/// keeps the pass's behaviour predictable. A failed persist or evict is logged
/// and counted in `outcome.failed` (#9391), not returned as an error.
/// Test: `dream_cycle_merges_duplicates`,
/// `concurrency_tests::chunking_preserves_dedup_behaviour`,
/// `dedup_survivor_tests::a_failed_merge_persist_keeps_the_duplicate`.
async fn dedup_one(
    handle: &Arc<PalaceHandle>,
    snapshot: &[Drawer],
    drawer: &Drawer,
    query_vec: &[f32],
    rule: MergeRule<'_>,
    already_removed: &mut HashSet<Uuid>,
    outcome: &mut DedupOutcome,
) -> Result<()> {
    // Top-3 keeps the dedup pass cheap; the first neighbor is `drawer`
    // itself (score ~1.0) so we look at index 1+. `vector_store.search`
    // returns pure cosine similarity — no importance weighting baked
    // in, so we can compare directly to `rule.threshold`.
    let hits = handle.vector_store.search(query_vec, 3).await?;
    for hit in hits.into_iter() {
        if hit.drawer_id == drawer.id || already_removed.contains(&hit.drawer_id) {
            continue;
        }
        if hit.score < rule.threshold {
            continue;
        }
        // Resolve the loser's drawer record from the snapshot. If it's
        // not in the snapshot (e.g. orphan vector), skip — the compact
        // pass will clean it up.
        let Some(hit_drawer) = snapshot.iter().find(|d| d.id == hit.drawer_id) else {
            continue;
        };
        // spec-001: a protected Task drawer must never be merged away, even
        // when it is the lower-importance side of a near-duplicate pair.
        if hit_drawer.drawer_type.is_protected() {
            continue;
        }

        // #9172: the survivor is chosen on the live rows and the merged text is
        // persisted BEFORE the loser is deleted. A failed persist deletes
        // nothing, so the loser stays the durable copy of its own text.
        // #9275: the merged survivor is re-embedded as a full chunk group.
        let merge = persist_merge(
            handle,
            drawer.id,
            hit_drawer.id,
            rule.embedder,
            rule.embed_timeout,
        );
        let (survivor_id, loser_id) = match merge.await {
            Ok(Some(pair)) => pair,
            Ok(None) => continue,
            Err(e) => {
                tracing::warn!(
                    palace = %handle.id, a = %drawer.id, b = %hit_drawer.id,
                    "#9172: dream dedup merge not persisted; both drawers kept: {e:#}"
                );
                // #9391: the pair is still a duplicate; the cycle must not settle.
                outcome.failed += 1;
                return Ok(());
            }
        };
        #[cfg(test)]
        merge_seam::after_merge_persisted(handle.id.as_str()).await?;
        // #5231: surface a failed loser-eviction instead of discarding it —
        // the merged text is already durable, so a kept loser is a duplicate,
        // not a loss. #8732: the record names the survivor and the score.
        let survivor_ref = Some((survivor_id, Some(hit.score)));
        if let Err(e) = handle
            .forget_for_maintenance(loser_id, DeletionReason::DreamDedup, survivor_ref)
            .await
        {
            tracing::warn!(id = ?loser_id, "dream dedup: loser evict failed: {e:#}");
            outcome.failed += 1;
        }
        already_removed.insert(loser_id);
        outcome.merged += 1;
        return Ok(());
    }
    Ok(())
}

/// Drop drawers whose effective importance is below `prune_importance`
/// AND that are older than 30 days. Returns the prune count.
///
/// #7106: reads the drawer table under its read lock and collects only the
/// victim ids rather than cloning every `Drawer`. Every computation in the scan
/// is pure, so no `.await` runs while the lock is held.
pub(super) async fn prune_pass(
    handle: &Arc<PalaceHandle>,
    started: std::time::Instant,
    budget: Duration,
    prune_importance: f32,
) -> Result<usize> {
    const MIN_AGE_DAYS: f32 = 30.0;
    let victims: Vec<Uuid> = {
        let drawers = handle.drawers.read();
        let mut victims: Vec<Uuid> = Vec::new();
        for drawer in drawers.iter() {
            if started.elapsed() >= budget {
                break;
            }
            // spec-001: Task drawers are never pruned, regardless of age or
            // decayed importance.
            if drawer.drawer_type.is_protected() {
                continue;
            }
            let age = DecayConfig::age_days(drawer.created_at);
            let boost = drawer.accumulated_boost(&handle.decay_config);
            let eff = handle
                .decay_config
                .effective_importance(drawer.importance, age, boost);
            // `<=` (not `<`): once a drawer's effective importance decays to
            // the floor — meaning it's old and unimportant enough that the
            // decay clamp kicked in — it becomes prunable. Using strict `<`
            // here created the floor-collision bug (#55): with the default
            // `floor = prune_importance = 0.05`, the condition `eff < 0.05`
            // was unsatisfiable, so nothing was ever pruned.
            if eff <= prune_importance && age > MIN_AGE_DAYS {
                victims.push(drawer.id);
            }
        }
        victims
    };

    // #5231: report drawers actually dropped, not candidates considered.
    let mut count = 0usize;
    for id in victims {
        match handle
            .forget_for_maintenance(id, DeletionReason::DreamPrune, None)
            .await
        {
            Ok(outcome) if outcome.is_deleted() => count += 1,
            Ok(_) => {}
            Err(e) => tracing::warn!(?id, "dream prune: forget failed: {e:#}"),
        }
    }
    Ok(count)
}

/// Rebuild closets: simple whitespace tokenization, stop-word filter,
/// keyword -> drawer ids. Returns the number of keywords indexed.
///
/// #7106: builds the index straight from the drawer table's read guard instead
/// of cloning the table first. The build is synchronous, so the read lock is
/// never held across an `.await`, and it is released before the closet write
/// lock is taken.
pub(super) fn refresh_closets(handle: &Arc<PalaceHandle>) -> usize {
    let new_index = {
        let drawers = handle.drawers.read();
        build_closet_index(&drawers)
    };
    let count = new_index.len();
    let mut closets = handle.closets.write();
    *closets = new_index;
    count
}

/// Test seam between a persisted dedup merge and the loser's forget (#9172).
///
/// Why: the cross-cycle interleaving that lost text happens in exactly that
/// window, and a test can only drive it deterministically by pausing there.
/// #8246: a cycle that fails after a persisted merge is driven from here too.
/// What: a per-palace async hook; [`dedup_one`] awaits it when one is set.
/// A palace in [`FAIL_AFTER_MERGE`] then fails the pass, once.
#[cfg(test)]
pub(super) mod merge_seam {
    use std::collections::{HashMap, HashSet};
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::{Arc, LazyLock, Mutex};

    /// What the hook returns: the pause the merging cycle awaits.
    pub(in crate::engine::dream) type Pause = Pin<Box<dyn Future<Output = ()> + Send>>;
    /// A hook, called once per persisted merge.
    pub(in crate::engine::dream) type Hook = Arc<dyn Fn() -> Pause + Send + Sync>;

    /// Hooks keyed by palace id, so parallel tests on other palaces are unaffected.
    pub(in crate::engine::dream) static HOOKS: LazyLock<Mutex<HashMap<String, Hook>>> =
        LazyLock::new(Default::default);

    /// Palaces whose next persisted merge ends the dedup pass with an error.
    pub(in crate::engine::dream) static FAIL_AFTER_MERGE: LazyLock<Mutex<HashSet<String>>> =
        LazyLock::new(Default::default);

    pub(super) async fn after_merge_persisted(palace: &str) -> anyhow::Result<()> {
        let hook = HOOKS.lock().expect("seam lock").get(palace).cloned();
        if let Some(hook) = hook {
            hook().await;
        }
        if FAIL_AFTER_MERGE.lock().expect("seam lock").remove(palace) {
            anyhow::bail!("#8246 test seam: injected failure after a persisted merge");
        }
        Ok(())
    }
}
