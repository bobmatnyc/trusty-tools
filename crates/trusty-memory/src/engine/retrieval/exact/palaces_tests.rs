//! One answer over several palaces (#14232).

use std::sync::Arc;

use uuid::Uuid;

use super::lookup::{Budgets, Replaced};
use super::palaces::{CheckedPalaces, recall_all};
use super::recall::RecallRequest;
use super::report::{TextSearchReason, TextSearchState};
use super::support::{Bed, FAR};
use crate::engine::palace::Drawer;
use crate::engine::retrieval::embedder::shared_embedder;
use crate::engine::retrieval::handle::PalaceHandle;
use crate::engine::retrieval::l1::FIRST_MATCH_LAYER;
use crate::engine::retrieval::layers::recall_across_palaces_reporting;

async fn ask(handles: &[Arc<PalaceHandle>], request: &RecallRequest) -> CheckedPalaces {
    let embedder = shared_embedder().await.expect("embedder");
    let policy = Replaced::LeaveOut;
    recall_all(handles, &embedder, request, policy, Budgets::default()).await
}

/// How many of `layers` are query matches (#14699).
fn matches_in(layers: &[u8]) -> usize {
    layers.iter().filter(|l| **l >= FIRST_MATCH_LAYER).count()
}

/// How many of `layers` are the L0 identity row.
fn identity_rows(layers: &[u8]) -> usize {
    layers.iter().filter(|l| **l == 0).count()
}

/// The same drawer is in both palaces: it is one memory.
#[tokio::test]
async fn a_drawer_in_two_palaces_is_counted_and_shown_once() {
    let mut first = Bed::new("#5290").await;
    let mut second = Bed::new("#5290").await;
    let shared = Drawer::new(Uuid::nil(), "closes #5290");
    let id = shared.id;
    first.add_drawer(shared.clone(), FAR).await;
    second.add_drawer(shared, FAR).await;
    let other = second.add("reopens #5290", FAR).await;
    let ((a, _da), (b, _db)) = (first.shared(), second.shared());

    let got = ask(&[a, b], &RecallRequest::new("#5290", 10)).await;
    let ids: Vec<_> = got.hits.iter().map(|(_, h)| h.result.drawer.id).collect();
    // #14699: `top_k` counts the matches; the identity row follows them once.
    let layers: Vec<u8> = got.hits.iter().map(|(_, h)| h.result.layer).collect();
    assert_eq!(layers.len(), 11, "{layers:?}");
    assert_eq!(matches_in(&layers), 10, "{layers:?}");
    assert_eq!(identity_rows(&layers), 1, "{layers:?}");
    assert_eq!(ids.iter().filter(|i| **i == id).count(), 1);
    assert!(ids[..2].contains(&id) && ids[..2].contains(&other));
    let report = got.text_search.expect("a report");
    assert_eq!(report.state, TextSearchState::Ok);
    assert_eq!(report.note, "2 shown of 2 that hold #5290.");
}

/// Beside palaces that look it up, one that does not is a gap in the search.
#[tokio::test]
async fn a_palace_with_the_switch_off_makes_the_sum_partial() {
    let searched = Bed::new("#5290").await;
    let mut silent = Bed::new("#5290").await;
    let missed = silent.add("closes #5290", FAR).await;
    silent.handle.set_exact_lookup(false);
    let ((a, _da), (b, _db)) = (searched.shared(), silent.shared());
    let got = ask(&[a, b], &RecallRequest::new("#5290", 10)).await;
    assert!(got.hits.iter().all(|(_, h)| h.result.drawer.id != missed));
    let report = got.text_search.expect("a report");
    assert_eq!(report.state, TextSearchState::Partial);
    assert_eq!(report.reasons, [TextSearchReason::PalaceNotSearched]);
    assert_eq!(
        report.note,
        "No match found, but some memories could not be checked."
    );
}

/// An embedder whose every call fails, so every palace's recall fails.
struct Broken;

#[async_trait::async_trait]
impl crate::engine::embed::Embedder for Broken {
    async fn embed_batch(&self, _texts: &[String]) -> anyhow::Result<Vec<Vec<f32>>> {
        anyhow::bail!("inference failed")
    }
    fn dimension(&self) -> usize {
        384
    }
}

/// With the switch on, an answer without a searched palace is a failure of the
/// search and never an empty report.
#[tokio::test]
async fn no_palace_searched_is_a_failed_report() {
    let failed = |got: &CheckedPalaces| {
        let report = got.text_search.as_ref().expect("a report");
        assert_eq!(report.state, TextSearchState::Failed);
        assert_eq!(report.reasons, [TextSearchReason::PalaceNotSearched]);
        assert_eq!(report.exact[0].literal, "#5290");
        assert_eq!(report.exact[0].found, None);
        assert_eq!(report.note, "The search for exact matches did not finish.");
    };
    let mut request = RecallRequest::new("#5290", 10);
    request.exact = Some(true);
    failed(&ask(&[], &request).await);

    let (palace, _dir) = Bed::empty("#5290").await.shared();
    let embedder: Arc<dyn crate::engine::embed::Embedder + Send + Sync> = Arc::new(Broken);
    for on in [true, false] {
        palace.set_exact_lookup(on);
        let got = recall_all(
            &[Arc::clone(&palace)],
            &embedder,
            &RecallRequest::new("#5290", 10),
            Replaced::LeaveOut,
            Budgets::default(),
        )
        .await;
        assert_eq!(got.failed.len(), 1);
        if on {
            failed(&got);
            let report = got.text_search.expect("a report");
            assert_eq!(report.palaces[0].palace, palace.id.as_str());
        } else {
            assert!(got.text_search.is_none(), "off is off");
        }
    }
}

#[tokio::test]
async fn the_older_cross_palace_function_finds_the_holder() {
    let first = Bed::new("#5290").await;
    let mut second = Bed::new("#5290").await;
    let holder = second.add("closes #5290", FAR).await;
    let ((a, _da), (b, _db)) = (first.shared(), second.shared());
    let embedder = shared_embedder().await.expect("embedder");
    for on in [true, false] {
        a.set_exact_lookup(on);
        b.set_exact_lookup(on);
        let handles = [Arc::clone(&a), Arc::clone(&b)];
        let got = recall_across_palaces_reporting(&handles, &embedder, "#5290", 10, false).await;
        let got = got.expect("recall").results;
        // #14699: `top_k` counts the matches; the identity row appears once.
        let layers: Vec<u8> = got.iter().map(|r| r.result.layer).collect();
        assert_eq!(layers.len(), 11, "on={on}: {layers:?}");
        assert_eq!(matches_in(&layers), 10, "on={on}: {layers:?}");
        assert_eq!(identity_rows(&layers), 1, "on={on}: {layers:?}");
        assert_eq!(got[0].result.drawer.id == holder, on);
        assert_eq!(got.iter().any(|r| r.result.drawer.id == holder), on);
    }
}
