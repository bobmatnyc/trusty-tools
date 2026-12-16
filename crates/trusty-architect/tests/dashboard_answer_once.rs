//! An owner answer is applied once over `PATCH /api/items/<id>` (#13516).
//!
//! Why: the page resends a stored answer until the server acknowledges it
//! (#13515). A resend after a lost acknowledgment must leave one answer and
//! one version, and a resend over another stored answer must not replace it.
//! The Rust server replaces the Python one on :7890, so it answers as the
//! Python store does.
//! What: each test sends the page's PATCH through `Dashboard::handle` over a
//! copy of the serve fixture tree (`items/D01`, open, version 1) and reads
//! back status, body and the stored document. The page's `op_id` is the
//! `answer_key` field. Reference: `scripts/test_dashboard_answer_idempotent.py`
//! and `_answer_replay` in the Architect's `dashboard_store.py` (c9f26e5264).
//! Test: this file.

mod golden_source;
mod live_views_support;

use live_views_support::{live, options, serve_tree, sources};
use serde_json::{Value, json};
use trusty_architect::dashboard::serve::{DashRequest, Dashboard, Views};

const HOST: &str = "127.0.0.1:7890";
const ORIGIN: &str = "http://127.0.0.1:7890";

fn answer(key: &str, text: &str) -> Value {
    json!({"status": "answered", "answer": text, "answer_note": "",
        "answered_at": "2026-12-14T15:20:00.000Z", "relayed_at": "", "relayed": false,
        "updated": "2026-12-14T15:20:00.000Z", "answer_key": key})
}

struct Rig {
    _dir: tempfile::TempDir,
    dash: Dashboard,
}

fn rig() -> Rig {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = std::fs::canonicalize(dir.path()).expect("canonical root");
    let tree = serve_tree(&root);
    let projects = vec![("architect".to_owned(), tree.clone())];
    let opts = options(&tree, projects, root.join("inbox"));
    let views: std::sync::Arc<dyn Views> = std::sync::Arc::new(live(&opts, sources(&root)));
    let dash = Dashboard::new(opts, views).expect("handler builds");
    Rig { _dir: dir, dash }
}

fn call(dash: &Dashboard, method: &str, path: &str, body: &Value) -> (u16, Value) {
    let text = if body.is_null() {
        String::new()
    } else {
        body.to_string()
    };
    let headers = [
        ("Host", HOST),
        ("Origin", ORIGIN),
        ("Content-Type", "application/json"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v.to_owned()))
    .chain([("Content-Length".to_owned(), text.len().to_string())])
    .collect();
    let req = DashRequest {
        method: method.into(),
        target: path.into(),
        headers,
    };
    let resp = dash.handle(req, text.into_bytes());
    let parsed = serde_json::from_slice(&resp.body).unwrap_or(Value::Null);
    (resp.status, parsed)
}

fn patch(dash: &Dashboard, data: &Value, if_version: Option<i64>) -> (u16, Value) {
    let mut body = json!({ "data": data });
    if let Some(v) = if_version {
        body["if_version"] = json!(v);
    }
    call(dash, "PATCH", "/api/items/D01", &body)
}

fn stored(dash: &Dashboard) -> Value {
    call(dash, "GET", "/api/items/D01", &json!({})).1
}

/// Python `test_the_acknowledgment_names_the_stored_answer`.
#[test]
fn the_acknowledgment_names_the_stored_answer() {
    let r = rig();
    let (status, body) = patch(&r.dash, &answer("k-click-1", "A: Approve"), Some(1));
    assert_eq!(status, 200, "{body}");
    let want = json!({"collection": "items", "id": "D01", "version": 2,
        "answer_key": "k-click-1", "answer": "A: Approve"});
    assert_eq!(body, want);
}

/// Python `test_a_resend_after_a_lost_ack_answers_the_item_once`: the same
/// answer, same key, twice is applied once; the second reply is 200 with
/// `replayed` and the unchanged version, and nothing stored changes.
#[test]
fn a_repeated_answer_key_is_applied_once() {
    let r = rig();
    let a = answer("k-click-1", "A: Approve");
    assert_eq!(patch(&r.dash, &a, Some(1)).0, 200);
    let after_first = stored(&r.dash);
    for iv in [Some(1), None] {
        let (status, body) = patch(&r.dash, &a, iv);
        assert_eq!(status, 200, "if_version {iv:?}: {body}");
        let want = json!({"collection": "items", "id": "D01", "version": 2,
            "answer_key": "k-click-1", "answer": "A: Approve", "replayed": true});
        assert_eq!(body, want, "if_version {iv:?}");
    }
    assert_eq!(stored(&r.dash), after_first, "one answer, one version");
    assert_eq!(after_first["version"], json!(2));
}

/// Python `test_a_different_stored_answer_is_not_overwritten`: another key
/// over an answered item is 409 naming the stored answer; nothing changes.
#[test]
fn a_conflicting_answer_is_409_and_does_not_overwrite() {
    let r = rig();
    assert_eq!(
        patch(&r.dash, &answer("k-other-device", "B: Reject"), Some(1)).0,
        200
    );
    let before = stored(&r.dash);
    for iv in [Some(2), None] {
        let (status, body) = patch(&r.dash, &answer("k-click-1", "A: Approve"), iv);
        assert_eq!(status, 409, "if_version {iv:?}: {body}");
        assert_eq!(body["code"], json!("conflict"));
        let msg = body["error"].as_str().unwrap_or_default();
        assert!(msg.contains("B: Reject"), "names the stored answer: {msg}");
    }
    assert_eq!(stored(&r.dash), before);
}

/// A different key on an item that is still open is a normal write.
#[test]
fn a_different_answer_key_on_an_open_item_is_applied() {
    let r = rig();
    let (status, body) = patch(&r.dash, &answer("k-click-2", "A: Approve"), Some(1));
    assert_eq!((status, body["version"].clone()), (200, json!(2)), "{body}");
    assert_eq!(stored(&r.dash)["data"]["answer_key"], json!("k-click-2"));
}

/// Python `test_a_key_that_is_not_a_string_is_refused_and_nothing_is_written`.
#[test]
fn an_answer_key_that_is_not_a_non_empty_string_is_400() {
    let r = rig();
    for bad in [json!(7), json!(""), Value::Null] {
        let mut a = answer("x", "A: Approve");
        a["answer_key"] = bad.clone();
        let (status, body) = patch(&r.dash, &a, Some(1));
        assert_eq!(status, 400, "{bad}: {body}");
    }
    assert_eq!(stored(&r.dash)["version"], json!(1));
}

/// Parity with the Architect's Python server at c9f26e5264 (`fixtures/serve_answer`):
/// each case's steps get the same status and JSON body. The golden is recorded by
/// `record.py` from the pinned scripts, apart from `fixtures/serve`'s W5b freeze.
#[test]
fn the_answer_replay_cases_match_the_python_golden() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/serve_answer");
    let read = |n: &str| -> Value {
        let text = std::fs::read_to_string(dir.join(n)).expect("fixture");
        serde_json::from_str(&text).expect("fixture JSON")
    };
    let (cases, golden) = (read("cases.json"), read("expected.json"));
    let bad = golden_source::answer_source_problems(&golden);
    assert!(bad.is_empty(), "{bad:?}");
    let want = golden["cases"].as_array().expect("cases");
    assert_eq!(cases.as_array().expect("cases").len(), want.len());
    for (case, exp) in cases.as_array().expect("cases").iter().zip(want) {
        assert_eq!(case["name"], exp["name"], "case order");
        let r = rig();
        let steps = case["steps"].as_array().expect("steps");
        for (i, (step, e)) in steps
            .iter()
            .zip(exp["steps"].as_array().expect("steps"))
            .enumerate()
        {
            let method = step["method"].as_str().expect("method");
            let path = step["path"].as_str().expect("path");
            let got = call(&r.dash, method, path, &step["body"]);
            assert_eq!(
                (got.0, got.1),
                (
                    e["status"].as_u64().expect("status") as u16,
                    e["body"].clone()
                ),
                "{} step {i}: {method} {path}",
                case["name"]
            );
        }
    }
}
