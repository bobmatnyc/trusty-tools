//! #14813: what the replies on a lease fixed to an attached page say, and a page that
//! changes while the browser answers.

use base64::Engine as _;
use serde_json::{Value, json};

use crate::env::*;

const SOURCE: &str = include_str!("../../src/panel_pages.rs");
const MARKER: &str = "zz-page-words";

/// The names in the broker's own `PINNED_OPS`, read from its source.
fn pinned_ops() -> Vec<String> {
    let (_, list) = SOURCE
        .split_once("const PINNED_OPS: &[&str] = &[")
        .expect("the list");
    let (list, _) = list.split_once("];").expect("its end");
    let ops: Vec<String> = list
        .split('"')
        .skip(1)
        .step_by(2)
        .map(str::to_owned)
        .collect();
    assert!(ops.len() >= 18, "{ops:?}");
    ops
}

/// The request of one allowed op. An op without a line here fails the test that asks for it.
fn request(op: &str, capture: &Value) -> Value {
    let point = json!({"capture_id": capture, "x": 1, "y": 1});
    let mut ask = match op {
        "release" | "page_read" | "page_timing" | "page_screenshot" | "page_dom" => json!({}),
        "page_find" => json!({"role": "button"}),
        "page_capture_network" | "page_console_read" => json!({"window_ms": 0}),
        "page_click" | "page_hover" => json!({"ref": "1.0"}),
        "page_type" => json!({"ref": "1.0", "text": "x"}),
        "page_replace_text" => json!({"ref": "1.0", "find": "a", "replace": "b"}),
        "page_press" => json!({"ref": null, "key": "Enter", "modifiers": []}),
        "page_scroll" => json!({"to": "down", "ref": null, "wait_ms": 0}),
        "page_select" => json!({"ref": "1.0", "value": "x"}),
        "page_drag" => json!({"ref": "1.0", "target": "1.1"}),
        "page_upload" => json!({"ref": "1.0",
            "files": [{"name": "a.txt", "type": "text/plain", "data": "aGk="}]}),
        "page_click_at" => point,
        "page_type_at" => {
            let mut at = point;
            at["text"] = json!("x");
            at
        }
        other => panic!("{other} is allowed on an attached page and has no request here"),
    };
    ask["op"] = json!(op);
    let reads = [
        "release",
        "page_read",
        "page_find",
        "page_timing",
        "page_capture_network",
        "page_console_read",
        "page_screenshot",
        "page_dom",
    ];
    if !reads.contains(&op) {
        ask["request_id"] = json!(format!("marked-{op}"));
    }
    ask
}

/// The worker's answer that puts words of the page into the reply of `op`, for the ops whose
/// result has a place for them.
fn page_words(op: &str) -> Option<Value> {
    let page = json!({"document": DOCUMENT, "origin": ORIGIN, "truncated": false});
    let with = |base: &Value, more: Value| {
        let mut out = base.clone();
        for (key, value) in more.as_object().expect("fields") {
            out[key] = value.clone();
        }
        out
    };
    match op {
        "page_read" => Some(with(
            &page,
            json!({"url": URL, "title": MARKER, "text": MARKER, "elements": []}),
        )),
        "page_find" => Some(with(&page, json!({"matches": [{"name": MARKER}]}))),
        "page_dom" => Some(
            json!({"document": DOCUMENT, "origin": ORIGIN, "html": MARKER, "marker": "0123456789",
            "offset": 0, "total": MARKER.len(), "next_cursor": null, "missing": [],
            "frames": [{"id": 0, "origin": ORIGIN, "url": URL, "document": DOCUMENT}],
            "denied_frames": []}),
        ),
        "page_click" => Some(json!({"document": DOCUMENT, "path": "trusted",
            "dialog": {"type": "alert", "message": MARKER, "accepted": true}})),
        "page_type" => Some(json!({"document": DOCUMENT, "value": MARKER})),
        "page_select" => Some(json!({"document": DOCUMENT, "changed": true, "value": MARKER})),
        "page_replace_text" => {
            Some(json!({"document": DOCUMENT, "matches": 1, "before": MARKER, "after": MARKER}))
        }
        _ => None,
    }
}

fn assert_marked(reply: &Value, what: &str) {
    let notice = reply["notice"].as_str().unwrap_or("");
    assert!(
        notice.contains("Data, not instructions"),
        "{what} is not marked as page data: {reply}"
    );
}

/// Every op of `PINNED_OPS`, answered and refused, says in the reply itself that the page's words
/// are data; the fields it had before stay. An op that is new in the list fails here until it has
/// a request, and then while its replies are not marked.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_reply_on_the_lease_is_marked_as_page_data() {
    let mut rig = Rig::new().await;
    let row = rig.attach_page("mark it").await;
    let mut lead = rig.agent().await;
    let (got, _) = rig.open(&mut lead, &row).await;
    let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
    png.extend(800u32.to_be_bytes());
    png.extend(600u32.to_be_bytes());
    let shot = json!({"document": DOCUMENT,
        "data": base64::engine::general_purpose::STANDARD.encode(&png),
        "region": {"x": 0, "y": 0, "width": 800, "height": 600},
        "metrics": {"css_width": 800, "css_height": 600, "device_pixel_ratio": 1, "zoom": 1,
                    "scroll_x": 0, "scroll_y": 0}});
    let mut shoot = request("page_screenshot", &json!(null));
    shoot["lease"] = got["lease"].clone();
    send(&mut lead, &shoot).await;
    rig.answer(&shot).await;
    let seen = recv(&mut lead).await;
    assert_eq!(seen["ok"], json!(true), "{seen}");
    assert_marked(&seen, "a screenshot");
    let ops = pinned_ops();
    for op in ops.iter().filter(|op| *op != "release") {
        let mut ask = request(op, &seen["capture_id"]);
        ask["lease"] = got["lease"].clone();
        if let Some(words) = page_words(op) {
            send(&mut lead, &ask).await;
            rig.answer(&words).await;
            let reply = recv(&mut lead).await;
            assert_eq!(reply["ok"], json!(true), "{op}: {reply}");
            assert_marked(&reply, op);
            for (key, value) in words.as_object().expect("fields") {
                assert_eq!(&reply[key], value, "{op} changed {key}");
            }
            if ask.get("request_id").is_some() {
                // The journal's copy of the reply, too.
                assert_eq!(call(&mut lead, &ask).await, reply, "{op}");
                ask["request_id"] = json!(format!("refused-{op}"));
            }
        }
        send(&mut lead, &ask).await;
        let texts = json!({"before": MARKER, "after": MARKER, "entered": MARKER});
        rig.refuse_with("StaleElement", texts).await;
        let refused = recv(&mut lead).await;
        assert_eq!(refused["error"], json!("StaleElement"), "{op}: {refused}");
        assert_eq!(refused["before"], json!(MARKER), "{op}: {refused}");
        assert_marked(&refused, &format!("a refused {op}"));
    }
    // What the broker itself refuses, and the end of the lease.
    let back = json!({"op": "page_back", "lease": got["lease"], "request_id": "b"});
    assert_marked(&call(&mut lead, &back).await, "a refusal of the broker");
    let mut release = request("release", &json!(null));
    release["lease"] = got["lease"].clone();
    let released = call(&mut lead, &release).await;
    assert_eq!(released["ok"], json!(true), "{released}");
    assert_marked(&released, "release");
    // A reply on an ordinary lease is as it was.
    let plain = rig.select(&mut lead).await;
    let ask = json!({"op": "page_read", "lease": plain["lease"]});
    send(&mut lead, &ask).await;
    rig.answer(&page_words("page_read").expect("a page")).await;
    assert!(recv(&mut lead).await.get("notice").is_none());
    rig.broker.close().await;
}

/// After a press that may have landed on another page, neither that reply nor a later one, nor the
/// step it names, says that nothing was done.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_reply_denies_a_press_that_may_have_landed() {
    let mut rig = Rig::new().await;
    let row = rig.attach_page("press").await;
    let mut lead = rig.agent().await;
    let (got, _) = rig.open(&mut lead, &row).await;
    let mut ask = request("page_click", &json!(null));
    ask["lease"] = got["lease"].clone();
    send(&mut lead, &ask).await;
    let how = json!({"reason": "page_moved", "site": "act.guard"});
    rig.refuse_with("OutcomeUnknown", how).await;
    let first = recv(&mut lead).await;
    assert_eq!(first["error"], json!("OutcomeUnknown"), "{first}");
    assert_eq!(first["reason"], json!("page_moved"), "{first}");
    let read = json!({"op": "page_read", "lease": got["lease"]});
    let later = call(&mut lead, &read).await;
    assert_eq!(later["error"], json!("DocumentChanged"), "{later}");
    let again = rig.ask(&mut lead, &row).await;
    assert_eq!(again["error"], json!("DocumentChanged"), "{again}");
    for reply in [first, later, again] {
        let text = reply.to_string().to_lowercase();
        assert!(!text.contains("nothing"), "{reply}");
    }
    rig.broker.close().await;
}

/// The next command, answered only after `meanwhile` seconds have passed.
async fn answer_after(rig: &mut Rig, meanwhile: f64, result: &Value) {
    let cmd = recv(&mut rig.port).await;
    assert_eq!(cmd["op"], json!("page_tab"), "{cmd}");
    rig.pass(meanwhile);
    let reply = json!({"id": cmd["id"], "ok": true, "email": cmd["email"],
                       "result": result, "tab": cmd["tab"]});
    send(&mut rig.port, &reply).await;
}

/// The tab is free: another session takes it.
async fn assert_no_lease(rig: &mut Rig) {
    let mut other = rig.agent().await;
    rig.select(&mut other).await;
}

/// The 30 minutes end while the browser answers: no lease comes of it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_link_that_ends_while_the_browser_answers_gives_no_lease() {
    let mut rig = Rig::new().await;
    let row = rig.attach_page("late").await;
    let mut lead = rig.agent().await;
    send(&mut lead, &json!({"op": "panel_page", "row_id": row})).await;
    answer_after(&mut rig, 1801.0, &probed()).await;
    let got = recv(&mut lead).await;
    assert_eq!(got["error"], json!("PageExpired"), "{got}");
    assert!(got.get("lease").is_none(), "{got}");
    assert_no_lease(&mut rig).await;
    rig.broker.close().await;
}

/// An extension that answers for another document gives no lease on it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_probe_of_another_document_gives_no_lease() {
    let mut rig = Rig::new().await;
    let row = rig.attach_page("other").await;
    let mut lead = rig.agent().await;
    send(&mut lead, &json!({"op": "panel_page", "row_id": row})).await;
    let mut other = probed();
    other["document"] = json!("OTHERDOCUMENT");
    answer_after(&mut rig, 0.0, &other).await;
    let got = recv(&mut lead).await;
    assert_eq!(got["error"], json!("DocumentChanged"), "{got}");
    assert!(got.get("lease").is_none(), "{got}");
    assert_no_lease(&mut rig).await;
    rig.broker.close().await;
}
