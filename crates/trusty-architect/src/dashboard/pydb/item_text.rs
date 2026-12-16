//! `dashboard-db.py`'s title and description rule for owner rows (#12294, Architect `b06f75973c`).
//!
//! Why: a decision, blocker or action with no title or no description renders a
//! blank dashboard row (owner ruling 2026-12-10).
//! What: [`check_item_text`] refuses such a write; [`untitled_open_items`] lists
//! the open ones `validate` warns about.
//! Test: `dashboard_db_inline_command_matches_the_freeze_goldens` (`item-text-*`),
//! `dashboard_db_recordings_replay_clean_against_the_port`.

use super::{Ctx, R, has_key, refuse};
use crate::pyjson_load::PyValue;
use crate::pystr::strip;
use crate::pyval::{get, py_str};
use crate::tasks::store_read::PyDoc;

/// `TEXT_KINDS`.
const TEXT_KINDS: [&str; 3] = ["decision", "blocker", "action"];

/// `_text(v)`: a string with a non-blank character.
fn text(v: Option<&PyValue>) -> bool {
    matches!(v, Some(PyValue::Str(t)) if !strip(t).is_empty())
}

/// The item's `kind` when it is one of [`TEXT_KINDS`].
fn text_kind(d: &PyValue) -> Option<&str> {
    match get(d, "kind") {
        Some(PyValue::Str(k)) if TEXT_KINDS.contains(&k.as_str()) => Some(k.as_str()),
        _ => None,
    }
}

/// Why: a decision, blocker or action row with no title or description renders blank.
/// What: `check_item_text(store, op, doc_id, data)`: the written document (on an
/// `update`, the stored one under `data`; a missing one passes) of a text kind needs
/// a non-blank `title` and a non-blank `summary` or `detail`. An `update` checks only
/// the fields it writes, so a legacy untitled item can still be closed.
/// Test: `dashboard_db_inline_command_matches_the_freeze_goldens` (`item-text-*`).
pub(crate) fn check_item_text(ctx: &Ctx, op: &str, id: &PyValue, data: &PyValue) -> R<()> {
    if !matches!(data, PyValue::Dict(_)) {
        return Ok(());
    }
    let update = op == "update";
    let merged = if update {
        match ctx.merged_over("items", id, data)? {
            Some(m) => m,
            None => return Ok(()),
        }
    } else {
        data.clone()
    };
    let Some(kind) = text_kind(&merged) else {
        return Ok(());
    };
    let wrote = |k: &str| !update || has_key(data, k);
    let mut bad = Vec::new();
    if wrote("title") && !text(get(&merged, "title")) {
        bad.push("a non-empty \"title\"");
    }
    if (wrote("summary") || wrote("detail"))
        && !(text(get(&merged, "summary")) || text(get(&merged, "detail")))
    {
        bad.push("a non-empty \"summary\" or \"detail\" (the description)");
    }
    if bad.is_empty() {
        return Ok(());
    }
    refuse(format!(
        "item {}: a {kind} needs {}; without them the dashboard row renders blank",
        py_str(id),
        bad.join(" and ")
    ))
}

/// `untitled_open_items(docs)`: open text-kind items with no title, sorted (report only).
pub(crate) fn untitled_open_items(docs: &[PyDoc]) -> Vec<String> {
    let mut out: Vec<String> = docs
        .iter()
        .filter(|d| text_kind(&d.data).is_some())
        .filter(|d| matches!(get(&d.data, "status"), Some(PyValue::Str(s)) if s == "open"))
        .filter(|d| !text(get(&d.data, "title")))
        .map(|d| d.id.clone())
        .collect();
    out.sort();
    out
}
