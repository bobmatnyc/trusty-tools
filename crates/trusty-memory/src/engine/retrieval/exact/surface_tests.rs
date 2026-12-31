//! The context a ranking surface gets from exact lookup (#14232).

use std::collections::HashMap;

use uuid::Uuid;

use super::super::report::TextSearchState;
use super::super::support::{Bed, FAR};
use super::*;

fn query<'a>(text: &'a str, scope: &'a RecallScope) -> SurfaceQuery<'a> {
    SurfaceQuery {
        query: text,
        literals: None,
        scope,
        window: 20,
        deep: false,
        include_superseded: false,
    }
}

async fn window(bed: &Bed) -> (Vec<RecallResult>, ExactContext) {
    let embedder = crate::engine::retrieval::shared_embedder()
        .await
        .expect("embedder");
    let scope = RecallScope::All;
    let q = query(&bed.query, &scope);
    recall_window(&bed.handle, embedder.as_ref(), &q)
        .await
        .expect("window")
}

fn ids(hits: &[RecallResult]) -> Vec<Uuid> {
    hits.iter().map(|r| r.drawer.id).collect()
}

/// The surface's supersession lookup knows more than the engine's did.
#[tokio::test]
async fn a_holder_the_surface_knows_as_replaced_is_not_placed() {
    let mut bed = Bed::new("#5290").await;
    let old = bed.add("closes #5290", FAR).await;
    let (mut hits, mut exact) = window(&bed).await;
    let mut replaced = HashMap::from([(old, Uuid::from_u128(9))]);
    exact.share_replacements(&mut replaced);
    hits.retain(|r| r.drawer.id != old);
    let placed = exact.place(hits, None, 10, &[]);
    assert!(!ids(&placed).contains(&old));
    let report = exact.into_report(ids(&placed)).expect("a report");
    assert_eq!(report.exact[0].found, Some(0));
    assert_eq!(report.exact[0].superseded, Some(1));
    assert_eq!(
        report.note,
        "The only memory that holds #5290 was replaced."
    );
}

/// A holder the surface dropped comes back with the surface's weight.
#[tokio::test]
async fn a_holder_that_fell_out_is_weighed_like_the_hits() {
    let mut bed = Bed::new("#5290").await;
    let id = bed.add("closes #5290", FAR).await;
    let (mut hits, mut exact) = window(&bed).await;
    let at = ids(&hits).iter().position(|i| *i == id).expect("ranked");
    let full = hits.remove(at).score;
    exact.reweigh(|_| 0.5);
    let placed = exact.place(hits, Some(2.0), 10, &[]);
    // The identity row (layer 0, nil id) is exempt from the floor.
    assert_eq!(
        ids(&placed),
        [id, Uuid::nil()],
        "the floor drops every other hit"
    );
    assert_eq!(placed[1].layer, 0);
    assert!((placed[0].score - full * 0.5).abs() < 1e-6);
    assert_eq!(exact.exact_match(id)[0].literal, "#5290");
}

/// Without the embedder the holder is found, and the state is not `Ok`.
#[tokio::test]
async fn a_warming_recall_finds_the_holder_and_is_partial() {
    let mut bed = Bed::empty("#5290").await;
    let id = bed.add("closes #5290", FAR).await;
    let scope = RecallScope::All;
    let q = query(&bed.query, &scope);
    let (hits, exact) = recall_window_cold(&bed.handle, &q, Vec::new()).await;
    assert_eq!(ids(&hits), [id]);
    let report = exact.into_report([id]).expect("a report");
    assert_eq!(report.state, TextSearchState::Partial);
    assert_eq!(report.reasons, [TextSearchReason::VectorWarmingUp]);
    assert_eq!(
        report.note,
        "1 shown of 1 that holds #5290. Some memories could not be checked."
    );
}

#[tokio::test]
async fn a_palace_not_searched_makes_the_sum_partial() {
    let bed = Bed::empty("#5290").await;
    let (_, exact) = window(&bed).await;
    let mut palaces = ExactPalaces::default();
    palaces.add("one", exact);
    let report = palaces.finish(&["two".to_string()], false).report;
    let report = report.expect("a report");
    assert_eq!(report.state, TextSearchState::Partial);
    assert_eq!(report.palaces[0].palace, "two");
    assert_eq!(
        report.note,
        "No match found, but some memories could not be checked."
    );
    let off = ExactPalaces::default().finish(&["two".to_string()], true);
    assert!(!off.is_on(), "with the switch off nothing is claimed");
}
