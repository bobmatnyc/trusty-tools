//! Recall by issue number and by name, over a palace whose nearest drawers
//! are never the answer (#14232).
//!
//! What: cases N1 to N9, I1 to I8, S4 to S6 of the hybrid recall design.

use uuid::Uuid;

use super::number::TRACKER_WORDS;
use super::report::{TextSearchReason, TextSearchState};
use super::scan::MatchedIn;
use super::support::{Bed, FAR, counts, ids};
use crate::engine::palace::Drawer;
use crate::engine::share::supersede::assert_superseded_by;

/// `mark` near the end of a long drawer.
fn late(mark: &str) -> String {
    format!("{} {mark} closed it.", "The rota moved again. ".repeat(120))
}

/// N1: the one holder, late in a long drawer, is first.
#[tokio::test]
async fn n1_the_only_holder_of_an_issue_number_is_first() {
    let mut bed = Bed::new("#5290").await;
    let holder = bed.add(&late("#5290"), FAR).await;
    let got = bed.ask().await;
    assert_eq!(ids(&got)[0], holder);
    assert_eq!(got.hits.len(), 10, "other hits fill the rest");
    assert_eq!(
        counts(&got),
        (Some(1), 1, Some(0), "1 shown of 1 that holds #5290.")
    );
    assert_eq!(got.hits[0].exact_match[0].literal, "#5290");
    assert_eq!(got.hits[0].exact_match[0].matched_in, MatchedIn::Content);
}

/// N2: every tracker word before the number counts as the issue number.
#[tokio::test]
async fn n2_every_tracker_word_names_the_issue() {
    let mut bed = Bed::new("#5290").await;
    let mut holders = Vec::new();
    for word in TRACKER_WORDS {
        holders.push(bed.add(&late(&format!("{word} 5290")), FAR).await);
    }
    let mut request = bed.request();
    request.top_k = holders.len();
    let got = bed.run(&request, Default::default()).await;
    let got = ids(&got);
    for (word, holder) in TRACKER_WORDS.iter().zip(&holders) {
        assert!(got.contains(holder), "{word} 5290");
    }
}

/// N3: joined forms of the number are the issue number too.
#[tokio::test]
async fn n3_joined_forms_are_returned() {
    let mut bed = Bed::new("#5290").await;
    let mut holders = Vec::new();
    for form in ["owner/repo#5290", "PR#5290", "#5290's", "#5290/#5291"] {
        holders.push(bed.add(&late(form), FAR).await);
    }
    let got = bed.ask().await;
    assert_eq!(counts(&got).0, Some(4));
    let got = ids(&got);
    assert!(holders.iter().all(|h| got.contains(h)));
}

/// N4: a number only in a tag, or only in a `fact_key`, is found there.
#[tokio::test]
async fn n4_tags_and_fact_keys_are_searched() {
    let mut bed = Bed::new("#5290").await;
    let mut tagged = Drawer::new(Uuid::nil(), "the rota moved");
    tagged.tags = vec!["creator:#5290".into(), "issue:#5290".into()];
    let tagged = bed.add_drawer(tagged, FAR).await;
    let mut keyed = Drawer::new(Uuid::nil(), "the rota stayed");
    keyed.fact_key = Some("state/#5290".into());
    let keyed = bed.add_drawer(keyed, FAR).await;
    let mut creator_only = Drawer::new(Uuid::nil(), "the rota ended");
    creator_only.tags = vec!["creator:#5290".into()];
    let creator_only = bed.add_drawer(creator_only, FAR).await;

    let got = bed.ask().await;
    let place = |id: Uuid| {
        let hit = got.hits.iter().find(|h| h.result.drawer.id == id);
        hit.map(|h| h.exact_match[0].matched_in)
    };
    assert_eq!(place(tagged), Some(MatchedIn::Tag));
    assert_eq!(place(keyed), Some(MatchedIn::FactKey));
    assert_eq!(place(creator_only), None);
    assert_eq!(counts(&got).0, Some(2));
}

/// N5: a longer number is another number, and a plain number is only counted.
#[tokio::test]
async fn n5_a_longer_number_and_a_plain_number_are_not_exact() {
    let mut bed = Bed::new("#5290").await;
    bed.add("closed by #52901", FAR).await;
    bed.add("it took 5290 ms", FAR).await;
    let got = bed.ask().await;
    let report = got.text_search.as_ref().expect("a report");
    assert_eq!(report.exact[0].found, Some(0));
    assert_eq!(report.exact[0].plain, Some(1));
    assert_eq!(
        report.note,
        "The search found no memory in this store that holds #5290. 1 holds the plain number 5290."
    );
}

/// N6: a number in no drawer changes nothing but the report.
#[tokio::test]
async fn n6_a_number_in_no_drawer_leaves_the_hits_alone() {
    let bed = Bed::new("#5290").await;
    let got = bed.ask().await;
    assert_eq!(
        counts(&got),
        (
            Some(0),
            0,
            Some(0),
            "The search found no memory in this store that holds #5290."
        )
    );
    let state = got.text_search.as_ref().map(|r| r.state);
    assert_eq!(state, Some(TextSearchState::Ok));
    let plain = bed.ask_vector_only().await;
    let row = |h: &super::RecallHit| (h.result.drawer.content().to_string(), h.result.score);
    assert_eq!(
        got.hits.iter().map(row).collect::<Vec<_>>(),
        plain.hits.iter().map(row).collect::<Vec<_>>()
    );
}

/// N7: demotion and a score floor cannot take the only holder away.
///
/// What: the demotion of the tools layer runs between the two engine steps,
/// as the order in section 3.1 has it.
#[cfg(feature = "server")]
#[tokio::test]
async fn n7_an_aged_status_note_survives_demotion_and_the_floor() {
    use chrono::{Duration, Utc};

    use super::recall::window;
    use crate::engine::palace::DrawerType;
    use crate::engine::retrieval::embedder::shared_embedder;
    use crate::engine::retrieval::layers::rank_order;
    use crate::tools::recall_rank::temporal_weight;

    let mut bed = Bed::new("#5290").await;
    let mut old = Drawer::new(Uuid::nil(), late("#5290"));
    old.drawer_type = DrawerType::Status;
    old.tags = vec!["snapshot".into()];
    old.created_at = Utc::now() - Duration::days(90);
    let old = bed.add_drawer(old, 0.16).await;

    for (query, min_score) in [
        ("#5290", None),
        ("#5290", Some(0.35)),
        ("what happened to the garden after #5290", Some(0.35)),
    ] {
        let mut request = bed.request();
        request.query = query.into();
        let embedder = shared_embedder().await.expect("embedder");
        let (replaced, budgets) = (request.replaced(), Default::default());
        let mut found = window(&bed.handle, embedder.as_ref(), &request, replaced, budgets)
            .await
            .expect("window");
        for hit in &mut found.ranked {
            hit.score *= temporal_weight(&hit.drawer, Utc::now());
        }
        found.ranked.sort_by(rank_order);
        let demoted = found.ranked.iter().find(|r| r.drawer.id == old);
        let score = demoted.expect("in the window").score;
        assert!(score < 0.35, "the case needs a demoted holder: {score}");

        let placed = found.matches.place(found.ranked, min_score, 10);
        let row = placed.iter().find(|r| r.drawer.id == old);
        assert_eq!(row.map(|r| r.score), Some(score), "{query} {min_score:?}");
    }
}

/// N8: thirty holders fill the answer, and the note says how many there are.
#[tokio::test]
async fn n8_thirty_holders_show_ten() {
    let mut bed = Bed::new("#5290").await;
    let mut best = Uuid::nil();
    for n in 0..30 {
        best = bed.add("see #5290", FAR + n as f32 * 0.01).await;
    }
    let got = bed.ask().await;
    assert_eq!(
        counts(&got),
        (Some(30), 10, Some(0), "10 shown of 30 that hold #5290.")
    );
    assert_eq!(ids(&got)[0], best, "by score");
}

/// N9 and `include_superseded`: a replaced holder is left out and counted.
#[tokio::test]
async fn n9_a_replaced_holder_is_counted_and_left_out() {
    let mut bed = Bed::new("#5290").await;
    let old = bed.add(&late("#5290"), FAR).await;
    let new = bed.add("the rota is final", FAR).await;
    assert_superseded_by(&bed.handle.kg, old, new, "test")
        .await
        .expect("edge");
    let got = bed.ask().await;
    assert!(!ids(&got).contains(&old));
    assert_eq!(
        counts(&got),
        (
            Some(0),
            0,
            Some(1),
            "The only memory that holds #5290 was replaced."
        )
    );

    let live = bed.add("also #5290", FAR).await;
    let mut request = bed.request();
    request.include_superseded = true;
    let got = ids(&bed.run(&request, Default::default()).await);
    assert_eq!(got[..2], [live, old], "after the live holder");
}

/// A pasted token of 8 KB costs neither the number beside it nor the note.
#[tokio::test]
async fn a_very_long_token_leaves_the_number_beside_it_found() {
    let mut bed = Bed::new(&format!("#5290 {}", "aB".repeat(4000))).await;
    let holder = bed.add("closes #5290", FAR).await;
    let got = bed.ask().await;
    assert_eq!(ids(&got)[0], holder);
    let report = got.text_search.as_ref().expect("a report");
    assert_eq!(report.state, TextSearchState::Partial);
    assert_eq!(report.reasons, [TextSearchReason::LiteralSkipped]);
    let note = &report.note;
    assert!(
        note.starts_with("1 shown of 1 that holds #5290. Not looked up: aBaB"),
        "{note}"
    );
    assert!(note.len() < 200, "{}", note.len());
}
