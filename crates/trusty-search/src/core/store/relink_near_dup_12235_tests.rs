//! Issue #12235 — the re-link sweep converges on f16 near-duplicate groups.
//!
//! Why: copies of one vector that differ by less than one f16 step (about
//! 1e-4 at embedding scale) are ties for the metric, so a group larger than
//! the 10-hit sweep width leaves members out of their own top-10. Before the
//! fix only an exact decoded match was a tie, so those members were re-linked
//! on every pass and the sweep never converged.
//! What: a seeded corpus, rebuilt from the #11891 grouped generator (commit
//! e0cc3697d0) with each copy jittered below one f16 step, must sweep clean.
//! A boundary pair pins the tolerance: copies one step away excuse a stranded
//! key, copies two steps away do not.
//! Test: this module. Run with `cargo test -p trusty-search --lib relink_near_dup_12235`.

use rand::rngs::StdRng;
use rand::seq::SliceRandom;
use rand::{Rng, SeedableRng};
use usearch::{Index, ScalarKind};

use super::clustered_vectors::clustered_points;
use super::relink_9450_tests::{damaged_index, BLOBS};
use super::usearch_relink::{find_stranded, relink_stranded};
use super::usearch_requant::new_rebuild_index;

/// One f16 step at magnitude `x`: 2^(exponent - 10), floored at subnormals.
fn f16_step(x: f32) -> f32 {
    let exponent = ((x.abs().to_bits() >> 23) & 0xff) as i32 - 127;
    2f32.powi(exponent.max(-14) - 10)
}

/// `x` rounded to the nearest f16 value.
fn to_f16(x: f32) -> f32 {
    let step = f16_step(x);
    (x / step).round() * step
}

/// The f16 step of `v`'s largest component: the store's resolution of `v`.
fn vector_step(v: &[f32]) -> f32 {
    f16_step(v.iter().fold(0f32, |m, x| m.max(x.abs())))
}

/// Distinct keys in the near-duplicate corpus.
const DISTINCT: usize = 2_000;

/// Near-duplicate groups; group `g` holds 12 to 51 copies, above the top-10.
const GROUPS: usize = 60;

/// Seed of the corpus; the pre-fix sweep leaves near-duplicates stranded.
const SEED: u64 = 12235;

/// An f16 index of [`DISTINCT`] clustered keys plus [`GROUPS`] near-duplicate
/// groups, added in a seeded shuffled order on one thread. Each copy is its
/// source plus per-component noise below half the source's f16 step, stored
/// as f16, so two copies differ by at most one step per component.
/// Returns the index, each key's vector, and the first near-duplicate key.
fn near_dup_index(seed: u64) -> (Index, Vec<Vec<f32>>, u64) {
    let pool = clustered_points(DISTINCT + GROUPS, BLOBS, seed);
    let mut vectors: Vec<Vec<f32>> = pool[..DISTINCT].to_vec();
    let mut rng = StdRng::seed_from_u64(seed ^ 0x12235);
    for (g, source) in pool[DISTINCT..].iter().enumerate() {
        let half = vector_step(source) / 2.0;
        for _ in 0..12 + (g * 7) % 40 {
            let copy = source
                .iter()
                .map(|&x| to_f16(x + rng.gen_range(-half..half)))
                .collect();
            vectors.push(copy);
        }
    }
    let n = vectors.len();
    let index = new_rebuild_index(BLOBS.dim, ScalarKind::F16, n, "near dup").expect("index");
    let mut order: Vec<usize> = (0..n).collect();
    order.shuffle(&mut rng);
    for &k in &order {
        index.add(k as u64, &vectors[k]).expect("add");
    }
    (index, vectors, DISTINCT as u64)
}

/// #12235: near-duplicate ties count as reachable, so one sweep settles the
/// corpus and a second relinks nothing. Pre-fix, `before` holds near-dup
/// keys, the `after` assertion fails with them still stranded, and every
/// further call re-links the same keys.
#[test]
fn f16_near_duplicate_groups_converge() {
    let (index, vectors, first_dup) = near_dup_index(SEED);
    let read = |i: usize, buf: &mut [f32]| {
        buf.copy_from_slice(&vectors[i]);
        Ok(Some(i as u64))
    };
    let n = vectors.len();
    let mut own = vec![0f32; BLOBS.dim];
    let mut other = vec![0f32; BLOBS.dim];
    let probe = (first_dup..n as u64)
        .find(|&key| {
            let hits = index.search(&vectors[key as usize], 10).expect("search");
            !hits.keys.contains(&key) && hits.keys.len() == 10
        })
        .expect("precondition: a near-duplicate group leaves a member out of its top-10");
    index.get(probe, &mut own).expect("get");
    let step = vector_step(&own);
    let hits = index.search(&vectors[probe as usize], 10).expect("search");
    for &hit in &hits.keys {
        index.get(hit, &mut other).expect("get");
        assert!(
            own != other && own.iter().zip(&other).all(|(a, b)| (a - b).abs() <= step),
            "precondition: hit {hit} of {probe} is a near, not exact, duplicate"
        );
    }

    let relinked = relink_stranded(&index, n, BLOBS.dim, 4, "f16", "test", &read)
        .expect("relink")
        .relinked;
    let after = find_stranded(&index, n, BLOBS.dim, 4, &read).expect("find");
    let dups = after.iter().filter(|&&(_, k)| k >= first_dup).count();
    eprintln!(
        "#12235: probe {probe}; first sweep re-linked {relinked}; {} left ({dups} near-dups)",
        after.len()
    );
    assert!(
        after.is_empty(),
        "{} keys still stranded ({dups} near-duplicates): {:?}",
        after.len(),
        &after[..after.len().min(10)]
    );
    let again = relink_stranded(&index, n, BLOBS.dim, 4, "f16", "test", &read)
        .expect("relink")
        .relinked;
    assert_eq!(
        again, 0,
        "a converged corpus re-links nothing on the next sweep"
    );
    assert_eq!(index.size(), n, "re-linking must not add or lose a key");
}

/// Copies of a churn-stranded key, each moved `steps` f16 steps on one
/// component; `None` when the copies do not saturate its top-10.
fn stranded_beside_copies(steps: f32) -> Option<bool> {
    const COPIES: usize = 12;
    let (index, mut vectors, mut keys) = damaged_index(8_000, 9450);
    let plain = |i: usize, buf: &mut [f32]| {
        buf.copy_from_slice(&vectors[keys[i] as usize]);
        Ok(Some(keys[i]))
    };
    let seed = find_stranded(&index, keys.len(), BLOBS.dim, 4, &plain).expect("find");
    let stranded = seed.first().expect("the churn must strand a key").1;
    let v = vectors[stranded as usize].clone();
    let step = vector_step(&v);
    index.reserve(index.size() + COPIES).expect("reserve");
    for c in 0..COPIES {
        let key = (8_000 + c) as u64;
        let mut copy = v.clone();
        let i = c % BLOBS.dim;
        copy[i] = to_f16(copy[i] + steps * step * if copy[i] < 0.0 { 1.0 } else { -1.0 });
        index.add(key, &copy).expect("add copy");
        while vectors.len() <= key as usize {
            vectors.push(Vec::new());
        }
        vectors[key as usize] = copy;
        keys.push(key);
    }
    let hits = index.search(&v, 10).expect("search");
    if hits.keys.contains(&stranded) || !hits.keys.iter().all(|&h| h >= 8_000) {
        return None;
    }
    let read = |i: usize, buf: &mut [f32]| {
        buf.copy_from_slice(&vectors[keys[i] as usize]);
        Ok(Some(keys[i]))
    };
    let found = find_stranded(&index, keys.len(), BLOBS.dim, 4, &read).expect("find");
    Some(found.iter().any(|&(_, k)| k == stranded))
}

/// #12235 fail-open guard: the tolerance is one f16 step. A stranded key
/// whose top-10 holds only copies two steps away is still reported (and so
/// re-linked); copies one step away excuse it as a tie.
#[test]
fn only_copies_within_one_f16_step_excuse_a_stranded_key() {
    assert_eq!(
        stranded_beside_copies(2.0),
        Some(true),
        "copies two f16 steps away are not near-duplicates: the key must be reported"
    );
    assert_eq!(
        stranded_beside_copies(1.0),
        Some(false),
        "copies one f16 step away saturate the top-10: the key is a tie"
    );
}
