//! Exact vector search for an index small enough to scan (#14345).
//!
//! Why: an HNSW walk can miss a stored vector its graph no longer reaches (a
//! churned node, or one crowded out by near-copies), and below
//! [`super::hnsw_tuning::LARGE_INDEX_KEYS`] the graph runs on usearch's
//! defaults (beam 64, degree 16) with no wider beam to fall back on. The misses
//! reported in #14345 held at `top_k` 300 on indexes of 1.5K and 9.5K chunks.
//! What: at or below [`EXACT_SEARCH_MAX_KEYS`] keys both vector searches
//! compare the query with every stored vector. The unfiltered search runs
//! usearch's own exact scan, which measures with the index's metric and stored
//! precision, so its scores equal the graph search's for the same pair. The
//! path-filtered search scores the admitted keys here with the same cosine
//! metric on the stored (decoded) vectors. Above the limit both walk the graph
//! exactly as before.
//! Test: `super::exact_small_14345_tests`.

use std::cmp::Ordering;
use std::collections::HashMap;

use anyhow::{anyhow, Result};
use usearch::ffi::Matches;
use usearch::Index;

use super::types::VectorHit;

/// Why: the limit is the key count the tuning table already treats as small:
/// at or below it the graph keeps usearch's default beam and degree, the
/// configuration #14345 was measured on, so no index sits between "scanned"
/// and "tuned". Cost estimate at the limit with the default embedder (dim 384,
/// f16): 50K x 384 = 19.2M multiply-adds per query, a few milliseconds on one
/// core with SIMD; memory is the result buffer only (the vectors are already
/// resident or mapped). The measured latency at the limit is owed in the PR.
/// What: the largest live key count that is searched exactly.
/// Test: `super::exact_small_14345_tests::exact_search_stops_above_the_limit`.
pub(super) const EXACT_SEARCH_MAX_KEYS: usize = super::hnsw_tuning::LARGE_INDEX_KEYS;

/// #14345 critic round: the most tombstones the unfiltered exact scan gives
/// spare slots to; its sorted result buffer costs more per slot. One tenth of
/// the limit, the compaction threshold there. Above it the graph path serves.
pub(super) const EXACT_SEARCH_MAX_TOMBSTONES: usize = EXACT_SEARCH_MAX_KEYS / 10;

/// True when an index of `live_keys` keys is searched by exact comparison.
/// Test: `super::exact_small_14345_tests::exact_search_stops_above_the_limit`.
pub(super) fn is_exact(live_keys: usize) -> bool {
    live_keys <= EXACT_SEARCH_MAX_KEYS
}

/// Why: the unfiltered search must find every true nearest neighbour on a
/// small index, with scores on the graph search's scale (#14345).
/// What: usearch's brute-force scan for `top_k + unmapped` matches. A
/// tombstoned key stays in the graph but has no chunk id; each one gets a spare
/// slot so it cannot push a live key out. The caller maps keys to ids, skips
/// unmapped ones and truncates to `top_k`, as it does for the graph search.
/// Test: `super::exact_small_14345_tests::a_small_index_returns_a_key_its_graph_cannot_reach`,
/// `super::exact_small_14345_tests::exact_scores_match_the_graph_scores`.
pub(super) fn exact_matches(
    index: &Index,
    query: &[f32],
    top_k: usize,
    unmapped: usize,
) -> Result<Matches> {
    index
        .exact_search(query, top_k.saturating_add(unmapped))
        .map_err(|e| anyhow!("usearch exact search failed: {e}"))
}

/// Why: the path-filtered search must also be exact on a small index, and
/// usearch exposes no filtered exact scan; asking its unfiltered scan for
/// enough matches to cover every excluded key costs quadratic time in its
/// sorted result buffer when the filter admits few keys (#14345).
/// What: scores every mapped key `admit` accepts by cosine similarity against
/// its stored vector, then returns the best `top_k`, highest score first, ties
/// broken by key. A mapped key absent from the graph is skipped, as the graph
/// search cannot return it either. A failed vector read is an error.
/// Test: `super::exact_small_14345_tests::a_filtered_small_index_returns_a_key_its_graph_cannot_reach`,
/// `super::exact_small_14345_tests::filtered_exact_scores_track_the_unfiltered_scores`.
pub(super) fn exact_filtered_hits(
    index: &Index,
    key_to_id: &HashMap<u64, String>,
    query: &[f32],
    top_k: usize,
    admit: impl Fn(&str) -> bool,
) -> Result<Vec<VectorHit>> {
    let query_norm = norm(query);
    let mut stored = vec![0f32; query.len()];
    let mut scored: Vec<(f32, u64)> = Vec::new();
    for (&key, id) in key_to_id {
        if !admit(id.as_str()) {
            continue;
        }
        let found = index
            .get(key, &mut stored)
            .map_err(|e| anyhow!("usearch read of key {key} failed: {e}"))?;
        if found == 0 {
            continue;
        }
        scored.push((cosine(query, query_norm, &stored), key));
    }
    let by_rank =
        |a: &(f32, u64), b: &(f32, u64)| -> Ordering { b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)) };
    if scored.len() > top_k {
        scored.select_nth_unstable_by(top_k, by_rank);
        scored.truncate(top_k);
    }
    scored.sort_unstable_by(by_rank);
    Ok(scored
        .into_iter()
        .filter_map(|(score, key)| {
            key_to_id.get(&key).map(|id| VectorHit {
                chunk_id: id.clone(),
                score,
            })
        })
        .collect())
}

/// Euclidean norm of `v`.
fn norm(v: &[f32]) -> f32 {
    v.iter().map(|x| x * x).sum::<f32>().sqrt()
}

/// Cosine similarity, `1 - distance` under usearch's `Cos` metric: two zero
/// vectors are identical (1), one zero vector is orthogonal to anything (0).
fn cosine(query: &[f32], query_norm: f32, stored: &[f32]) -> f32 {
    let stored_norm = norm(stored);
    if query_norm == 0.0 && stored_norm == 0.0 {
        return 1.0;
    }
    if query_norm == 0.0 || stored_norm == 0.0 {
        return 0.0;
    }
    let dot: f32 = query.iter().zip(stored).map(|(a, b)| a * b).sum();
    dot / (query_norm * stored_norm)
}
