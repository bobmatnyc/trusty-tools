//! Recall by name, and the places literals keep in a longer question (#14232).
//!
//! What: cases I1 to I8, S4 to S6 of the hybrid recall design, and the switch.

use uuid::Uuid;

use super::RecallHit;
use super::support::{Bed, FAR, ids};

/// I1 to I6: the holder is first and a lookalike is not exact.
#[tokio::test]
async fn i1_to_i6_the_holder_of_a_name_is_first() {
    for (case, name, holds, lookalike) in [
        (
            "I1, I2",
            "fuse_bm25_into_recall",
            "see fuse_bm25_into_recall()",
            "fuse bm25 into recall",
        ),
        (
            "I3",
            "PalaceHandle",
            "a PalaceHandle is open",
            "a PalaceHandleRef is open",
        ),
        (
            "I4",
            "620d0e4ee3",
            "at 620d0e4ee3a1b2c3d4e5f60718293a4b5c6d7e8f",
            "at 720d0e4ee3a1b2c3d4e5f60718293a4b5c6d7e8f",
        ),
        ("I5", "v1.1.3", "shipped in v1.1.3.", "shipped in v1.1.30"),
        (
            "path of parts",
            "RoomGate::admits",
            "call RoomGate::admits first",
            "RoomGate admits",
        ),
        (
            "letters and digits",
            "bm25",
            "the bm25 lane",
            "the bm255 lane",
        ),
        (
            "hyphen",
            "x86-64",
            "built for x86-64",
            "built for x86-64-v3",
        ),
        (
            "file",
            "candidates.rs",
            "edit candidates.rs",
            "edit candidates.rst",
        ),
        ("backticks", "`rota`", "the rota moved", "the rotas moved"),
        ("alone", "garden-rota", "the garden-rota", "the garden rota"),
    ] {
        let mut bed = Bed::new(name).await;
        let holder = bed.add(holds, FAR).await;
        let other = bed.add(lookalike, FAR).await;
        let got = bed.ask().await;
        assert_eq!(ids(&got)[0], holder, "{case}");
        let report = got.text_search.as_ref().expect("a report");
        assert_eq!(report.exact[0].found, Some(1), "{case}: {report:?}");
        let exact = |h: &RecallHit| h.result.drawer.id == other && !h.exact_match.is_empty();
        assert!(!got.hits.iter().any(exact), "{case}");
    }
}

/// I7: a common name lifts nothing; it takes at most the last place.
#[tokio::test]
async fn i7_a_common_name_takes_at_most_the_last_place() {
    let mut bed = Bed::empty("How does GitHub sign-in work?").await;
    for n in 0..200 {
        let text = if n % 5 == 0 {
            "GitHub and the rota"
        } else {
            "only the rota"
        };
        // The 40 that say GitHub come last by similarity.
        let near = if n % 5 == 0 { 0.1 } else { 0.8 };
        bed.add(text, near - n as f32 * 0.0004).await;
    }
    let got = bed.ask().await;
    let plain = ids(&bed.ask_vector_only().await);
    assert_eq!(ids(&got)[..9], plain[..9]);
    let report = got.text_search.as_ref().expect("a report");
    assert!(report.exact[0].common);
    assert_eq!(
        (report.exact[0].found, report.exact[0].shown),
        (Some(40), 1)
    );
    assert!(
        !got.hits[9].exact_match.is_empty(),
        "the one place, at the end"
    );
}

/// I8: a word that only `expand_query` adds is no literal.
#[tokio::test]
async fn i8_words_added_by_the_expansion_are_not_looked_up() {
    let mut bed = Bed::new("Is it safe to share across a thread?").await;
    bed.add("DashMap and RwLock", FAR).await;
    let got = bed.ask().await;
    let report = got.text_search.as_ref().expect("a report");
    assert!(report.exact.is_empty(), "{report:?}");
    assert_eq!(report.note, "");
    let plain = bed.ask_vector_only().await;
    assert_eq!(ids(&got), ids(&plain));
}

/// S4: a holder is found by the first recall after it was written.
#[tokio::test]
async fn s4_a_holder_written_one_call_earlier_is_returned() {
    let mut bed = Bed::new("#5290").await;
    let before = bed.ask().await;
    let holder = bed.add("closes #5290", FAR).await;
    assert!(!ids(&before).contains(&holder));
    assert_eq!(ids(&bed.ask().await)[0], holder);
}

/// S5: a literal inside a longer question keeps its place in the first 10.
#[tokio::test]
async fn s5_a_literal_in_a_longer_question_keeps_its_place() {
    let mut bed = Bed::new("what did the garden team decide about #5290 in spring").await;
    // Every distractor scores above the holder's 0.45 and a little.
    let holder = bed.add("closes #5290", -0.2).await;
    let got = bed.ask().await;
    assert_eq!(got.hits.len(), 10);
    assert!(ids(&got).contains(&holder));
    assert!(!ids(&bed.ask_vector_only().await).contains(&holder));
}

/// S6: each literal has a place before any has a second.
#[tokio::test]
async fn s6_every_literal_keeps_a_place() {
    for query in [
        "#5290 #7311",
        "compare the garden plan of #5290 with #7311 today",
    ] {
        let mut bed = Bed::new(query).await;
        for n in 0..30 {
            bed.add("see #5290", 0.4 + n as f32 * 0.01).await;
        }
        let single = bed.add("see #7311", FAR).await;
        let got = bed.ask().await;
        assert!(ids(&got).contains(&single), "{query}");
        assert_eq!(got.hits.len(), 10, "{query}");
    }

    let query = "compare the garden plan of #5290, #7311, #8402 and #9120 today";
    let mut bed = Bed::new(query).await;
    let mut holders: Vec<Uuid> = Vec::new();
    for number in ["#5290", "#7311", "#8402", "#9120"] {
        holders.push(bed.add(&format!("see {number}"), FAR).await);
    }
    let mut request = bed.request();
    request.top_k = 5;
    let got = ids(&bed.run(&request, Default::default()).await);
    assert_eq!(got.len(), 5);
    assert!(holders.iter().all(|h| got.contains(h)));
}

/// The switch: off is the default, runs no scan, and recall is what it was.
///
/// What: the hits, their order and their scores are those of the merged vector
/// answer computed here from its parts, and there is no report.
#[tokio::test]
async fn with_the_switch_off_recall_is_unchanged() {
    use crate::engine::retrieval::embedder::shared_embedder;
    use crate::engine::retrieval::l1::{FIRST_MATCH_LAYER, keep_matches, merge_lane};
    use crate::engine::retrieval::layers::{recall, recall_deep, retrieve_l2, retrieve_l3};
    use crate::engine::retrieval::scope::RecallScope;

    let mut bed = Bed::new("#5290").await;
    let holder = bed.add("closes #5290", FAR).await;
    bed.handle.set_exact_lookup(false);
    let embedder = shared_embedder().await.expect("embedder");
    let (handle, embedder) = (&bed.handle, embedder.as_ref());
    let row = |r: &crate::engine::retrieval::RecallResult| {
        (r.drawer.content().to_string(), r.score, r.layer)
    };

    let asked = bed.ask().await;
    assert!(asked.text_search.is_none(), "nothing was looked up");
    // mm-T0r: the hits are the matches; the L0/L1 rows are the context.
    let asked_context: Vec<_> = asked.context.iter().map(|h| row(&h.result)).collect();
    let asked: Vec<_> = asked.hits.iter().map(|h| row(&h.result)).collect();
    let lane = retrieve_l2(handle, embedder, "#5290", None, 10).await;
    let mut want = merge_lane(handle, &RecallScope::All, lane.expect("l2"));
    // mm-T0r: `top_k` query matches, and every L0/L1 row beside them.
    keep_matches(&mut want, 10);
    let want_matches: Vec<_> = want
        .iter()
        .filter(|r| r.layer >= FIRST_MATCH_LAYER)
        .map(row)
        .collect();
    let want_context: Vec<_> = want
        .iter()
        .filter(|r| r.layer < FIRST_MATCH_LAYER)
        .map(row)
        .collect();
    let want: Vec<_> = want.iter().map(row).collect();
    let plain = recall(handle, embedder, "#5290", 10).await.expect("recall");
    assert!(plain.iter().all(|r| r.drawer.id != holder));
    assert_eq!(plain.iter().map(row).collect::<Vec<_>>(), want);
    assert_eq!(want_matches.len(), 10, "ten matches: {want:?}");
    assert_eq!(want_context.len(), 1, "one identity row: {want:?}");
    assert_eq!(asked, want_matches);
    assert_eq!(asked_context, want_context);

    let lane = retrieve_l3(handle, embedder, "#5290", None, 10).await;
    let mut want = merge_lane(handle, &RecallScope::All, lane.expect("l3"));
    keep_matches(&mut want, 10);
    let deep = recall_deep(handle, embedder, "#5290", 10)
        .await
        .expect("deep");
    assert_eq!(deep.len(), 11, "ten matches and the identity row");
    let deep_matches = deep.iter().filter(|r| r.layer >= FIRST_MATCH_LAYER).count();
    assert_eq!(deep_matches, 10, "ten matches");
    assert_eq!(
        deep.iter().map(row).collect::<Vec<_>>(),
        want.iter().map(row).collect::<Vec<_>>()
    );

    // One call can turn it on without the palace.
    let mut request = bed.request();
    request.exact = Some(true);
    let got = bed.run(&request, Default::default()).await;
    assert_eq!(ids(&got)[0], holder);
}
