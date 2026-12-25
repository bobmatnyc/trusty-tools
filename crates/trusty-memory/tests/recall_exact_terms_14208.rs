//! Recall must return a memory that holds the exact term asked for (#14208).
//!
//! Why: a live `memory_recall` of a bare issue number missed a memory that
//! contains it. The vector lane picks the candidates, and the boosts only
//! re-rank those, so a term the embedding cannot place is never seen.
//! What: a [`DRAWERS`]-drawer palace of public changelog text, with the size
//! and drawer lengths of a real one, the real embedding model, the real
//! `memory_recall`, and the text lane on, so a fix in any lane can pass. The
//! lane is off by default; a fix that needs it must also show that the default
//! setup finds these terms.
//! Each query is a term exactly one drawer holds, chosen by seed before any
//! recall. Identifiers, issue numbers and late mentions are separate tests.
//! A failure lists, per miss, the drawer's rank in the raw vector search
//! against the 60 candidates recall takes.
//!
//! These tests FAIL on the code they were written against; that is the bug.
//! They need the all-MiniLM-L6-v2 model (`FASTEMBED_CACHE_DIR`), and are not
//! `#[ignore]`d so the failure stays visible.
//! Test: this file.

#[path = "recall_lexical_support/corpus.rs"]
mod corpus;
#[path = "recall_lexical_support/palace.rs"]
mod palace;

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use corpus::{Corpus, Group};
use palace::CANDIDATES;
use tempfile::TempDir;
use trusty_memory::AppState;
use trusty_memory::engine::retrieval::{PalaceHandle, shared_embedder};
use trusty_memory::engine::store::VectorStore;
use uuid::Uuid;

/// Palace size: between the 5th and 6th largest live palaces on the machine
/// this was written on (1,760 and 1,443 drawers, counted 2026-12-24).
const DRAWERS: usize = 1_500;
const PER_GROUP: usize = 20;
const SEED: u64 = 14_208;

struct Fixture {
    rt: tokio::runtime::Runtime,
    corpus: Corpus,
    state: AppState,
    handle: Arc<PalaceHandle>,
    ids: HashMap<String, Uuid>,
    _tmp: TempDir,
}

/// One palace for every test: loading it embeds every drawer.
///
/// The text lane is on and complete, so a fix may use it. On the code this was
/// written against the lane only lifts hits the vector lane already returned.
fn fixture() -> &'static Fixture {
    static FIXTURE: OnceLock<Fixture> = OnceLock::new();
    FIXTURE.get_or_init(|| {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("runtime");
        let corpus = Corpus::build(DRAWERS, PER_GROUP, SEED).expect("corpus");
        let tmp = tempfile::tempdir().expect("tempdir");
        let (state, handle) = rt.block_on(async {
            let state = palace::state_at(tmp.path());
            let embedder = state.embedder().await.expect("the real embedding model");
            // Shown with a failure, not asserted: another model may be the fix.
            if let Some(m) = embedder.identity() {
                eprintln!("model {} {}", m.model, m.precision);
            }
            state.set_ready();
            let handle = palace::load_palace(&state, &corpus.docs)
                .await
                .expect("load the palace");
            // #14232: exact lookup is off by default.
            handle.set_exact_lookup(true);
            let state = palace::with_text_lane(state, &handle)
                .await
                .expect("index the palace's text");
            (state, handle)
        });
        assert_eq!(handle.drawers.read().len(), DRAWERS);
        let ids = palace::ids_by_key(&handle);
        Fixture {
            rt,
            corpus,
            state,
            handle,
            ids,
            _tmp: tmp,
        }
    })
}

/// 1-based rank of `id` in a vector search over the whole palace.
async fn vector_rank(f: &Fixture, query: &str, id: Uuid) -> Option<usize> {
    let embedder = shared_embedder().await.expect("embedder");
    let v = embedder
        .embed_batch(&[query.to_string()])
        .await
        .expect("embed the query")
        .remove(0);
    let hits = f
        .handle
        .vector_store
        .search(&v, DRAWERS)
        .await
        .expect("vector search");
    // The store reports the first eight id bytes only.
    hits.iter()
        .position(|h| h.drawer_id.as_bytes()[..8] == id.as_bytes()[..8])
        .map(|r| r + 1)
}

/// Every query of `group` must return its one holder, anywhere in the answer.
///
/// How the holder got there, at which rank and among how many hits is the
/// fix's choice.
fn assert_every_holder_is_recalled(group: Group) {
    let f = fixture();
    let queries: Vec<_> = f.corpus.queries_of(group).collect();
    assert!(!queries.is_empty());
    let mut missed = Vec::new();
    for q in &queries {
        let term = q.text.trim_start_matches('#');
        let text = f.corpus.text_of(&q.gold[0]).expect("gold drawer");
        assert!(text.contains(term), "the gold drawer must hold {term}");
        let gold = f.ids[&q.gold[0]];
        let hits =
            f.rt.block_on(palace::real_memory_recall(&f.state, &q.text))
                .expect("memory_recall");
        if !hits.iter().any(|(id, _)| *id == gold) {
            let rank = f.rt.block_on(vector_rank(f, &q.text, gold));
            let step = match rank {
                Some(r) if r <= CANDIDATES => "a candidate, ranked below the cut",
                _ => "never a candidate",
            };
            missed.push(format!("  {:?}: vector rank {rank:?}: {step}", q.text));
        }
    }
    assert!(
        missed.is_empty(),
        "memory_recall missed {} of {} {group:?} queries whose exact term one memory of \
         {DRAWERS} holds; {CANDIDATES} vector candidates are taken today:\n{}",
        missed.len(),
        queries.len(),
        missed.join("\n")
    );
}

/// Why (#14208): a caller who names a function or type expects the memory
/// that names it.
#[test]
fn recall_returns_the_memory_holding_an_exact_identifier() {
    assert_every_holder_is_recalled(Group::Identifier);
}

/// Why (#14208): a caller who asks for `#5290` expects the memory that cites it.
#[test]
fn recall_returns_the_memory_holding_an_issue_number() {
    assert_every_holder_is_recalled(Group::IssueNumber);
}

/// Why (#14208): the live miss was a number mentioned once in a long memory,
/// where the rest of the text sets the vector.
#[test]
fn recall_returns_a_long_memory_that_mentions_the_number_once() {
    assert_every_holder_is_recalled(Group::LateMention);
}
