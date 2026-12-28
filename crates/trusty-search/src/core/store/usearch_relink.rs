//! Reachability sweep after an HNSW rebuild (issue #9450).
//!
//! Why: an HNSW graph depends on insert order, and now and then a node ends up
//! with no in-link a search can follow: the key is in the graph but not even
//! its own vector finds it. Concurrent `add`s make this differ from run to run
//! (1 survivor in 6000, about once in 165 runs of
//! `survivors_self_recall_after_heavy_remove_churn`, more often under CPU
//! load). A single-threaded build is no safer in production: the rebuild
//! reads keys from the store's `HashMap`, whose per-process `RandomState`
//! makes the insert order differ per process, and a sequential 100K build in
//! the tests stranded a node too. `rebuild_threads` is 1 below 10K keys and
//! on small machines, so those builds are swept as well.
//! What: [`relink_stranded`] searches every key with its own vector and
//! re-links each key that is not among the top [`SWEEP_K`] hits. Adding such a
//! key again alone often changes nothing (#14095); [`repair_steps`] says what
//! else is re-inserted, and why. It repeats up to [`MAX_PASSES`] times, because a
//! `remove` can strand a neighbour. `add_parallel` runs it after every build;
//! `usearch_build_repair` runs the same steps on a live graph.
//! A key missing from its hits while one hit holds the identical stored
//! vector is a duplicate tie, not a strand (#11891); in an f16 store, a
//! vector within one f16 step of it counts as identical (#12235).
//! Test: `super::relink_9450_tests`, `super::relink_dup_11891_tests`,
//! `super::relink_near_dup_12235_tests`.

use std::sync::Mutex;
use std::time::Instant;

use anyhow::{anyhow, Result};
use usearch::{Index, ScalarKind};

use super::hnsw_tuning::search_count;
use super::usearch_requant::{no_fault, ReadItem, RebuildFault};

/// A key is reachable when its own vector returns it among this many hits,
/// or returns only keys holding the same stored vector (#11891, #12235).
const SWEEP_K: usize = 10;

/// Most sweep-and-repair rounds per build; a clean sweep ends the loop early.
pub(super) const MAX_PASSES: usize = 4;

/// One sweep's verdict: the graph-stranded `(item, key)` pairs, sorted, and
/// how many keys were reachable only through an identical-vector tie.
#[derive(Default)]
pub(super) struct Sweep {
    pub(super) stranded: Vec<(usize, u64)>,
    pub(super) duplicate_ties: usize,
}

/// Search every item `0..n` of `read` with its own vector on `threads`
/// threads; returns the `(item, key)` pairs the index did not return and
/// that are not duplicate ties (see [`ties_with_duplicate`]).
/// Test: `super::relink_dup_11891_tests::duplicate_ties_are_reachable_and_real_strands_still_relink`.
// #11891: production calls `sweep` directly; this view serves the tests.
#[cfg(test)]
pub(super) fn find_stranded(
    index: &Index,
    n: usize,
    dim: usize,
    threads: usize,
    read: &ReadItem<'_>,
) -> Result<Vec<(usize, u64)>> {
    Ok(sweep(index, n, dim, threads, read)?.stranded)
}

/// One f16 step (unit in the last place) at magnitude `x`: f16 keeps 10
/// mantissa bits, so a value in `[2^e, 2^(e+1))` is stored as a multiple of
/// `2^(e-10)`; below the f16 normal range (`2^-14`) the step is `2^-24`.
fn f16_step(x: f32) -> f32 {
    let exponent = ((x.abs().to_bits() >> 23) & 0xff) as i32 - 127;
    2f32.powi(exponent.max(-14) - 10)
}

/// True when stored vectors `a` and `b` are the same at the store's
/// precision: identical, or, in an f16 store, no component further apart
/// than one f16 step of the larger vector's largest component.
/// Why: f16 resolves a vector no finer than the step of its largest
/// component. Copies whose f32 sources differ by less than that step (about
/// 1e-4 at embedding scale) store up to one step apart, and the metric ranks
/// them as ties, so an exact-only match left such a group unconverged (#12235).
/// What: exact `==` for every other scalar kind; for `F16`, a per-component
/// bound of one step at `max(|a|, |b|)`. Two steps apart is not a tie.
/// Test: `super::relink_near_dup_12235_tests::only_copies_within_one_f16_step_excuse_a_stranded_key`,
/// `super::relink_near_dup_12235_tests::f16_near_duplicate_groups_converge`.
fn same_at_stored_precision(kind: ScalarKind, a: &[f32], b: &[f32]) -> bool {
    if a == b {
        return true;
    }
    // #12235: f16 near-duplicates (one step apart) are ties, not strands.
    if kind != ScalarKind::F16 || a.len() != b.len() {
        return false;
    }
    let largest = a.iter().chain(b).fold(0f32, |m, x| m.max(x.abs()));
    let step = f16_step(largest);
    a.iter().zip(b).all(|(x, y)| (x - y).abs() <= step)
}

/// True when all [`SWEEP_K`] `hits` hold the same stored vector as `key`, so
/// the top-k is saturated by duplicates and only tie order left `key` out.
/// Why: more than [`SWEEP_K`] identical vectors cannot all appear in one
/// top-[`SWEEP_K`] search, and re-inserting them never changes that (#11891).
/// A smaller group cannot fill the top-k: a distance-0 key outranks every
/// other, so a member absent beside its twins is unreachable, a real strand.
/// What: compares the decoded stored vectors of `key` and each hit with
/// [`same_at_stored_precision`] (#12235: within one f16 step in an f16 store).
/// Test: `super::relink_dup_11891_tests::duplicate_ties_are_reachable_and_real_strands_still_relink`,
/// `super::relink_dup_11891_tests::a_stranded_member_of_a_small_duplicate_group_is_relinked`,
/// `super::relink_near_dup_12235_tests::f16_near_duplicate_groups_converge`.
fn ties_with_duplicate(
    index: &Index,
    key: u64,
    hits: &[u64],
    own: &mut [f32],
    other: &mut [f32],
) -> Result<bool> {
    // #11891 critic round: a tie only when duplicates saturate the top-k.
    if hits.len() < SWEEP_K {
        return Ok(false);
    }
    let got = index
        .get(key, own)
        .map_err(|e| anyhow!("usearch read of key {key} failed: {e}"))?;
    if got == 0 {
        return Ok(false);
    }
    let kind = index.scalar_kind();
    for &hit in hits {
        let got = index
            .get(hit, other)
            .map_err(|e| anyhow!("usearch read of key {hit} failed: {e}"))?;
        if got == 0 || !same_at_stored_precision(kind, own, other) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// The top [`SWEEP_K`] keys for `vector`, as `UsearchStore::search` finds them.
/// #14095: a graph from `UsearchStore::new` has a beam of 64 at any size, and
/// a sweep at that beam flagged 6,917 keys of which production missed 1,106
/// (150K keys, dim 384, connectivity 16).
/// What: the graph's own beam first; if `key` is absent, the wider beam
/// production asks for at this size.
fn self_hits(index: &Index, key: u64, vector: &[f32]) -> Result<Vec<u64>> {
    let mut hits = Vec::new();
    for count in [SWEEP_K, search_count(SWEEP_K, index.size())] {
        if count > hits.len() {
            hits = index
                .search(vector, count)
                .map_err(|e| anyhow!("usearch self-search of key {key} failed: {e}"))?
                .keys;
            hits.truncate(SWEEP_K);
        }
        if hits.contains(&key) {
            break;
        }
    }
    Ok(hits)
}

/// [`find_stranded`] plus the duplicate-tie count.
pub(super) fn sweep(
    index: &Index,
    n: usize,
    dim: usize,
    threads: usize,
    read: &ReadItem<'_>,
) -> Result<Sweep> {
    let stranded: Mutex<Vec<(usize, u64)>> = Mutex::new(Vec::new());
    let ties = std::sync::atomic::AtomicUsize::new(0);
    let first_error: Mutex<Option<anyhow::Error>> = Mutex::new(None);
    let per_thread = n.div_ceil(threads.max(1)).max(1);
    std::thread::scope(|scope| {
        for start in (0..n).step_by(per_thread) {
            let end = start.saturating_add(per_thread).min(n);
            let (stranded, first_error, ties) = (&stranded, &first_error, &ties);
            scope.spawn(move || {
                let mut buffer = vec![0f32; dim];
                let (mut own, mut other) = (vec![0f32; dim], vec![0f32; dim]);
                let mut mine = Vec::new();
                for i in start..end {
                    let step = read(i, &mut buffer).and_then(|found| {
                        let Some(key) = found else { return Ok(()) };
                        let hits = self_hits(index, key, &buffer)?;
                        if hits.contains(&key) {
                            return Ok(());
                        }
                        // #11891: an identical-vector hit is a tie, not a strand.
                        if ties_with_duplicate(index, key, &hits, &mut own, &mut other)? {
                            ties.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        } else {
                            mine.push((i, key));
                        }
                        Ok(())
                    });
                    if let Err(e) = step {
                        let mut slot = first_error.lock().unwrap_or_else(|p| p.into_inner());
                        slot.get_or_insert(e);
                        return;
                    }
                }
                stranded
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .extend(mine);
            });
        }
    });
    if let Some(e) = first_error.into_inner().unwrap_or_else(|p| p.into_inner()) {
        return Err(e);
    }
    let mut found = stranded.into_inner().unwrap_or_else(|p| p.into_inner());
    found.sort_unstable();
    Ok(Sweep {
        stranded: found,
        duplicate_ties: ties.into_inner(),
    })
}

/// One step of a repair pass: keys to re-insert, and the insert beam to use
/// (`None` = the graph's own).
pub(super) type RepairStep = (Vec<u64>, Option<usize>);

/// How many query beams wide the insert search of the last step is.
const BRIDGE_BEAMS: usize = 4;

/// The re-insertions of repair pass `pass`, in order (#14095).
///
/// Why: a key misses its own query for one of three reasons, each seen on a
/// seeded corpus:
/// 1. every neighbour's link list is full, so none links back to it. A
///    re-inserted neighbour starts with a short list and takes the link. Only
///    full ones are re-inserted: that drops their out-links, which can strand
///    another key, and two keys then took turns;
/// 2. an insert searches wider than a query, so it links the key to nodes no
///    query of it reaches. The key is inserted with the beam of a query;
/// 3. the key lies between two regions, and its query settles in the one it
///    has no links from. The nearest hits of the query are re-inserted with a
///    beam wide enough to find the key, and link to it.
///
/// What: `1 << pass` nearest hits of each stranded key's own query, which are
/// reachable by construction, stranded ones left out. Step 1: those with a
/// full level-0 list. Step 2: the stranded keys. Step 3, on every second pass:
/// all those hits. It drops links too, so it is not the rule.
///
/// Limit: at or below `LARGE_INDEX_KEYS` a query has a beam of 64, and a key of
/// kind 3 can stay out of its reach whatever is re-inserted (about 1 key on
/// 1 in 10 seeded builds of 40-50K keys at dim 32; a beam of 128 finds it).
/// Test: `super::build_repair_14095_tests::every_key_finds_itself_after_a_full_build`,
/// `super::build_repair_14095_tests::small_builds_converge_on_every_seed`.
pub(super) fn repair_steps(
    index: &Index,
    stranded: Vec<u64>,
    pass: usize,
) -> Result<Vec<RepairStep>> {
    let skip: std::collections::HashSet<u64> = stranded.iter().copied().collect();
    let mut own = vec![0f32; index.dimensions()];
    let mut near = Vec::new();
    for &key in &stranded {
        let got = index
            .get(key, &mut own)
            .map_err(|e| anyhow!("usearch read of key {key} failed: {e}"))?;
        if got > 0 {
            let hits = self_hits(index, key, &own)?.into_iter();
            near.extend(hits.filter(|hit| !skip.contains(hit)).take(1 << pass));
        }
    }
    near.sort_unstable();
    near.dedup();
    let room = 2 * index.connectivity();
    let full = near
        .iter()
        .copied()
        .filter(|&hit| index.neighbors(hit, 0).count() >= room)
        .collect();
    let query_beam = search_count(SWEEP_K, index.size()).max(index.expansion_search());
    let mut steps = vec![(full, None), (stranded, Some(query_beam))];
    if pass % 2 == 1 {
        steps.push((near, Some(BRIDGE_BEAMS * query_beam)));
    }
    Ok(steps)
}

/// A removed vector could be neither re-inserted nor put back (#14095).
#[derive(Debug, thiserror::Error)]
#[error("usearch re-link lost the vector of key {key}: {reason} (#14095)")]
pub(super) struct VectorLost {
    pub(super) key: u64,
    reason: String,
}

/// Remove `key` and add its stored vector again; a no-op for an absent key.
///
/// Postcondition: `Ok` means the vector is in the graph. After a failed add
/// the vector is added once more: if that works the error is a plain one and
/// the vector is in the graph; if not it is [`VectorLost`]. `fault` runs
/// before each add.
/// Test: `super::build_repair_14095_tests::a_failed_reinsert_keeps_the_vector_and_the_repair_due`,
/// `super::build_repair_14095_tests::a_vector_that_cannot_be_put_back_is_unmapped_and_reported`.
pub(super) fn reinsert(
    index: &Index,
    key: u64,
    buffer: &mut [f32],
    fault: &RebuildFault,
) -> Result<()> {
    let got = index
        .get(key, buffer)
        .map_err(|e| anyhow!("usearch read of key {key} failed: {e}"))?;
    if got == 0 {
        return Ok(());
    }
    index
        .remove(key)
        .map_err(|e| anyhow!("usearch re-link remove of key {key} failed: {e}"))?;
    let add = || -> Result<()> {
        fault(index.size())?;
        index.add(key, buffer).map_err(|e| anyhow!("{e}"))
    };
    let Err(failed) = add() else { return Ok(()) };
    match add() {
        Ok(()) => Err(anyhow!(
            "usearch re-link add of key {key} failed, vector put back: {failed:#}"
        )),
        Err(again) => Err(VectorLost {
            key,
            reason: format!("{failed:#}; {again:#}"),
        }
        .into()),
    }
}

/// [`reinsert`] every key of `keys` with insert beam `beam`, stopping at the
/// first error.
/// Precondition: the caller has the graph to itself, because the insert beam
/// is a setting of the whole graph; it is put back before returning.
pub(super) fn reinsert_all(
    index: &Index,
    keys: &[u64],
    beam: Option<usize>,
    fault: &RebuildFault,
) -> Result<()> {
    let own_beam = index.expansion_add();
    index.change_expansion_add(beam.unwrap_or(own_beam));
    let mut buffer = vec![0f32; index.dimensions()];
    let done = keys
        .iter()
        .try_for_each(|&key| reinsert(index, key, &mut buffer, fault));
    index.change_expansion_add(own_beam);
    done
}

/// What one [`relink_stranded`] call saw, for its log line.
#[derive(Default)]
pub(super) struct Outcome {
    /// Graph-stranded keys found by each sweep, in order; the last entry is
    /// the final sweep (0 when the loop converged).
    pub(super) passes: Vec<usize>,
    /// Duplicate ties seen by the first sweep.
    pub(super) duplicate_ties: usize,
    pub(super) relinked: usize,
}

impl Outcome {
    /// Keys the final sweep still found stranded.
    pub(super) fn left(&self) -> usize {
        self.passes.last().copied().unwrap_or(0)
    }
}

/// Make every key of `read` reachable by its own vector; returns how many
/// re-insertions of stranded keys that took and how many keys are left.
///
/// Why: see the module doc. Postcondition: on `Ok`, the last step was a full
/// sweep and its strand count is logged and in [`Outcome::left`]; a key still
/// stranded after [`MAX_PASSES`] is reported, not an error.
/// What: per pass, [`sweep`] on `threads` threads, then the [`repair_steps`]
/// on this thread. The index must be quiescent.
/// Test: `super::relink_9450_tests::the_sweep_relinks_forced_strandings`.
pub(super) fn relink_stranded(
    index: &Index,
    n: usize,
    dim: usize,
    threads: usize,
    label: &str,
    path: &str,
    read: &ReadItem<'_>,
) -> Result<Outcome> {
    let started = Instant::now();
    let mut out = Outcome::default();
    for pass in 0..=MAX_PASSES {
        let found = sweep(index, n, dim, threads, read)?;
        if pass == 0 {
            out.duplicate_ties = found.duplicate_ties;
        }
        out.passes.push(found.stranded.len());
        if found.stranded.is_empty() || pass == MAX_PASSES {
            break;
        }
        let stranded: Vec<u64> = found.stranded.into_iter().map(|(_, key)| key).collect();
        out.relinked += stranded.len();
        for (keys, beam) in repair_steps(index, stranded, pass)? {
            reinsert_all(index, &keys, beam, &no_fault())?;
        }
    }
    finish(&out, label, path, started);
    Ok(out)
}

/// Log the sweep's outcome (silent when nothing was stranded or tied) and
/// pass the re-link count through. `path` is the index's snapshot file, so a
/// line names the index it concerns. The cap warning also carries `left` and
/// the per-pass counts `passes` (#11891).
/// Test: `super::relink_warn_11891_tests::the_relink_warnings_name_the_index_path`,
/// `super::relink_warn_11891_tests::the_relinked_warning_names_the_index_path`,
/// `super::relink_warn_11891_tests::the_still_stranded_warning_names_the_index_path`.
pub(super) fn finish(out: &Outcome, label: &str, path: &str, started: Instant) -> usize {
    let (relinked, left) = (out.relinked, out.left());
    let graph_stranded = out.passes.first().copied().unwrap_or(0);
    // #11891: per-pass, duplicate-tie and graph-strand counts, the live data
    // that tells a removal cascade (H1) or f16 tie collapse (H3) apart.
    if graph_stranded > 0 || out.duplicate_ties > 0 {
        tracing::info!(
            path = %path,
            passes = ?out.passes,
            duplicate_ties = out.duplicate_ties,
            graph_stranded,
            left,
            "usearch: re-link sweep at {label} (#11891)"
        );
    }
    // #11891: `path` names the index; `label` alone (`f16`) named none.
    // `left` and `passes` say how far the capped loop got.
    if left > 0 {
        tracing::warn!(
            path = %path,
            left,
            passes = ?out.passes,
            "usearch: {left} vectors still stranded after {MAX_PASSES} re-link passes at {label} (#9450)"
        );
    }
    if relinked > 0 {
        tracing::warn!(
            path = %path,
            "usearch: re-linked {relinked} stranded vectors after rebuild at {label} \
             in {} ms (#9450)",
            started.elapsed().as_millis()
        );
    }
    relinked
}
