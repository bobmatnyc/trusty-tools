//! Issue #11891 — the re-link sweep tells duplicate ties from real strands.
//!
//! Why: with more identical vectors than the sweep's 10-hit search width, a
//! self-search cannot return every duplicate, so the pre-fix sweep reported
//! the extras stranded on every pass and never converged (hypothesis H2).
//! What: the seeded #9450 churn strands some distinct survivors; 25 identical
//! vectors are then added. After `relink_stranded`, no key may read as
//! stranded, and each distinct strand must find itself again. A grouped corpus
//! (duplicate groups of 2 to 59 copies, churned) leaves strands that re-adding
//! never reconnects; the loop must stop at that plateau.
//! Test: this module. Run with `cargo test -p trusty-search --lib relink_dup_11891`.

use rand::rngs::StdRng;
use rand::seq::SliceRandom;
use rand::SeedableRng;
use usearch::{Index, ScalarKind};

use super::clustered_vectors::clustered_points;
use super::relink_9450_tests::{churn, damaged_index, BLOBS, REPLACEMENTS};
use super::relink_warn_11891_tests::{capture_logs, line_with};
use super::usearch_relink::{find_stranded, relink_stranded};
use super::usearch_requant::new_rebuild_index;

/// Keys in the churned base index: enough for the seeded churn to strand.
const BASE: usize = 8_000;

/// Identical vectors added after the churn, more than the 10-hit sweep width.
const DUPLICATES: usize = 25;

/// #11891: duplicate ties count as reachable; a real strand is still re-linked.
/// Pre-fix, the `after` assertion fails with the duplicates still reported.
#[test]
fn duplicate_ties_are_reachable_and_real_strands_still_relink() {
    let (index, mut vectors, mut keys) = damaged_index(BASE, 9450);
    index
        .reserve(index.size() + DUPLICATES)
        .expect("reserve for the duplicates");
    let dup = vec![0.5f32; BLOBS.dim];
    for k in 0..DUPLICATES {
        let key = (BASE + k) as u64;
        index.add(key, &dup).expect("add duplicate");
        while vectors.len() <= key as usize {
            vectors.push(Vec::new());
        }
        vectors[key as usize] = dup.clone();
        keys.push(key);
    }
    let is_dup = |key: u64| key >= BASE as u64;
    let read = |i: usize, buf: &mut [f32]| {
        buf.copy_from_slice(&vectors[keys[i] as usize]);
        Ok(Some(keys[i]))
    };
    let n = keys.len();

    let before = find_stranded(&index, n, BLOBS.dim, 4, &read).expect("find");
    let real: Vec<u64> = before
        .iter()
        .map(|&(_, k)| k)
        .filter(|&k| !is_dup(k))
        .collect();
    eprintln!(
        "#11891: before the sweep {} stranded ({} distinct, {} duplicates)",
        before.len(),
        real.len(),
        before.len() - real.len()
    );
    assert!(
        !real.is_empty(),
        "the churn must strand at least one distinct vector"
    );

    let relinked =
        relink_stranded(&index, n, BLOBS.dim, 4, "dup test", "test", &read).expect("relink");
    let after = find_stranded(&index, n, BLOBS.dim, 4, &read).expect("find");
    let dups_after = after.iter().filter(|&&(_, k)| is_dup(k)).count();
    assert!(
        after.is_empty(),
        "{} keys still stranded after {relinked} re-links ({dups_after} duplicates): {:?}",
        after.len(),
        &after[..after.len().min(10)]
    );
    for key in real {
        let hits = index
            .search(&vectors[key as usize], 10)
            .expect("self-search");
        assert!(
            hits.keys.contains(&key),
            "distinct strand {key} must find itself after the sweep"
        );
    }
    assert_eq!(index.size(), n, "re-linking must not add or lose a key");
}

/// Twins added for a stranded key: a group of 3, too few to fill the top-10.
const TWINS: usize = 2;

/// #11891 critic round: a stranded member of a small duplicate group is still
/// a strand. Its twins are linked and found by its vector, but they cannot
/// fill the top-10, so the key is unreachable and must be re-linked. Under the
/// first tie rule (any identical hit) `before` missed it.
#[test]
fn a_stranded_member_of_a_small_duplicate_group_is_relinked() {
    let (index, mut vectors, mut keys) = damaged_index(BASE, 9450);
    let plain = |i: usize, buf: &mut [f32]| {
        buf.copy_from_slice(&vectors[keys[i] as usize]);
        Ok(Some(keys[i]))
    };
    let seed = find_stranded(&index, keys.len(), BLOBS.dim, 4, &plain).expect("find");
    let stranded = seed.first().expect("the churn must strand a key").1;
    let v = vectors[stranded as usize].clone();
    index.reserve(index.size() + TWINS).expect("reserve");
    for t in 0..TWINS {
        let twin = (BASE + t) as u64;
        index.add(twin, &v).expect("add twin");
        while vectors.len() <= twin as usize {
            vectors.push(Vec::new());
        }
        vectors[twin as usize] = v.clone();
        keys.push(twin);
    }
    let hits = index.search(&v, 10).expect("self-search");
    assert!(
        !hits.keys.contains(&stranded) && hits.keys.contains(&(BASE as u64)),
        "precondition: the twins are found and {stranded} is not: {:?}",
        hits.keys
    );
    let read = |i: usize, buf: &mut [f32]| {
        buf.copy_from_slice(&vectors[keys[i] as usize]);
        Ok(Some(keys[i]))
    };
    let n = keys.len();

    let before = find_stranded(&index, n, BLOBS.dim, 4, &read).expect("find");
    assert!(
        before.iter().any(|&(_, k)| k == stranded),
        "key {stranded} has only {TWINS} twins, so it is a strand, not a tie: {before:?}"
    );
    relink_stranded(&index, n, BLOBS.dim, 4, "dup group test", "test", &read).expect("relink");
    let hits = index.search(&v, 10).expect("self-search");
    assert!(
        hits.keys.contains(&stranded),
        "key {stranded} must find itself after the sweep: {:?}",
        hits.keys
    );
}

/// Distinct keys in the grouped corpus; the churn runs over these only.
const GROUPED_BASE: usize = 8_000;

/// Duplicate groups of 2 to 9 copies, which cannot fill a top-10.
const SMALL_GROUPS: usize = 300;

/// Duplicate groups of 10 to 59 copies, which saturate a top-10.
const BIG_GROUPS: usize = 300;

/// Size of duplicate group `g`: groups below [`SMALL_GROUPS`] hold 2 to 9
/// copies, the rest 10 to 59.
fn group_size(g: usize) -> usize {
    if g < SMALL_GROUPS {
        2 + g % 8
    } else {
        10 + (g * 7) % 50
    }
}

/// A churned f16 index of [`GROUPED_BASE`] distinct keys plus small and
/// saturated duplicate groups, all fixed by `seed`. Every key is added in a
/// seeded shuffled order on one thread, then keys `0..GROUPED_BASE` are
/// churned. Returns the index, each key's vector, the live keys, and each
/// key's group size (1 for a distinct key).
fn grouped_index(seed: u64) -> (Index, Vec<Vec<f32>>, Vec<u64>, Vec<usize>) {
    let base = GROUPED_BASE;
    let pool = clustered_points(base * (2 + REPLACEMENTS * 2), BLOBS, seed);
    let mut vectors: Vec<Vec<f32>> = pool[..base].to_vec();
    let mut group_of = vec![1usize; base];
    for g in 0..SMALL_GROUPS + BIG_GROUPS {
        let size = group_size(g);
        let v = &pool[pool.len() - 1 - g];
        vectors.extend(std::iter::repeat_n(v.clone(), size));
        group_of.extend(std::iter::repeat_n(size, size));
    }
    let n = vectors.len();
    let index = new_rebuild_index(BLOBS.dim, ScalarKind::F16, n, "grouped").expect("index");
    let mut order: Vec<usize> = (0..n).collect();
    order.shuffle(&mut StdRng::seed_from_u64(seed ^ 0x11891));
    for &k in &order {
        index.add(k as u64, &vectors[k]).expect("add");
    }
    let (mut live, _) = churn(&index, &mut vectors, &pool[base..], base, seed);
    live.extend(base as u64..n as u64);
    (index, vectors, live, group_of)
}

/// Seed whose grouped corpus leaves a core of strands that re-adding never
/// reconnects: the pre-fix loop logged `passes=[27, 9, 9, 9, 9]`.
const PLATEAU_SEED: u64 = 1;

/// The `passes=[..]` list of the re-link sweep line in `logged`.
fn logged_passes(logged: &str) -> Vec<usize> {
    let line = line_with(logged, "re-link sweep at");
    let (_, rest) = line
        .split_once("passes=[")
        .unwrap_or_else(|| panic!("no passes field: {line}"));
    let (list, _) = rest.split_once(']').expect("closing bracket");
    list.split(", ")
        .map(|p| p.parse().expect("pass count"))
        .collect()
}

/// #11891: when a pass leaves no fewer strands than the one before, the loop
/// stops instead of re-adding the same keys, and one warning names the index
/// and the count left. Pre-fix the loop ran all passes (`[27, 9, 9, 9, 9]`)
/// and only the "still stranded after 4 passes" warning fired.
/// It also checks the small-group hypothesis, which did not reproduce: the
/// leftovers include a whole group of 3, but no leftover has an identical
/// twin among its top-10 hits, so a small-group tie rule would excuse none.
/// One test, because two tests first reaching the new warning at once from
/// threads with different subscribers can lose the captured event.
#[test]
fn the_relink_loop_stops_at_a_plateau() {
    let (index, vectors, keys, group_of) = grouped_index(PLATEAU_SEED);
    let read = |i: usize, buf: &mut [f32]| {
        buf.copy_from_slice(&vectors[keys[i] as usize]);
        Ok(Some(keys[i]))
    };
    let n = keys.len();
    let path = "/idx/plateau/hnsw.usearch";
    let logged = capture_logs(tracing::Level::INFO, || {
        relink_stranded(&index, n, BLOBS.dim, 4, "f16", path, &read).expect("relink");
    });
    let passes = logged_passes(&logged);
    let (&left, earlier) = passes.split_last().expect("at least one sweep");
    assert!(
        left > 0 && earlier.last().is_some_and(|&b| left >= b),
        "precondition: the last sweep must find no fewer strands: {passes:?}"
    );
    assert!(
        earlier.windows(2).all(|w| w[1] < w[0]),
        "every re-link pass before the plateau must reduce the count: {passes:?}"
    );
    let warning = line_with(&logged, "stopped at a plateau");
    assert!(
        warning.contains(&format!("path={path}")) && warning.contains(&format!("left={left}")),
        "{warning}"
    );
    assert!(
        !logged.contains("still stranded after"),
        "a plateau must warn once, not also as unconverged:\n{logged}"
    );

    let after = find_stranded(&index, n, BLOBS.dim, 4, &read).expect("find");
    let small = after
        .iter()
        .filter(|&&(_, k)| (2..10).contains(&group_of[k as usize]))
        .count();
    eprintln!(
        "#11891: passes {passes:?}; {} left, {small} in small duplicate groups",
        after.len()
    );
    for &(_, key) in &after {
        let hits = index
            .search(&vectors[key as usize], 10)
            .expect("self-search");
        let twin = hits
            .keys
            .iter()
            .find(|&&h| h != key && vectors[h as usize] == vectors[key as usize]);
        assert!(
            twin.is_none(),
            "stranded key {key} (group of {}) has twin {twin:?} in its top-10",
            group_of[key as usize]
        );
    }
}
