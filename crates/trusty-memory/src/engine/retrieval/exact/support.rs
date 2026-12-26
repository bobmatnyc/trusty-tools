//! A test palace whose nearest drawers are never the answer (#14232).
//!
//! What: [`Bed`] holds 80 drawers closer to one question than anything a test
//! adds, so the vector search alone cannot reach the drawer under test.
//! Test: used by `recall_tests`, `scope_tests`, `failure_tests`.

use std::sync::Arc;

use tempfile::TempDir;
use uuid::Uuid;

use super::lookup::Budgets;
use super::recall::{CheckedRecall, RecallRequest, recall_request};
use crate::engine::palace::Drawer;
use crate::engine::retrieval::embedder::shared_embedder;
use crate::engine::retrieval::handle::PalaceHandle;
use crate::engine::retrieval::layers::expand_query;
use crate::engine::retrieval::tests::{init_embedder, make_handle};
use crate::engine::store::vector::VectorStore;

/// Drawers closer to the question than any drawer a test adds.
pub(super) const DISTRACTORS: usize = 80;
/// Similarity of a drawer under test.
pub(super) const FAR: f32 = 0.05;

pub(super) struct Bed {
    pub(super) handle: PalaceHandle,
    pub(super) query: String,
    pub(super) vector: Vec<f32>,
    seed: u64,
    _dir: TempDir,
}

impl Bed {
    /// A palace of distractors for `query`, with exact lookup on.
    pub(super) async fn new(query: &str) -> Self {
        let mut bed = Self::empty(query).await;
        for n in 0..DISTRACTORS {
            let near = 0.85 - n as f32 * 0.002;
            bed.add("a note about the garden and the weather", near)
                .await;
        }
        bed
    }

    pub(super) async fn empty(query: &str) -> Self {
        init_embedder();
        let dir = tempfile::tempdir().expect("tempdir");
        let handle = make_handle(dir.path());
        handle.set_exact_lookup(true);
        let embedder = shared_embedder().await.expect("embedder");
        let vectors = embedder.embed_batch(&[expand_query(query)]).await;
        let vector = vectors.expect("embed").remove(0);
        Self {
            handle,
            query: query.to_string(),
            vector: unit(vector),
            seed: 1,
            _dir: dir,
        }
    }

    pub(super) async fn add(&mut self, text: &str, cosine: f32) -> Uuid {
        self.add_drawer(Drawer::new(Uuid::nil(), text), cosine)
            .await
    }

    /// Store `drawer` with a vector at `cosine` to the question.
    pub(super) async fn add_drawer(&mut self, drawer: Drawer, cosine: f32) -> Uuid {
        self.seed += 1;
        let vector = at_cosine(&self.vector, self.seed, cosine);
        let id = drawer.id;
        let stored = self.handle.vector_store.upsert(id, vector).await;
        stored.expect("upsert");
        self.handle.add_drawer(drawer);
        id
    }

    pub(super) fn request(&self) -> RecallRequest {
        RecallRequest::new(self.query.clone(), 10)
    }

    /// Recall the question with the default limits.
    pub(super) async fn ask(&self) -> CheckedRecall {
        self.run(&self.request(), Budgets::default()).await
    }

    pub(super) async fn run(&self, request: &RecallRequest, budgets: Budgets) -> CheckedRecall {
        let embedder = shared_embedder().await.expect("embedder");
        recall_request(&self.handle, embedder.as_ref(), request, budgets)
            .await
            .expect("recall")
    }

    /// The same recall with exact lookup off.
    pub(super) async fn ask_vector_only(&self) -> CheckedRecall {
        let mut request = self.request();
        request.exact = Some(false);
        self.run(&request, Budgets::default()).await
    }

    pub(super) fn shared(self) -> (Arc<PalaceHandle>, TempDir) {
        (Arc::new(self.handle), self._dir)
    }
}

pub(super) fn ids(recall: &CheckedRecall) -> Vec<Uuid> {
    recall.hits.iter().map(|h| h.result.drawer.id).collect()
}

/// `(found, shown, superseded, plain)` of the only literal, and the note.
pub(super) fn counts(recall: &CheckedRecall) -> (Option<usize>, usize, Option<usize>, &str) {
    let report = recall.text_search.as_ref().expect("a report");
    let [one] = report.exact.as_slice() else {
        panic!("one literal expected: {report:?}");
    };
    (one.found, one.shown, one.superseded, &report.note)
}

fn unit(v: Vec<f32>) -> Vec<f32> {
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    v.into_iter().map(|x| x / norm).collect()
}

/// A unit vector whose cosine with the unit vector `q` is `cosine`.
///
/// What: a pseudo-random vector from `seed` loses its part along `q`
/// (Gram-Schmidt) and is mixed back with `q` at the chosen angle.
fn at_cosine(q: &[f32], seed: u64, cosine: f32) -> Vec<f32> {
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    let raw: Vec<f32> = q
        .iter()
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % 2_001) as f32 / 1_000.0 - 1.0
        })
        .collect();
    let dot: f32 = raw.iter().zip(q).map(|(a, b)| a * b).sum();
    let ortho = unit(raw.iter().zip(q).map(|(r, qi)| r - dot * qi).collect());
    let sine = (1.0 - cosine * cosine).sqrt();
    let mixed = q.iter().zip(&ortho).map(|(a, b)| cosine * a + sine * b);
    mixed.collect()
}
