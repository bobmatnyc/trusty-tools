//! `memory_list`'s opt-in `exclude_room` argument (#14324).
//!
//! Why: an assistant lists every room but `prompts`, which holds thousands of
//! raw prompts; without this it must read that whole room to leave it out.
//! What: drives `memory_list` through `dispatch_tool`, so the reply ceiling
//! applies, against a temp `AppState`.
//! Test: this IS the test module.

use super::*;
use crate::engine::palace::RoomType;
use crate::engine::retrieval::{PalaceHandle, RememberOptions};
use crate::engine::room_identity::{
    DEFAULT_WING_ID, canonical_room_key, mint_room_id, room_to_uuid,
};
use crate::engine::store::backfill_rooms;
use crate::engine::store::kg_store::{ROOM_KEYS, ROOMS};
use std::collections::BTreeSet;
use std::sync::Arc;

async fn palace(state: &AppState, name: &str) -> Arc<PalaceHandle> {
    dispatch_tool(state, "palace_create", json!({ "name": name }))
        .await
        .expect("palace_create");
    crate::tools::open_palace_handle(state, name).expect("palace handle")
}

/// One forced engine write into `room` of `wing` (`None`: the default wing).
async fn write(
    handle: &PalaceHandle,
    text: &str,
    room: &str,
    wing: Option<Uuid>,
    importance: f32,
    slot: Option<&str>,
) -> String {
    handle
        .remember_with_options(
            text.to_string(),
            RoomType::parse(room),
            vec!["xr".to_string()],
            importance,
            RememberOptions {
                wing_id: wing,
                fact_key: slot.map(str::to_string),
                ..RememberOptions::forced()
            },
        )
        .await
        .expect("engine write")
        .to_string()
}

async fn list(state: &AppState, args: Value) -> Value {
    dispatch_tool(state, "memory_list", args)
        .await
        .expect("memory_list")
}

fn ids(reply: &Value) -> BTreeSet<String> {
    reply["drawers"]
        .as_array()
        .expect("drawers")
        .iter()
        .map(|d| d["drawer_id"].as_str().expect("drawer_id").to_string())
        .collect()
}

fn set(ids: &[&String]) -> BTreeSet<String> {
    ids.iter().map(|id| id.to_string()).collect()
}

/// Why: the issue's acceptance criterion.
/// What: 20,000 `prompts` drawers that all rank above 15 drawers in three other
/// rooms. One call with only `exclude_room` returns exactly the 15, whole; the
/// call without it is cut and shows prompts only. The prompts are copies of one
/// stored drawer in the in-memory table, which is what `memory_list` pages.
/// Test: this test.
#[tokio::test]
async fn exclude_room_returns_the_other_rooms_of_a_twenty_thousand_prompt_palace() {
    let (state, _tmp) = test_state();
    let handle = palace(&state, "xr1").await;
    let mut others = BTreeSet::new();
    for n in 0..15 {
        let room = ["Backend", "General", "decisions"][n % 3];
        let text = format!("service number {n} deploys through release pipeline {n}");
        others.insert(write(&handle, &text, room, None, 0.3, None).await);
    }
    let prompt = "please deploy the billing service to staging before the review";
    write(&handle, prompt, "prompts", None, 0.9, None).await;
    {
        let mut drawers = handle.drawers.write();
        let row = drawers
            .iter()
            .find(|d| d.content() == prompt)
            .expect("stored prompt")
            .clone();
        drawers.extend((1..20_000).map(|_| {
            let mut copy = row.clone();
            copy.id = Uuid::new_v4();
            copy
        }));
        assert_eq!(drawers.len(), 20_015);
    }

    let bare = list(&state, json!({ "palace": "xr1" })).await;
    assert!(ids(&bare).is_disjoint(&others), "prompts must rank first");

    let reply = list(
        &state,
        json!({ "palace": "xr1", "exclude_room": "prompts" }),
    )
    .await;
    assert_eq!(ids(&reply), others);
    assert_eq!(reply["drawers"].as_array().map(Vec::len), Some(15));
    assert_eq!(reply["truncated"], json!(false), "{reply:#}");
    assert_eq!(reply["exclude_room"], json!("prompts"));
    let bytes = serde_json::to_string(&reply).expect("serialize").len();
    assert!(bytes <= 48 * 1024, "{bytes} bytes");
}

/// Why: opt-in means today's reply for everyone else, and a name no room has is
/// not an error.
/// What: absent and `null` give one identical reply with exactly today's keys;
/// an unknown name gives the same drawers plus the echo.
/// Test: this test.
#[tokio::test]
async fn the_list_without_exclude_room_is_unchanged() {
    let (state, _tmp) = test_state();
    let handle = palace(&state, "xr2").await;
    write(&handle, "a stored prompt", "prompts", None, 0.5, None).await;
    write(&handle, "a backend fact", "Backend", None, 0.5, None).await;

    let bare = list(&state, json!({ "palace": "xr2" })).await;
    let keys: BTreeSet<&str> = bare
        .as_object()
        .expect("object")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(keys, BTreeSet::from(["drawers", "palace", "truncated"]));
    assert_eq!(ids(&bare).len(), 2);
    let null = list(&state, json!({ "palace": "xr2", "exclude_room": null })).await;
    assert_eq!(null, bare);

    let mut unknown = list(
        &state,
        json!({ "palace": "xr2", "exclude_room": "no-such-room" }),
    )
    .await;
    let echo = unknown
        .as_object_mut()
        .expect("object")
        .remove("exclude_room");
    assert_eq!(echo, Some(json!("no-such-room")));
    assert_eq!(unknown, bare);
}

/// Why: a value that names no room must not answer with an unfiltered list.
/// What: blank and non-string values are errors naming the argument, also when
/// no palace is named and the call would answer with the palace index.
/// Test: this test.
#[tokio::test]
async fn a_malformed_exclude_room_is_an_error() {
    let (state, _tmp) = test_state();
    palace(&state, "xr3").await;
    for value in [
        json!(""),
        json!("  "),
        json!(1),
        json!(true),
        json!(["prompts"]),
    ] {
        for args in [
            json!({ "palace": "xr3", "exclude_room": value }),
            json!({ "exclude_room": value }),
        ] {
            let err = dispatch_tool(&state, "memory_list", args.clone())
                .await
                .expect_err("malformed exclude_room");
            assert!(
                format!("{err:#}").contains("exclude_room"),
                "{args}: {err:#}"
            );
        }
    }
}

/// Why: a room name has another id in each wing, and all of them are meant.
/// What: `prompts` in the default wing and `Prompts` in another, beside one
/// ordinary drawer per wing. Unscoped, every spelling leaves out both rooms;
/// with `wing`, that wing's list loses its own.
/// Test: this test.
#[tokio::test]
async fn exclude_room_holds_in_every_wing() {
    let (state, _tmp) = test_state();
    let handle = palace(&state, "xr4").await;
    let made = dispatch_tool(
        &state,
        "wing_create",
        json!({ "palace": "xr4", "label": "garden" }),
    )
    .await
    .expect("wing_create");
    let garden = Uuid::parse_str(made["wing_id"].as_str().expect("wing_id")).expect("uuid");
    let wing = Some(garden);
    write(&handle, "a default wing prompt", "prompts", None, 0.9, None).await;
    let hidden = write(&handle, "a garden wing prompt", "Prompts", wing, 0.9, None).await;
    let near = write(&handle, "a default wing fact", "Backend", None, 0.3, None).await;
    let far = write(&handle, "a garden wing fact", "Backend", wing, 0.3, None).await;

    for name in ["prompts", " PROMPTS "] {
        let reply = list(&state, json!({ "palace": "xr4", "exclude_room": name })).await;
        assert_eq!(ids(&reply), set(&[&near, &far]), "{name:?}");
        assert_eq!(reply["exclude_room"], json!(name));
    }
    let scoped = json!({ "palace": "xr4", "wing": "garden" });
    assert_eq!(
        ids(&list(&state, scoped.clone()).await),
        set(&[&hidden, &far])
    );
    let mut args = scoped;
    args["exclude_room"] = json!("prompts");
    assert_eq!(ids(&list(&state, args).await), set(&[&far]));
}

/// Why: each other argument must narrow the same list, and none may cut the
/// page before the exclusion.
/// What: a prompt ranks first, then a retired slot drawer, its replacement and
/// a Backend drawer. Covers `limit`, `tag`, `full`, `hide_retired`, and `room`
/// naming another room or the excluded one.
/// Test: this test.
#[tokio::test]
async fn exclude_room_combines_with_the_other_arguments() {
    let (state, _tmp) = test_state();
    let handle = palace(&state, "xr5").await;
    let slot = Some("cfg:14324/colour");
    write(
        &handle,
        "a prompt that ranks first",
        "prompts",
        None,
        0.9,
        None,
    )
    .await;
    let old = write(
        &handle,
        "the accent colour is teal",
        "General",
        None,
        0.8,
        slot,
    )
    .await;
    let new = write(
        &handle,
        "the accent colour is amber",
        "General",
        None,
        0.5,
        slot,
    )
    .await;
    let backend = write(&handle, "a backend fact", "Backend", None, 0.3, None).await;

    for (extra, want) in [
        (json!({ "limit": 1 }), set(&[&old])),
        (json!({ "limit": 1, "hide_retired": true }), set(&[&new])),
        (json!({ "hide_retired": true }), set(&[&new, &backend])),
        (json!({ "tag": "xr", "limit": 1 }), set(&[&old])),
        (json!({ "full": true }), set(&[&old, &new, &backend])),
        (json!({ "room": "Backend", "limit": 1 }), set(&[&backend])),
        (json!({ "room": "prompts" }), set(&[])),
    ] {
        let mut args = json!({ "palace": "xr5", "exclude_room": "prompts" });
        for (key, value) in extra.as_object().expect("object") {
            args[key] = value.clone();
        }
        let reply = list(&state, args).await;
        assert_eq!(ids(&reply), want, "{extra}");
        assert_eq!(reply["exclude_room"], json!("prompts"), "{extra}");
        let hides = extra.get("hide_retired").is_some();
        assert_eq!(reply.get("hide_retired").is_some(), hides, "{extra}");
    }
}

/// Why: an echo over a room row nobody could read would claim an exclusion that
/// may not have happened.
/// What: one undecodable `ROOMS` row makes `exclude_room` an error; the plain
/// list still answers.
/// Test: this test.
#[tokio::test]
async fn an_unreadable_room_row_fails_exclude_room() {
    let (state, _tmp) = test_state();
    let handle = palace(&state, "xr6").await;
    write(&handle, "a backend fact", "Backend", None, 0.5, None).await;
    let db = handle.kg.store().db_for_test();
    let txn = db.begin_write().expect("begin");
    {
        let mut rooms = txn.open_table(ROOMS).expect("rooms");
        let garbage: &[u8] = &[0xff];
        rooms
            .insert(Uuid::from_u128(14324).as_bytes().as_slice(), garbage)
            .expect("insert");
    }
    txn.commit().expect("commit");

    let err = dispatch_tool(
        &state,
        "memory_list",
        json!({ "palace": "xr6", "exclude_room": "prompts" }),
    )
    .await
    .expect_err("an unreadable room row");
    assert!(format!("{err:#}").contains("could not be read"), "{err:#}");
    assert_eq!(
        ids(&list(&state, json!({ "palace": "xr6" })).await).len(),
        1
    );
}

async fn garden(state: &AppState, palace: &str) -> Uuid {
    let args = json!({ "palace": palace, "label": "garden" });
    let made = dispatch_tool(state, "wing_create", args)
        .await
        .expect("wing_create");
    Uuid::parse_str(made["wing_id"].as_str().expect("wing_id")).expect("uuid")
}

/// The room id drawer `id` carries.
fn room_of(handle: &PalaceHandle, id: &str) -> Uuid {
    let drawers = handle.drawers.read();
    let found = drawers.iter().find(|d| d.id.to_string() == id);
    found.expect("drawer").room_id
}

/// Move drawer `id` to `room`, as a write whose registry call failed stores it.
fn put_in(handle: &PalaceHandle, id: &str, room: Uuid) {
    let mut drawers = handle.drawers.write();
    let found = drawers.iter_mut().find(|d| d.id.to_string() == id);
    found.expect("drawer").room_id = room;
}

/// Write a prompt in `wing`, rename its room by id, write another prompt, and
/// check that `exclude_room` still leaves both out.
async fn check_rename(state: &AppState, name: &str, handle: &PalaceHandle, wing: Option<Uuid>) {
    let fact = write(handle, "a backend fact", "Backend", None, 0.3, None).await;
    let first = write(handle, "the first prompt", "prompts", wing, 0.9, None).await;
    let room = room_of(handle, &first);
    let args = json!({ "palace": name, "room": room.to_string(), "new_label": "old prompts" });
    dispatch_tool(state, "room_rename", args)
        .await
        .expect("room_rename");
    let second = write(handle, "the second prompt", "prompts", wing, 0.9, None).await;
    assert_eq!(room_of(handle, &second), room, "the write goes back");

    let reply = list(state, json!({ "palace": name, "exclude_room": "prompts" })).await;
    assert_eq!(ids(&reply), set(&[&fact]), "{reply:#}");
}

/// Why: a rename changes the label, but the next write to `prompts` mints the
/// same id and lands in the renamed room.
/// Test: this test.
#[tokio::test]
async fn exclude_room_holds_after_the_room_is_renamed() {
    let (state, _tmp) = test_state();
    let handle = palace(&state, "xr7").await;
    check_rename(&state, "xr7", &handle, None).await;
}

/// Why: a rename in a non-default wing leaves that wing's old key in place, so
/// writes to `prompts` keep going to the renamed room.
/// Test: this test.
#[tokio::test]
async fn exclude_room_holds_after_a_rename_in_another_wing() {
    let (state, _tmp) = test_state();
    let handle = palace(&state, "xr8").await;
    let wing = garden(&state, "xr8").await;
    check_rename(&state, "xr8", &handle, Some(wing)).await;
}

/// `exclude_room` leaves out a prompt stored under the unregistered id `room`,
/// before and after a backfill labels that id `unresolved-*`.
async fn check_fallback(state: &AppState, name: &str, handle: &PalaceHandle, room: Uuid) {
    let fact = write(handle, "a backend fact", "Backend", None, 0.3, None).await;
    let prompt = write(handle, "a stored prompt", "Backend", None, 0.9, None).await;
    put_in(handle, &prompt, room);
    let args = json!({ "palace": name, "exclude_room": "prompts" });
    assert_eq!(ids(&list(state, args.clone()).await), set(&[&fact]));

    let drawers = handle.drawers.read().clone();
    backfill_rooms(&handle.kg, &drawers).expect("backfill");
    let row = handle
        .kg
        .store()
        .get_room(room)
        .expect("read")
        .expect("row");
    assert!(!row.resolved, "{row:?}");
    assert_eq!(ids(&list(state, args).await), set(&[&fact]), "{row:?}");
}

/// Why: a default-wing write that cannot reach the registry stores the prompt
/// under the legacy fold id, which a later open labels `unresolved-*`.
/// Test: this test.
#[tokio::test]
async fn exclude_room_covers_a_fold_id_the_backfill_could_not_name() {
    let (state, _tmp) = test_state();
    let handle = palace(&state, "xr9").await;
    let fold = room_to_uuid(&RoomType::parse("prompts"));
    check_fallback(&state, "xr9", &handle, fold).await;
}

/// Why: in another wing the same failure leaves the id minted for that wing.
/// Test: this test.
#[tokio::test]
async fn exclude_room_covers_an_unregistered_room_of_another_wing() {
    let (state, _tmp) = test_state();
    let handle = palace(&state, "xr10").await;
    let wing = garden(&state, "xr10").await;
    let minted = mint_room_id(&canonical_room_key(wing, "prompts"));
    check_fallback(&state, "xr10", &handle, minted).await;
}

/// Why: `docs` parses to the built-in Documentation room, but a rename stores
/// `docs` as a label of its own; the name means both.
/// Test: this test.
#[tokio::test]
async fn exclude_room_matches_a_room_renamed_to_an_alias() {
    let (state, _tmp) = test_state();
    let handle = palace(&state, "xr11").await;
    write(&handle, "a manual page", "misc", None, 0.5, None).await;
    write(&handle, "a documentation page", "docs", None, 0.5, None).await;
    let fact = write(&handle, "a backend fact", "Backend", None, 0.5, None).await;
    let args = json!({ "palace": "xr11", "room": "misc", "new_label": "docs" });
    dispatch_tool(&state, "room_rename", args)
        .await
        .expect("room_rename");

    let reply = list(&state, json!({ "palace": "xr11", "exclude_room": "docs" })).await;
    assert_eq!(ids(&reply), set(&[&fact]), "{reply:#}");
}

/// Overwrite the default-wing key row of room `label` with bytes that hold no id.
///
/// Its own fn, because the #9123 credential scan reads `ROOM_KEYS`, a redb
/// table, as a credential name in any test whose fixture sets a variable.
fn garble_room_key(handle: &PalaceHandle, label: &str) {
    let db = handle.kg.store().db_for_test();
    let txn = db.begin_write().expect("begin");
    {
        let mut keys = txn.open_table(ROOM_KEYS).expect("room_keys");
        let garbage: &[u8] = &[0xff];
        let key = canonical_room_key(DEFAULT_WING_ID, label);
        keys.insert(key.as_str(), garbage).expect("insert");
    }
    txn.commit().expect("commit");
}

/// Why: a key for the name that holds no id hides where its writes went.
/// Test: this test.
#[tokio::test]
async fn an_unreadable_room_key_fails_exclude_room() {
    let (state, _tmp) = test_state();
    let handle = palace(&state, "xr12").await;
    garble_room_key(&handle, "prompts");

    let args = json!({ "palace": "xr12", "exclude_room": "prompts" });
    let err = dispatch_tool(&state, "memory_list", args)
        .await
        .expect_err("an unreadable key row");
    assert!(format!("{err:#}").contains("could not be read"), "{err:#}");
}
