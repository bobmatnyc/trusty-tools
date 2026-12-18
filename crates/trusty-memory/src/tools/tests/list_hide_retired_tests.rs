//! `memory_list`'s opt-in `hide_retired` argument (#13432).
//!
//! Why: an assistant that lists memory should not see a Tier C slot drawer a
//! later write retired, while every other caller keeps today's full list. The
//! argument is opt-in, filters on the `superseded-by:` marker alone, runs
//! before `limit`, and is echoed in the reply because an older daemon ignores
//! an argument it does not know.
//! What: drives `memory_list` through `dispatch_tool` against a temp
//! `AppState`; slot drawers are written through the engine so importance and
//! room are fixed.
//! Test: this IS the test module.

use super::*;
use crate::engine::PalaceRegistry;
use crate::engine::maintenance_log::journal_path;
use crate::engine::palace::{Palace, PalaceId, RoomType};
use crate::engine::retrieval::{PalaceHandle, RememberOptions};
use chrono::{Duration, Utc};
use std::sync::Arc;

const SLOT: &str = "cfg:13432/colour";
const OLD: &str = "the dashboard accent colour for release 13432 is teal";
const NEW: &str = "the dashboard accent colour for release 13432 is amber";
const PLAIN: &str = "the workspace formats Rust sources with the pinned rustfmt";

async fn palace(state: &AppState, name: &str) -> Arc<PalaceHandle> {
    dispatch_tool(state, "palace_create", json!({ "name": name }))
        .await
        .expect("palace_create");
    crate::tools::open_palace_handle(state, name).expect("palace handle")
}

/// One forced engine write; `slot` makes it a Tier C slot drawer.
async fn write(
    handle: &PalaceHandle,
    text: &str,
    room: RoomType,
    tags: &[&str],
    importance: f32,
    slot: Option<&str>,
) -> Uuid {
    handle
        .remember_with_options(
            text.to_string(),
            room,
            tags.iter().map(|t| t.to_string()).collect(),
            importance,
            RememberOptions {
                fact_key: slot.map(str::to_string),
                ..RememberOptions::forced()
            },
        )
        .await
        .expect("engine write")
}

/// The full `memory_list` reply for `args`.
async fn list(state: &AppState, args: Value) -> Value {
    dispatch_tool(state, "memory_list", args)
        .await
        .expect("memory_list")
}

fn ids(reply: &Value) -> Vec<String> {
    reply["drawers"]
        .as_array()
        .expect("drawers")
        .iter()
        .map(|d| d["drawer_id"].as_str().expect("drawer_id").to_string())
        .collect()
}

fn palace_on_disk(state: &AppState, name: &str) -> Palace {
    PalaceRegistry::list_palaces(&state.data_root)
        .expect("list palaces")
        .into_iter()
        .find(|p| p.id.0 == name)
        .unwrap_or_else(|| panic!("palace {name} is not on disk"))
}

/// Why (#13432 criteria 1, 7): every caller that does not ask keeps today's
/// list, retired drawers included, with no new reply field.
/// What: a retired slot drawer, its replacement and an ordinary drawer. The
/// bare call lists all three and has no `hide_retired` key; `false`, a string
/// and a number give the identical reply (a mistyped optional reads as absent).
/// Test: this test.
#[tokio::test]
async fn the_default_list_is_unchanged_and_carries_no_echo() {
    let (state, _tmp) = test_state();
    let handle = palace(&state, "hr1").await;
    let old = write(&handle, OLD, RoomType::General, &[], 0.5, Some(SLOT)).await;
    let new = write(&handle, NEW, RoomType::General, &[], 0.5, Some(SLOT)).await;
    let plain = write(&handle, PLAIN, RoomType::General, &[], 0.5, None).await;
    assert_eq!(
        handle
            .drawers
            .read()
            .iter()
            .find(|d| d.id == old)
            .and_then(|d| d.retired_by()),
        Some(new),
        "the first slot drawer must carry the retirement marker"
    );

    let bare = list(&state, json!({ "palace": "hr1" })).await;
    assert!(bare.get("hide_retired").is_none(), "{bare:#}");
    let shown = ids(&bare);
    for id in [old, new, plain] {
        assert!(shown.contains(&id.to_string()), "{id} missing: {shown:?}");
    }
    assert_eq!(shown.len(), 3, "{shown:?}");

    for value in [json!(false), json!("true"), json!(1)] {
        let reply = list(&state, json!({ "palace": "hr1", "hide_retired": value })).await;
        assert_eq!(reply, bare, "hide_retired = {value} changed the reply");
    }
}

/// Why (#13432 criteria 2, 5, 6): the hide must key on the marker only, so an
/// unslotted drawer, an expired slot and a future-dated slot list exactly as
/// before; the hidden drawer stays stored, readable and unjournalled.
/// What: the hidden list equals the default list minus the retired drawer,
/// row for row, and carries `hide_retired: true`. The default list and the
/// by-id read still return the retired drawer; the deletion journal is the
/// same bytes before and after both lists.
/// Test: this test.
#[tokio::test]
async fn hide_retired_leaves_out_only_marked_drawers_and_echoes() {
    let (state, _tmp) = test_state();
    let handle = palace(&state, "hr2").await;
    let old = write(&handle, OLD, RoomType::General, &[], 0.5, Some(SLOT)).await;
    let new = write(&handle, NEW, RoomType::General, &[], 0.5, Some(SLOT)).await;
    let plain = write(&handle, PLAIN, RoomType::General, &[], 0.5, None).await;
    let expired = write(
        &handle,
        "the nightly build for release 13432 is green",
        RoomType::General,
        &[],
        0.5,
        Some("ci:13432/nightly"),
    )
    .await;
    let future = handle
        .remember_with_options(
            "the release 13432 freeze window is open".to_string(),
            RoomType::General,
            vec![],
            0.5,
            RememberOptions {
                fact_key: Some("rel:13432/freeze".to_string()),
                expires_at: Some(Utc::now() + Duration::days(30)),
                ..RememberOptions::forced()
            },
        )
        .await
        .expect("future-dated slot write");
    // A past `expires_at` is refused at admission, so expire it in place.
    {
        let mut drawers = handle.drawers.write();
        let d = drawers
            .iter_mut()
            .find(|d| d.id == expired)
            .expect("expired drawer present");
        d.expires_at = Some(Utc::now() - Duration::hours(1));
    }
    let journal = journal_path(&palace_on_disk(&state, "hr2").data_dir);
    let journal_before = std::fs::read(&journal).ok();

    let default = list(&state, json!({ "palace": "hr2" })).await;
    let hidden = list(&state, json!({ "palace": "hr2", "hide_retired": true })).await;

    assert_eq!(hidden["hide_retired"], json!(true), "{hidden:#}");
    let expected: Vec<&Value> = default["drawers"]
        .as_array()
        .expect("drawers")
        .iter()
        .filter(|d| d["drawer_id"] != json!(old.to_string()))
        .collect();
    let got: Vec<&Value> = hidden["drawers"]
        .as_array()
        .expect("drawers")
        .iter()
        .collect();
    assert_eq!(got, expected, "only the retired drawer may drop out");
    let shown = ids(&hidden);
    for id in [new, plain, expired, future] {
        assert!(shown.contains(&id.to_string()), "{id} hidden: {shown:?}");
    }
    assert!(!shown.contains(&old.to_string()), "leaked: {shown:?}");
    let plain_row = hidden["drawers"]
        .as_array()
        .expect("drawers")
        .iter()
        .find(|d| d["drawer_id"] == json!(plain.to_string()))
        .expect("plain row");
    assert_eq!(plain_row["fact_key"], Value::Null, "{plain_row:#}");

    // Reachable: the default list and the by-id read still return it.
    assert!(ids(&default).contains(&old.to_string()), "{default:#}");
    let again = list(&state, json!({ "palace": "hr2" })).await;
    assert!(ids(&again).contains(&old.to_string()), "{again:#}");
    let got = crate::service::MemoryService::new(state.clone())
        .get_drawer("hr2", &old.to_string())
        .await
        .expect("drawer_get");
    assert!(got.found, "the retired drawer must stay readable by id");
    assert_eq!(
        std::fs::read(&journal).ok(),
        journal_before,
        "a list journalled"
    );
}

/// Why (#13432 criterion 3): a filter after the limit returns an empty or
/// short page when retired drawers rank first.
/// What: a retired slot drawer at importance 0.9 and its correction at 0.3.
/// With `limit: 1` the default list returns the retired one (it ranks first);
/// with `hide_retired: true` it returns the correction.
/// Test: this test.
#[tokio::test]
async fn hide_retired_filters_before_the_limit() {
    let (state, _tmp) = test_state();
    let handle = palace(&state, "hr3").await;
    let old = write(&handle, OLD, RoomType::General, &[], 0.9, Some(SLOT)).await;
    let new = write(&handle, NEW, RoomType::General, &[], 0.3, Some(SLOT)).await;

    let default = list(&state, json!({ "palace": "hr3", "limit": 1 })).await;
    assert_eq!(ids(&default), vec![old.to_string()], "{default:#}");

    let hidden = list(
        &state,
        json!({ "palace": "hr3", "limit": 1, "hide_retired": true }),
    )
    .await;
    assert_eq!(ids(&hidden), vec![new.to_string()], "{hidden:#}");
    assert_eq!(hidden["hide_retired"], json!(true), "{hidden:#}");
}

/// Why (#13432 criterion 4): the hide must hold on every lister branch the
/// handler has (tag, room, wing) and on a palace read back from disk, where
/// the marker comes from the stored row, not the in-memory write.
/// What: a retired slot drawer (importance 0.9) and its replacement (0.3) in
/// the Backend room with a shared tag. Before and after the palace handle is
/// released and reopened, the tag-, room- and default-wing-scoped lists with
/// `hide_retired: true` show the replacement only and echo the flag. With
/// `limit: 1` each scope's default list returns the retired drawer and its
/// hidden list the replacement, so every lister branch filters before the
/// limit.
/// Test: this test.
#[tokio::test]
async fn hide_retired_holds_for_tag_and_room_scopes_after_a_reopen() {
    let (state, _tmp) = test_state();
    let (old, new) = {
        let handle = palace(&state, "hr4").await;
        let old = write(
            &handle,
            OLD,
            RoomType::Backend,
            &["hr-scope"],
            0.9,
            Some(SLOT),
        )
        .await;
        let new = write(
            &handle,
            NEW,
            RoomType::Backend,
            &["hr-scope"],
            0.3,
            Some(SLOT),
        )
        .await;
        (old, new)
    };
    let wing = crate::engine::room_identity::DEFAULT_WING_ID.to_string();
    let scopes = [
        json!({ "palace": "hr4", "tag": "hr-scope", "hide_retired": true }),
        json!({ "palace": "hr4", "room": "Backend", "hide_retired": true }),
        json!({ "palace": "hr4", "wing": wing, "hide_retired": true }),
    ];

    for round in ["before reopen", "after reopen"] {
        if round == "after reopen" {
            let id = PalaceId::new("hr4");
            let mut released = false;
            for _ in 0..100 {
                if state.registry.release_if_unreferenced(&id) {
                    released = true;
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            assert!(released, "the palace handle was never released");
            assert!(state.registry.peek(&id).is_none(), "still resident");
        }
        for args in &scopes {
            let reply = list(&state, args.clone()).await;
            assert_eq!(
                ids(&reply),
                vec![new.to_string()],
                "{round} {args}: {reply:#}"
            );
            assert_eq!(reply["hide_retired"], json!(true), "{round} {args}");
            let mut plain = args.clone();
            plain["hide_retired"] = json!(false);
            let full = ids(&list(&state, plain.clone()).await);
            assert!(full.contains(&old.to_string()), "{round} {args}: {full:?}");

            // The retired drawer ranks first in this scope...
            plain["limit"] = json!(1);
            let first = ids(&list(&state, plain).await);
            assert_eq!(first, vec![old.to_string()], "{round} {args} limit 1");
            // ...so a lister given the caller's limit would return nothing.
            let mut limited = args.clone();
            limited["limit"] = json!(1);
            let page = list(&state, limited).await;
            assert_eq!(
                ids(&page),
                vec![new.to_string()],
                "{round} {args} limit 1: {page:#}"
            );
        }
    }
}
