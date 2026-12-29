//! `GET /api/console/assistants/{id}/handoffs` through the real router (#12453).
//!
//! Why: the Trusty Assistants page lists the tasks an instance delegated with
//! `ta handoff`; these cases prove the ledger fold, the three response states,
//! the skip count and the refusals `/turns` already makes.
//! What: a temp assistants root per case, seeded with fake instance homes and
//! synthetic `stores/handoffs.jsonl` ledgers, and a `build_router` pointed at
//! it through `AppState::with_assistants_root`, served behind the loopback guard.
//! Test: this file IS the test.

// #14582: own HOME and PATH, set before any test runs.
#[path = "support/isolation.rs"]
mod isolation;

use std::path::Path;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use trusty_console::server::{AppState, build_router, guard_loopback_listener};

async fn get(root: &Path, uri: &str) -> (StatusCode, Value) {
    let router = build_router(AppState::new(vec![]).with_assistants_root(root.to_path_buf()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let host = listener.local_addr().expect("addr").to_string();
    let router = guard_loopback_listener(router, &listener).expect("loopback guard");
    let resp = router
        .oneshot(
            Request::builder()
                .uri(uri)
                .header("host", host)
                // #14320: the console page's read header.
                .header("x-ta-console-read", "1")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("router response");
    let status = resp.status();
    let bytes = resp.into_body().collect().await.expect("body").to_bytes();
    let body = serde_json::from_slice(&bytes)
        .unwrap_or_else(|e| panic!("{uri}: not JSON ({e}): {}", String::from_utf8_lossy(&bytes)));
    (status, body)
}

/// An instance home: a directory holding `instructions.md`.
fn instance(root: &Path, id: &str) {
    let home = root.join(id);
    std::fs::create_dir_all(&home).expect("mkdir");
    std::fs::write(home.join("instructions.md"), "be helpful\n").expect("write");
}

fn write_ledger(root: &Path, id: &str, body: &str) {
    let stores = root.join(id).join("stores");
    std::fs::create_dir_all(&stores).expect("mkdir");
    std::fs::write(stores.join("handoffs.jsonl"), body).expect("write");
}

fn intent(key: &str, at: &str, target: &str, task: &str) -> String {
    json!({"kind":"intent","v":1,"key":key,"at":at,"target":target,"task":task}).to_string() + "\n"
}

fn done(key: &str, result: Value) -> String {
    json!({"kind":"done","v":1,"key":key,"at":"2026-12-01T10:05:00+00:00","result":result})
        .to_string()
        + "\n"
}

fn handoffs(id: &str) -> String {
    format!("/api/console/assistants/{id}/handoffs")
}

#[tokio::test]
async fn handoffs_without_a_ledger_is_unavailable() {
    let dir = tempfile::tempdir().expect("tempdir");
    instance(dir.path(), "izzie");
    let (status, body) = get(dir.path(), &handoffs("izzie")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({"state":"unavailable","reason":"no handoff ledger"})
    );
}

#[tokio::test]
async fn handoffs_on_an_empty_ledger_is_ok_and_empty() {
    let dir = tempfile::tempdir().expect("tempdir");
    instance(dir.path(), "izzie");
    write_ledger(dir.path(), "izzie", "");
    let (status, body) = get(dir.path(), &handoffs("izzie")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["state"], "ok");
    assert_eq!(body["tasks"], json!([]));
    assert_eq!(body["skipped"], 0);
}

#[tokio::test]
async fn handoffs_intent_only_reads_pending() {
    let dir = tempfile::tempdir().expect("tempdir");
    instance(dir.path(), "izzie");
    write_ledger(
        dir.path(),
        "izzie",
        &intent(
            "k1",
            "2026-12-01T10:00:00+00:00",
            "tc",
            "summarise the notes",
        ),
    );
    let (status, body) = get(dir.path(), &handoffs("izzie")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body["tasks"],
        json!([{
            "key": "k1",
            "harness": "tc",
            "at": "2026-12-01T10:00:00+00:00",
            "outcome": "pending",
            "title": "summarise the notes",
        }])
    );
}

#[tokio::test]
async fn handoffs_intent_and_done_reads_the_outcome() {
    let dir = tempfile::tempdir().expect("tempdir");
    instance(dir.path(), "izzie");
    let mut ledger = String::new();
    for (key, result) in [
        (
            "a",
            json!({"outcome":"dispatched","handle":"h-1","tm_session":{"kind":"created"}}),
        ),
        ("b", json!({"outcome":"failed","error":"refused"})),
        (
            "c",
            json!({"outcome":"outcome_unknown","error":"timed out"}),
        ),
    ] {
        ledger += &intent(key, "2026-12-01T10:00:00+00:00", "tm", "task");
        ledger += &done(key, result);
    }
    write_ledger(dir.path(), "izzie", &ledger);
    let (_, body) = get(dir.path(), &handoffs("izzie")).await;
    let outcomes: Vec<(&str, &str)> = body["tasks"]
        .as_array()
        .expect("tasks")
        .iter()
        .map(|t| {
            (
                t["key"].as_str().expect("key"),
                t["outcome"].as_str().expect("outcome"),
            )
        })
        .collect();
    assert_eq!(
        outcomes,
        [
            ("c", "outcome_unknown"),
            ("b", "failed"),
            ("a", "dispatched")
        ]
    );
    assert_eq!(body["skipped"], 0);
}

#[tokio::test]
async fn handoffs_lists_two_keys_newest_first() {
    let dir = tempfile::tempdir().expect("tempdir");
    instance(dir.path(), "izzie");
    // `ta` runs one handoff at a time under its lock, so `old`'s completion
    // precedes `new`'s intent.
    let ledger = intent("old", "2026-12-01T09:00:00+00:00", "tm", "first")
        + &done("old", json!({"outcome":"dispatched","handle":"h"}))
        + &intent("new", "2026-12-01T11:00:00+00:00", "tc", "second");
    write_ledger(dir.path(), "izzie", &ledger);
    let (_, body) = get(dir.path(), &handoffs("izzie")).await;
    let tasks = body["tasks"].as_array().expect("tasks");
    assert_eq!(tasks.len(), 2, "{body}");
    assert_eq!(tasks[0]["key"], "new");
    assert_eq!(tasks[0]["outcome"], "pending");
    assert_eq!(tasks[1]["key"], "old");
    assert_eq!(tasks[1]["outcome"], "dispatched");
    assert_eq!(tasks[1]["at"], "2026-12-01T09:00:00+00:00");
}

/// #12453 M22: an `architect` handoff is folded and served like `tm`/`tc`.
#[tokio::test]
async fn handoffs_serves_an_architect_target() {
    let dir = tempfile::tempdir().expect("tempdir");
    instance(dir.path(), "izzie");
    let ledger = intent("a", "2026-12-01T10:00:00+00:00", "architect", "plan it")
        + &done("a", json!({"outcome":"dispatched","handle":"h"}));
    write_ledger(dir.path(), "izzie", &ledger);
    let (_, body) = get(dir.path(), &handoffs("izzie")).await;
    assert_eq!(body["state"], "ok", "{body}");
    assert_eq!(body["skipped"], 0, "{body}");
    assert_eq!(
        body["tasks"],
        json!([{
            "key": "a",
            "harness": "architect",
            "at": "2026-12-01T10:00:00+00:00",
            "outcome": "dispatched",
            "title": "plan it",
        }])
    );
}

/// Critic HIGH: only the file's last record can be an in-flight intent; an
/// earlier open intent was abandoned and reads `outcome_unknown`, as in `ta`.
#[tokio::test]
async fn handoffs_an_open_intent_before_the_last_record_is_outcome_unknown() {
    let dir = tempfile::tempdir().expect("tempdir");
    instance(dir.path(), "izzie");
    let ledger = intent("a", "2026-12-01T10:00:00+00:00", "tm", "abandoned")
        + &intent("b", "2026-12-01T10:01:00+00:00", "tc", "in flight");
    write_ledger(dir.path(), "izzie", &ledger);
    let (_, body) = get(dir.path(), &handoffs("izzie")).await;
    let tasks = body["tasks"].as_array().expect("tasks");
    assert_eq!(tasks.len(), 2, "{body}");
    assert_eq!(tasks[0]["key"], "b");
    assert_eq!(tasks[0]["outcome"], "pending", "{body}");
    assert_eq!(tasks[1]["key"], "a");
    assert_eq!(tasks[1]["outcome"], "outcome_unknown", "{body}");
}

/// Critic MEDIUM: an unreadable completion for a known key never leaves the
/// task reading as progress; it reads `outcome_unknown` and is counted.
#[tokio::test]
async fn handoffs_an_unreadable_done_for_a_known_key_is_outcome_unknown() {
    let dir = tempfile::tempdir().expect("tempdir");
    instance(dir.path(), "izzie");
    let ledger = intent("a", "2026-12-01T10:00:00+00:00", "tm", "t")
        + &done("a", json!({"outcome":"exploded"}));
    write_ledger(dir.path(), "izzie", &ledger);
    let (_, body) = get(dir.path(), &handoffs("izzie")).await;
    assert_eq!(body["state"], "ok", "{body}");
    assert_eq!(body["skipped"], 1, "{body}");
    assert_eq!(body["tasks"][0]["key"], "a");
    assert_eq!(body["tasks"][0]["outcome"], "outcome_unknown", "{body}");
}

/// Architect 09:52Z: bad lines and no task is `incomplete`, never an empty `ok`.
#[tokio::test]
async fn handoffs_with_only_malformed_lines_is_incomplete() {
    let dir = tempfile::tempdir().expect("tempdir");
    instance(dir.path(), "izzie");
    write_ledger(dir.path(), "izzie", "not json\n{\"kind\":\"intent\"}\n");
    let (status, body) = get(dir.path(), &handoffs("izzie")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["state"], "incomplete", "{body}");
    assert_eq!(body["skipped"], 2, "{body}");
    assert!(body["reason"].is_string(), "{body}");
    assert!(body.get("tasks").is_none(), "{body}");
}

/// Architect 09:52Z: outcomes are dispatch state only; a harness state such
/// as `running` or `finished` in a completion is a malformed line.
#[tokio::test]
async fn handoffs_outcomes_are_dispatch_states_only() {
    let dir = tempfile::tempdir().expect("tempdir");
    instance(dir.path(), "izzie");
    let ledger = intent("a", "2026-12-01T10:00:00+00:00", "tm", "t")
        + &done("a", json!({"outcome":"dispatched","handle":"h"}))
        + &intent("b", "2026-12-01T10:01:00+00:00", "tc", "t")
        + &done("b", json!({"outcome":"running"}))
        + &intent("c", "2026-12-01T10:02:00+00:00", "tm", "t")
        + &done("c", json!({"outcome":"finished"}))
        + &intent("d", "2026-12-01T10:03:00+00:00", "tc", "t")
        + &done("d", json!({"outcome":"failed","error":"e"}))
        + &intent("e", "2026-12-01T10:04:00+00:00", "tm", "t")
        + &done("e", json!({"outcome":"outcome_unknown","error":"e"}));
    write_ledger(dir.path(), "izzie", &ledger);
    let (_, body) = get(dir.path(), &handoffs("izzie")).await;
    assert_eq!(body["state"], "ok", "{body}");
    assert_eq!(body["skipped"], 2, "{body}");
    let tasks = body["tasks"].as_array().expect("tasks");
    assert_eq!(tasks.len(), 5, "{body}");
    for task in tasks {
        let outcome = task["outcome"].as_str().expect("outcome");
        assert!(
            ["pending", "dispatched", "failed", "outcome_unknown"].contains(&outcome),
            "{outcome} is not a dispatch state: {body}"
        );
    }
    // A skipped completion for a known key reads `outcome_unknown`, never progress.
    assert_eq!(tasks[2]["outcome"], "outcome_unknown", "c's `finished`");
    assert_eq!(tasks[3]["outcome"], "outcome_unknown", "b's `running`");
}

/// Mixed: one task and some bad lines stays `ok` with the skip count.
#[tokio::test]
async fn handoffs_skips_and_counts_a_malformed_line() {
    let dir = tempfile::tempdir().expect("tempdir");
    instance(dir.path(), "izzie");
    let ledger = intent("k1", "2026-12-01T10:00:00+00:00", "tm", "kept")
        + "not json\n"
        + &json!({"kind":"intent","v":9,"key":"k2","at":"t","target":"tm","task":"x"}).to_string()
        + "\n"
        + &json!({"kind":"done","v":1,"key":"k1","at":"t","result":{"outcome":"exploded"}})
            .to_string()
        + "\n";
    write_ledger(dir.path(), "izzie", &ledger);
    let (status, body) = get(dir.path(), &handoffs("izzie")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["state"], "ok");
    assert_eq!(body["skipped"], 3, "{body}");
    let tasks = body["tasks"].as_array().expect("tasks");
    assert_eq!(tasks.len(), 1, "{body}");
    assert_eq!(tasks[0]["key"], "k1");
    // The skipped `exploded` completion is k1's, so k1 is not left pending.
    assert_eq!(tasks[0]["outcome"], "outcome_unknown");
}

/// D6 is open: the title is the task cut to 60 characters, never mid-character.
#[tokio::test]
async fn handoffs_title_is_cut_at_60_chars_on_a_char_boundary() {
    let dir = tempfile::tempdir().expect("tempdir");
    instance(dir.path(), "izzie");
    let task = "a".repeat(59) + "日本語のタスク";
    write_ledger(
        dir.path(),
        "izzie",
        &intent("k1", "2026-12-01T10:00:00+00:00", "tm", &task),
    );
    let (_, body) = get(dir.path(), &handoffs("izzie")).await;
    let title = body["tasks"][0]["title"].as_str().expect("title");
    assert_eq!(title, "a".repeat(59) + "日");
    assert_eq!(title.chars().count(), 60);
}

/// The unknown-id contract is `/turns`' own: same status, same body.
#[tokio::test]
async fn handoffs_for_an_unknown_id_is_the_turns_error() {
    let dir = tempfile::tempdir().expect("tempdir");
    instance(dir.path(), "izzie");
    for id in ["ghost", "Izzie", "..", "..%2Fizzie"] {
        let turns = get(dir.path(), &format!("/api/console/assistants/{id}/turns")).await;
        let ours = get(dir.path(), &handoffs(id)).await;
        assert_eq!(ours, turns, "{id}");
        assert!(ours.0.is_client_error(), "{id}: {:?}", ours);
    }
}

/// Each instance reads only its own home; another's ledger never answers.
#[tokio::test]
async fn handoffs_never_returns_another_instances_ledger() {
    let dir = tempfile::tempdir().expect("tempdir");
    instance(dir.path(), "izzie");
    instance(dir.path(), "bob");
    write_ledger(
        dir.path(),
        "izzie",
        &intent("izzie-key", "2026-12-01T10:00:00+00:00", "tm", "secret"),
    );
    let (status, body) = get(dir.path(), &handoffs("bob")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({"state":"unavailable","reason":"no handoff ledger"})
    );
    let (_, body) = get(dir.path(), &handoffs("izzie")).await;
    assert_eq!(body["tasks"][0]["key"], "izzie-key");
}
