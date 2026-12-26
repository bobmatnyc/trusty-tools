//! A palace whose nearest drawers are never the answer, for the exact lookup
//! tests of the recall surfaces (#14232).
//!
//! What: [`seed`] writes 80 distractors closer to a question than the drawer a
//! test adds with [`far`], so the vector search alone cannot reach it.
//! Test: used by `recall_exact_surfaces_14232.rs` and
//! `recall_exact_reports_14232.rs`.
#![allow(dead_code)] // each binary uses a different subset

use std::sync::Arc;

use trusty_memory::AppState;
use trusty_memory::engine::palace::PalaceId;
use trusty_memory::engine::retrieval::{PalaceHandle, shared_embedder};
use trusty_memory::engine::store::VectorStore;
use uuid::Uuid;

use super::recall_support::remember;

/// Drawers closer to the question than any drawer added with [`far`].
pub const DISTRACTORS: usize = 80;

pub fn handle(state: &AppState, palace: &str) -> Arc<PalaceHandle> {
    state
        .registry
        .open_palace(&state.data_root, &PalaceId::new(palace))
        .expect("open palace")
}

/// Fill `palace` with distractors for `query` and turn exact lookup on.
pub async fn seed(state: &AppState, palace: &str, query: &str) {
    for n in 0..DISTRACTORS {
        let text = format!("garden and weather note, plot {} of the season", word(n));
        let id = remember(state, palace, &text, &[], None).await;
        pin(state, palace, id, query, n, 0.85 - n as f32 * 0.002).await;
    }
    handle(state, palace).set_exact_lookup(true);
}

/// Write a drawer that the vector search does not reach.
pub async fn far(state: &AppState, palace: &str, query: &str, text: &str, tags: &[&str]) -> Uuid {
    let id = remember(state, palace, text, tags, None).await;
    pin(state, palace, id, query, 500, 0.05).await;
    id
}

/// Give drawer `id` a vector at `cosine` to `query`.
pub async fn pin(state: &AppState, palace: &str, id: Uuid, query: &str, seed: usize, cosine: f32) {
    let embedder = shared_embedder().await.expect("embedder");
    let vectors = embedder.embed_batch(&[query.to_string()]).await;
    let query = vectors.expect("embed").remove(0);
    handle(state, palace)
        .vector_store
        .upsert(id, at_cosine(&query, seed, cosine))
        .await
        .expect("pin vector");
}

/// A distinct word without digits, so no distractor holds a number.
fn word(n: usize) -> String {
    let letter = |i: usize| char::from(b'a' + (i % 26) as u8);
    format!("{}{}lot", letter(n / 26), letter(n))
}

fn unit(v: Vec<f32>) -> Vec<f32> {
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    v.into_iter().map(|x| x / norm).collect()
}

/// A vector whose cosine with `query` is `cosine` (Gram-Schmidt on a
/// per-drawer seed, as in `recall_short_id_tokens.rs`).
fn at_cosine(query: &[f32], seed: usize, cosine: f32) -> Vec<f32> {
    let q = unit(query.to_vec());
    let raw: Vec<f32> = (0..q.len())
        .map(|j| ((seed * 31 + j * 7) % 13) as f32 - 6.0)
        .collect();
    let dot: f32 = raw.iter().zip(&q).map(|(a, b)| a * b).sum();
    let ortho = unit(raw.iter().zip(&q).map(|(r, qi)| r - dot * qi).collect());
    let sine = (1.0 - cosine * cosine).sqrt();
    let mixed = q.iter().zip(&ortho).map(|(a, b)| cosine * a + sine * b);
    mixed.collect()
}
