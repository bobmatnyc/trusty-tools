//! Room, wing, expiry and replacement come before any count (#14232).
//!
//! What: cases S1 to S3 of the hybrid recall design.

use chrono::{Duration, Utc};
use uuid::Uuid;

use super::report::TextSearchState;
use super::support::{Bed, FAR, counts, ids};
use crate::engine::palace::{Drawer, RoomType};
use crate::engine::retrieval::tests::wing_with_room;
use crate::engine::room_identity::room_to_uuid;
use crate::engine::store::kg_store::ROOMS;

/// S1: a holder in another room is neither returned nor counted.
#[tokio::test]
async fn s1_a_holder_in_another_room_is_not_counted() {
    let mut bed = Bed::new("#5290").await;
    let backend = Drawer::new(room_to_uuid(&RoomType::Backend), "closes #5290");
    let backend = bed.add_drawer(backend, FAR).await;

    let request = bed.request().in_room(RoomType::Frontend);
    let got = bed.run(&request, Default::default()).await;
    assert!(!ids(&got).contains(&backend));
    assert_eq!(
        counts(&got),
        (
            Some(0),
            0,
            Some(0),
            "The search found no memory in this room that holds #5290."
        )
    );

    let request = bed.request().in_room(RoomType::Backend);
    let got = bed.run(&request, Default::default()).await;
    assert_eq!(ids(&got)[0], backend);
    assert_eq!(counts(&got).0, Some(1));
}

/// S1: the same for a wing.
#[tokio::test]
async fn s1_a_holder_in_another_wing_is_not_counted() {
    let mut bed = Bed::new("#5290").await;
    let (kitchen, _) = wing_with_room(&bed.handle, "kitchen", "Planning");
    let (garden, room) = wing_with_room(&bed.handle, "garden", "Planning");
    let holder = bed.add_drawer(Drawer::new(room, "closes #5290"), FAR).await;

    let got = bed
        .run(&bed.request().in_wing(kitchen), Default::default())
        .await;
    assert!(!ids(&got).contains(&holder));
    assert_eq!(
        counts(&got),
        (
            Some(0),
            0,
            Some(0),
            "The search found no memory in this wing that holds #5290."
        )
    );
    let got = bed
        .run(&bed.request().in_wing(garden), Default::default())
        .await;
    assert_eq!(ids(&got)[0], holder);
}

/// S2: a replaced holder is left out and its replacement stays.
#[tokio::test]
async fn s2_the_replacement_of_a_holder_stays() {
    let mut bed = Bed::new("#5290").await;
    let new = bed.add("#5290 is final", FAR).await;
    let mut old = Drawer::new(Uuid::nil(), "#5290 is open");
    old.mark_retired_by(new);
    let old = bed.add_drawer(old, 0.9).await;
    let got = bed.ask().await;
    assert_eq!(ids(&got)[0], new);
    assert!(!ids(&got).contains(&old), "even as a near vector hit");
    assert_eq!(
        counts(&got),
        (Some(1), 1, Some(1), "1 shown of 1 that holds #5290.")
    );
}

/// S3: an expired holder is neither returned nor counted.
#[tokio::test]
async fn s3_an_expired_holder_is_not_counted() {
    let mut bed = Bed::new("#5290").await;
    let mut gone = Drawer::new(Uuid::nil(), "closes #5290");
    gone.expires_at = Some(Utc::now() - Duration::hours(1));
    let gone = bed.add_drawer(gone, FAR).await;
    let got = bed.ask().await;
    assert!(!ids(&got).contains(&gone));
    assert_eq!(counts(&got).0, Some(0));
    assert_eq!(counts(&got).2, Some(0));
}

/// The search skips an expired memory and the write-only `prompts` room, so the
/// note says what the search found, and not that no memory holds the number.
#[tokio::test]
async fn the_note_of_a_miss_is_true_for_memories_the_search_skips() {
    let mut expired = Drawer::new(Uuid::nil(), "closes #5290");
    expired.expires_at = Some(Utc::now() - Duration::hours(1));
    let prompts = room_to_uuid(&RoomType::parse("prompts"));
    let prompt = Drawer::new(prompts, "what closed #5290?");
    for (case, holder) in [
        ("expired", Some(expired)),
        ("prompts room", Some(prompt)),
        ("missing", None),
    ] {
        let mut bed = Bed::new("#5290").await;
        if let Some(holder) = holder {
            bed.add_drawer(holder, FAR).await;
        }
        let want = "The search found no memory in this store that holds #5290.";
        let got = bed.ask().await;
        assert_eq!(counts(&got), (Some(0), 0, Some(0), want), "{case}");
    }
}

/// A room row that cannot be decoded may belong to the wing asked for, so a
/// wing search must not say that nothing holds the number.
#[tokio::test]
async fn an_undecodable_room_row_makes_a_wing_search_incomplete() {
    let mut bed = Bed::new("#5290").await;
    let (garden, room) = wing_with_room(&bed.handle, "garden", "Planning");
    let holder = bed.add_drawer(Drawer::new(room, "closes #5290"), FAR).await;
    let db = bed.handle.kg.store().db_for_test();
    let write = db.begin_write().expect("begin");
    {
        let mut rooms = write.open_table(ROOMS).expect("rooms");
        let garbage: &[u8] = &[0xff];
        rooms
            .insert(room.as_bytes().as_slice(), garbage)
            .expect("insert");
    }
    write.commit().expect("commit");

    let got = bed
        .run(&bed.request().in_wing(garden), Default::default())
        .await;
    assert!(!ids(&got).contains(&holder), "the scope stays closed");
    let report = got.text_search.expect("a report");
    assert_ne!(report.state, TextSearchState::Ok, "{report:?}");
    assert!(!report.note.contains("in this wing"), "{}", report.note);
}
