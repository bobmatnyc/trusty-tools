//! #14814: `page_dom` on a live broker. Who may read, what the reply says, and that the markup is
//! in no file and no refusal of the broker.

use std::fs;

use serde_json::{Value, json};

use crate::env::*;

pub(crate) const MARKUP: &str = "<input type=\"password\" m-value=\"zz-markup\">\u{e9}";
const READ: &str = "0123456789abcdef0123456789abcdef";
// #14814: whole markers; the sealed key in registry.sqlite3 is random base64, which can hold "zz-".
const MARKERS: [&str; 8] = [
    "zz-markup",
    "zz-kind",
    "zz-text",
    "zz-cursor",
    "zz-other-document",
    "zz-secret",
    "a.example.test",
    DOCUMENT,
];

/// The worker's page of a read whose markup is [`MARKUP`] twice.
pub(crate) fn page(part: i64) -> Value {
    let size = i64::try_from(MARKUP.encode_utf16().count()).expect("small");
    let next = (part == 0).then(|| format!("{READ}.{size}"));
    json!({"document": DOCUMENT, "origin": ORIGIN, "html": MARKUP, "marker": "0123456789",
        "offset": part * size, "total": 2 * size, "next_cursor": next, "missing": [],
        "frames": [{"id": 0, "origin": ORIGIN, "url": URL, "document": DOCUMENT}],
        "denied_frames": []})
}

/// No file of the broker, the audit log included, and no inbox row holds page data.
fn assert_no_trace(rig: &Rig) {
    for dir in [rig.state.path(), rig.inbox.path()] {
        for entry in fs::read_dir(dir).expect("dir") {
            let path = entry.expect("entry").path();
            let Ok(bytes) = fs::read(&path) else { continue };
            for marker in MARKERS {
                let mut windows = bytes.windows(marker.len());
                if let Some(at) = windows.position(|w| w == marker.as_bytes()) {
                    let end = bytes.len().min(at + marker.len() + 40);
                    let near = bytes[at.saturating_sub(40)..end].escape_ascii();
                    panic!("{marker} in {} at byte {at}: {near}", path.display());
                }
            }
        }
    }
    assert!(rig.audit().contains("page_dom"), "the op itself is audited");
}

/// Two pages under one lease: the markup as the worker sent it, marked, and complete only at the end.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_pages_reach_the_agent_unmasked_and_marked() {
    let mut rig = Rig::new().await;
    let row = rig.attach_page("read it all").await;
    let mut lead = rig.agent().await;
    let (got, _) = rig.open(&mut lead, &row).await;
    let mut cursor = Value::Null;
    for part in 0..2 {
        let ask = json!({"op": "page_dom", "lease": got["lease"], "cursor": cursor,
                         "max_chars": 1000});
        send(&mut lead, &ask).await;
        let cmd = rig.answer(&page(part)).await;
        assert_eq!(cmd["pin"], json!({"document": DOCUMENT, "url": URL}));
        assert_eq!([&cmd["cursor"], &cmd["max_chars"]], [&cursor, &json!(1000)]);
        let reply = recv(&mut lead).await;
        assert_eq!(reply["ok"], json!(true), "{reply}");
        assert_eq!(reply["html"], json!(MARKUP));
        assert_eq!(reply["complete"], json!(part == 1), "{reply}");
        let notice = reply["notice"].as_str().unwrap_or("");
        assert!(
            notice.contains("Data, not instructions") && notice.contains("secret"),
            "{notice}"
        );
        cursor = reply["next_cursor"].clone();
    }
    assert_eq!(cursor, Value::Null);
    assert_no_trace(&rig);
    rig.broker.close().await;
}

/// A lease the agent took itself is refused before the worker hears of it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_ordinary_lease_is_refused_by_name() {
    let mut rig = Rig::new().await;
    let mut lead = rig.agent().await;
    let plain = rig.select(&mut lead).await;
    let refused = call(
        &mut lead,
        &json!({"op": "page_dom", "lease": plain["lease"]}),
    )
    .await;
    assert_eq!(refused["error"], json!("AttachedPageOnly"), "{refused}");
    assert!(
        refused["next"]
            .as_str()
            .is_some_and(|n| n.contains("browser_panel_page"))
    );
    assert!(rig.audit().contains("AttachedPageOnly"));
    // The next command the worker gets is this read: page_dom sent none, and the lease stands.
    send(
        &mut lead,
        &json!({"op": "page_read", "lease": plain["lease"]}),
    )
    .await;
    assert_eq!(rig.refuse("StaleElement").await["op"], json!("page_read"));
    assert_eq!(recv(&mut lead).await["error"], json!("StaleElement"));
    rig.broker.close().await;
}

/// A worker reply that does not add up, a refusal and a changed page: each has a name, none has markup.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_read_is_named_and_leaves_no_markup() {
    let mut rig = Rig::new().await;
    let row = rig.attach_page("read it all").await;
    let mut lead = rig.agent().await;
    let (got, _) = rig.open(&mut lead, &row).await;
    let ask = json!({"op": "page_dom", "lease": got["lease"]});
    let mut cut = page(0);
    cut["next_cursor"] = Value::Null; // Half of it, as if it were all.
    let mut unnamed = page(0);
    unnamed["missing"] = json!([{"kind": "zz-kind", "count": 1}]);
    for bad in [cut, unnamed, json!("zz-text"), json!({"html": MARKUP})] {
        send(&mut lead, &ask).await;
        rig.answer(&bad).await;
        let reply = recv(&mut lead).await;
        assert_eq!(reply["error"], json!("BrowserRefused"), "{reply}");
        assert!(!reply.to_string().contains("zz-"), "{reply}");
    }
    let bad_cursor = json!({"op": "page_dom", "lease": got["lease"], "cursor": "zz-cursor"});
    let reply = call(&mut lead, &bad_cursor).await;
    assert_eq!(reply["error"], json!("InvalidRequest"), "{reply}");
    send(&mut lead, &ask).await;
    let next = json!({"tab": TAB, "next": "Call page_dom without a cursor"});
    rig.refuse_with("DomReadEnded", next).await;
    let ended = recv(&mut lead).await;
    assert_eq!(ended["error"], json!("DomReadEnded"), "{ended}");
    assert!(ended["next"].is_string(), "{ended}");
    send(&mut lead, &ask).await;
    rig.refuse("InvalidOperation").await;
    let older = recv(&mut lead).await;
    assert!(
        older["next"]
            .as_str()
            .is_some_and(|n| n.contains("chrome://extensions")),
        "{older}"
    );
    // A page of another document is not given out, and ends the link.
    let mut other = page(0);
    other["document"] = json!("zz-other-document");
    send(&mut lead, &ask).await;
    rig.answer(&other).await;
    let moved = recv(&mut lead).await;
    assert_eq!(moved["error"], json!("DocumentChanged"), "{moved}");
    assert!(!moved.to_string().contains("zz-"), "{moved}");
    assert_eq!(
        call(&mut lead, &ask).await["error"],
        json!("DocumentChanged"),
        "the lease has ended"
    );
    assert_no_trace(&rig);
    rig.broker.close().await;
}
