//! The arguments a page op sends the worker, and what the optional ones default to.
//!
//! Why: split from `pages_ops.rs` to keep it under the 500-SLOC cap (#14053).
//! What: [`defaults`] names the optional controls of an op, which `pages::controls`
//! fills and checks (moved here for the same cap, #14815). [`action`] turns a
//! validated action request into the worker command's fields after `id`, `op`, `email` and `grant`, in contract order.
//! Test: `page_ops_replay_byte_identically`,
//! `page_replace_text_relays_its_result_and_its_damage_report` in
//! `tests/parity_pages.rs`.

use crate::pages::{self, HISTORY};
use crate::pyjson::Json;
use crate::refusal::Refusal;

/// The optional controls of `op` with their defaults, in contract order.
pub(crate) fn defaults(op: &str) -> Vec<(&'static str, Json)> {
    match op {
        "page_read" => vec![
            ("scope_ref", Json::Null),
            ("max_chars", Json::Int(50000)),
            ("viewport_only", Json::Bool(false)),
            ("include_text", Json::Bool(false)),
            ("attributes", Json::Bool(false)),
        ],
        "page_find" => vec![
            ("role", Json::Null),
            ("name", Json::Null),
            ("text", Json::Null),
            ("within_ref", Json::Null),
            ("limit", Json::Int(10)),
            ("attributes", Json::Bool(false)), // #12777
        ],
        "page_click" => vec![("dialog", Json::from("dismiss"))],
        "page_replace_text" => vec![("occurrence", Json::Null)], // #14053
        "close_orphans" => vec![("tabs", Json::Null)],
        "page_timing" => crate::pages_timing::defaults(), // #13486
        "page_capture_network" => crate::pages_netcap::defaults(), // #13580
        crate::pages_console::OP => crate::pages_console::defaults(), // #11213
        crate::pages_dom::OP => crate::pages_dom::defaults(), // #14814
        _ => Vec::new(),
    }
}

/// The worker fields of action `op` on `tab`, whose lease holds `document`.
///
/// Why: the worker refuses a command with any missing or extra field. What:
/// `page_navigate` sends the URL and a history op the tab alone; every other
/// action sends `document`, `ref` and its own fields.
/// Test: `page_ops_replay_byte_identically`.
pub(crate) fn action(
    op: &str,
    request: &Json,
    tab: i64,
    document: Option<&str>,
) -> Result<Vec<(&'static str, Json)>, Refusal> {
    let field = |k: &str| request.get(k).cloned().unwrap_or(Json::Null);
    let mut args = vec![("tab", Json::Int(tab))];
    if op == "page_navigate" {
        args.push(("url", field("url")));
    } else if !HISTORY.contains(&op) {
        let document = document.map_or(Json::Null, Json::from);
        args.extend([("document", document), ("ref", field("ref"))]);
        match op {
            "page_click" => args.extend(pages::controls(request)?),
            "page_type" => args.push(("text", field("text"))),
            // #14053: `occurrence` is its one control.
            "page_replace_text" => {
                args.extend([("find", field("find")), ("replace", field("replace"))]);
                args.extend(pages::controls(request)?);
            }
            "page_scroll" => args.extend([("to", field("to")), ("wait_ms", field("wait_ms"))]),
            "page_upload" => args.push(("files", field("files"))),
            "page_press" => args.extend([("key", field("key")), ("modifiers", field("modifiers"))]),
            "page_select" => args.push(("value", field("value"))),
            "page_drag" => args.push(("target", field("target"))),
            _ => {}
        }
    }
    Ok(args)
}
