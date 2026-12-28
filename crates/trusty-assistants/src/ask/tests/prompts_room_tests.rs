//! #14051: the ask's wrapped trusty-memory list never shows the `prompts` room.
//!
//! Why: tm's prompt capture writes palace `owner-profile`, room `prompts`, and
//! an own palace bound to it got tm's prompts from the MCP `memory_list`.
//! What: [`crate::ask::memory_read::wrap`] over a fake `memory_list` that
//! honours `room`, `tag` and `limit` as the daemon does and cuts its reply at
//! the daemon's byte ceiling ([`crate::uds_mock::byte_capped`]), and a
//! `palace_list` that lists the own palace.
//! Test: this module IS the test surface.

use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use trusty_code::mcp::composed_name;
use trusty_code::tools::{ToolExecutor, ToolRegistry, ToolResult};

use crate::ask::memory_read::{OwnPalace, READ_FAILED, wrap};
use crate::tools::assistant_memory::daemon::PROMPTS_NOT_LISTED;
use crate::uds_mock::byte_capped;

const MEMORY: &str = "trusty-memory";
/// The own palace: the one tm's prompt capture writes to.
const PALACE: &str = "owner-profile";
/// The own fact, in the default room.
const FACT: &str = "Prefers short replies";

/// A fake `memory_list` over `bulk` + 2 prompts, then one fact; it records
/// every call's arguments. `lookup` replaces its answer to a list
/// naming the `prompts` room when set.
struct Listing {
    calls: Arc<Mutex<Vec<Value>>>,
    bulk: usize,
    lookup: Option<Value>,
}

#[async_trait::async_trait]
impl ToolExecutor for Listing {
    fn name(&self) -> &str {
        "mcp__trusty-memory__memory_list"
    }

    fn schema(&self) -> Value {
        json!({"type": "function", "function": {"name": self.name(), "parameters": {"type": "object"}}})
    }

    async fn execute(&self, args: Value) -> ToolResult {
        self.calls.lock().expect("calls").push(args.clone());
        let room = args["room"].as_str().map(|r| r.trim().to_lowercase());
        if let (Some("prompts"), Some(lookup)) = (room.as_deref(), &self.lookup) {
            return ToolResult::ok(byte_capped(&args, lookup.clone()).to_string());
        }
        let bulk = (0..self.bulk).map(|n| (format!("bulk-{n}"), "prompts", "tm prompt"));
        let rows = bulk.chain([
            ("p-1".to_string(), "prompts", "tm prompt 1"),
            ("p-2".to_string(), "prompts", "tm prompt 2"),
            ("f-1".to_string(), "general", FACT),
        ]);
        let limit = args["limit"].as_u64().unwrap_or(50) as usize;
        let drawers: Vec<Value> = rows
            .filter(|r| room.as_deref().is_none_or(|room| r.1 == room))
            .take(limit)
            .map(|r| json!({"drawer_id": r.0, "content": r.2, "tags": ["prompt-capture"]}))
            .collect();
        let page = json!({"palace": args["palace"], "drawers": drawers, "hide_retired": true});
        // #14051: the real daemon cuts the reply here.
        ToolResult::ok(byte_capped(&args, page).to_string())
    }
}

/// A `palace_list` listing the own palace, so the list is sent (#13892).
struct Palaces;

#[async_trait::async_trait]
impl ToolExecutor for Palaces {
    fn name(&self) -> &str {
        "mcp__trusty-memory__palace_list"
    }

    fn schema(&self) -> Value {
        json!({"type": "function", "function": {"name": self.name(), "parameters": {"type": "object"}}})
    }

    async fn execute(&self, _args: Value) -> ToolResult {
        ToolResult::ok(json!({ "palaces": [PALACE] }).to_string())
    }
}

/// One wrapped `memory_list` of `args`: the result and every call's arguments.
async fn list(args: Value, lookup: Option<Value>) -> (ToolResult, Vec<Value>) {
    list_over(0, args, lookup).await
}

/// [`list`] with `bulk` more prompts, which sort first.
async fn list_over(bulk: usize, args: Value, lookup: Option<Value>) -> (ToolResult, Vec<Value>) {
    let name = composed_name(MEMORY, "memory_list");
    let calls = Arc::new(Mutex::new(Vec::new()));
    let mut scratch = ToolRegistry::new();
    scratch.register(Arc::new(Listing {
        calls: Arc::clone(&calls),
        bulk,
        lookup,
    }));
    scratch.register(Arc::new(Palaces));
    let own = OwnPalace {
        name: PALACE.into(),
        reached: PALACE.into(),
    };
    let (_, wrapped) = wrap(&scratch, vec![name], Ok(own));
    assert_eq!(wrapped.len(), 1);
    let result = wrapped[0].execute(args).await;
    let calls = calls.lock().expect("calls").clone();
    (result, calls)
}

/// The `content` of every drawer `text` lists.
fn listed(text: &str) -> Vec<String> {
    let page: Value = serde_json::from_str(text).unwrap_or_default();
    page["drawers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| r["content"].as_str().map(str::to_string))
        .collect()
}

/// Why: #14051 criterion 1 — whatever tag, wing or limit the model passes,
/// the wrapped list shows the own fact and no captured prompt. The prompts
/// sort first, so a page of one shows the fact only because it was widened.
#[tokio::test]
async fn a_wrapped_list_never_returns_a_prompts_drawer() {
    for args in [
        json!({}),
        json!({ "tag": "prompt-capture" }),
        json!({ "wing": "default" }),
        json!({ "limit": 1 }),
    ] {
        let (result, _) = list(args.clone(), None).await;
        assert!(!result.is_error(), "{args}: {}", result.content());
        assert_eq!(
            listed(result.content()),
            [FACT],
            "{args}: {}",
            result.content()
        );
    }
}

/// Why: #14051 criterion 1 — a wrapped list naming the `prompts` room, in any
/// case or padding, answers nothing with a plain note and calls no tool.
#[tokio::test]
async fn a_wrapped_list_naming_the_prompts_room_returns_nothing() {
    for room in ["prompts", " Prompts "] {
        let (result, calls) = list(json!({ "room": room }), None).await;
        assert!(!result.is_error(), "{room}");
        assert_eq!(result.content(), PROMPTS_NOT_LISTED, "{room}");
        assert!(calls.is_empty(), "{room}: {calls:?}");
    }
}

/// Why: #14051 — a prompts lookup that cannot be read fails closed: the
/// model gets the plain read-failed lead, never an unfiltered list.
#[tokio::test]
async fn a_wrapped_list_with_an_unreadable_lookup_lists_nothing() {
    for lookup in [json!({ "palace": PALACE }), json!({ "drawers": [{}] })] {
        let (result, calls) = list(json!({}), Some(lookup.clone())).await;
        assert!(result.is_error(), "{lookup}: {}", result.content());
        assert_eq!(result.content(), READ_FAILED, "{lookup}");
        assert_eq!(calls.len(), 1, "the list was sent: {calls:?}");
    }
}

/// Why: #14051 — a prompts room past the old 10,000-drawer lookup cap still
/// lets the wrapped list run, and its prompts stay out of the page.
#[tokio::test]
async fn a_wrapped_list_of_a_prompts_room_past_ten_thousand_still_lists() {
    let mut rows: Vec<Value> = (0..10_000)
        .map(|n| json!({ "drawer_id": format!("bulk-{n}") }))
        .collect();
    rows.extend([json!({ "drawer_id": "p-1" }), json!({ "drawer_id": "p-2" })]);
    let (result, calls) = list(json!({}), Some(json!({ "drawers": rows }))).await;
    assert!(!result.is_error(), "{}", result.content());
    assert_eq!(listed(result.content()), [FACT]);
    assert_eq!(calls.len(), 2, "{} calls", calls.len());
}

/// Why: #14051 — with 7,000 prompts the lookup and the list both pass the
/// daemon's byte ceiling; the wrapped list still shows the own fact and no
/// prompt, also when the model asks for the ceiling (`full: false`).
#[tokio::test]
async fn a_wrapped_list_past_the_reply_ceiling_shows_the_own_fact_only() {
    for args in [json!({}), json!({ "full": false, "max_bytes": 2_000 })] {
        let (result, _) = list_over(7_000, args.clone(), None).await;
        assert!(!result.is_error(), "{args}: {}", result.content());
        assert_eq!(listed(result.content()), [FACT], "{args}");
    }
}

/// Why: #14051 — a prompts lookup the server says it cut is a failed read: the
/// model gets the plain read-failed lead and the list is never sent.
#[tokio::test]
async fn a_wrapped_list_on_a_cut_lookup_lists_nothing() {
    let cut = json!({
        "drawers": [{ "drawer_id": "p-1" }],
        "truncated": true, "returned": 1, "withheld": 1,
    });
    let (result, calls) = list(json!({}), Some(cut)).await;
    assert!(result.is_error(), "{}", result.content());
    assert_eq!(result.content(), READ_FAILED);
    assert_eq!(calls.len(), 1, "the list was sent: {calls:?}");
}
