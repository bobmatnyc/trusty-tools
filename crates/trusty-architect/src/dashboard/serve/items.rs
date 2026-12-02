//! The items list rules of `GET /api/items`: open-only, per-view lists and
//! the list revision.
//!
//! Why: the page loads one list per view (decisions, blockers, tasks,
//! history) and revalidates with an ETag built from the ids, versions and
//! computed fields, so a repeat poll costs a 304 (ar-T9n, ar-Tac).
//! What: [`is_open_item`], [`item_kind`], [`in_item_view`], [`rev_of`].
//! Test: `store-list-*` cases in `tests/dashboard_serve_parity.rs`.

use crate::pyjson_load::PyValue;
use crate::pyval::get;

/// `CLOSED_STATUSES`.
const CLOSED: [&str; 5] = ["done", "cancelled", "wont_do", "closed", "relayed"];

/// `ITEM_VIEWS`: view name to kind letter.
pub(crate) const ITEM_VIEWS: [(&str, &str); 3] =
    [("decisions", "D"), ("blockers", "A"), ("tasks", "T")];

fn str_of<'a>(d: &'a PyValue, k: &str) -> Option<&'a str> {
    match get(d, k) {
        Some(PyValue::Str(s)) => Some(s),
        _ => None,
    }
}

/// `is_open_item(data)`: starred, or not closed, or an answer not yet relayed.
pub(crate) fn is_open_item(data: &PyValue) -> bool {
    if get(data, "starred") == Some(&PyValue::Bool(true)) {
        return true;
    }
    match str_of(data, "status") {
        Some(st) if CLOSED.contains(&st) => false,
        Some("answered") => {
            let blank = |s: &str| s.trim().is_empty();
            let relayed = get(data, "relayed") == Some(&PyValue::Bool(true))
                || str_of(data, "relayed").is_some_and(|s| !blank(s))
                || str_of(data, "relayed_at").is_some_and(|s| !blank(s))
                || str_of(data, "answer_note")
                    .is_some_and(|s| s.trim_start().starts_with("Relayed"));
            !relayed
        }
        _ => true,
    }
}

/// `_KIND_ID`: `^([DABT])[0-9a-km-np-z]{2}$`, case-insensitive; the letter.
fn kind_id(id: &str) -> Option<char> {
    let cs: Vec<char> = id.chars().collect();
    if cs.len() != 3 {
        return None;
    }
    let k = cs[0].to_ascii_uppercase();
    let ok = |c: char| {
        let c = c.to_ascii_lowercase();
        c.is_ascii_digit() || (c.is_ascii_lowercase() && c != 'l' && c != 'o')
    };
    (matches!(k, 'D' | 'A' | 'B' | 'T') && ok(cs[1]) && ok(cs[2])).then_some(k)
}

/// `item_kind(data, doc_id)`: D, A or T.
pub(crate) fn item_kind(data: &PyValue, id: &str) -> &'static str {
    if let Some(f) = get(data, "feedback")
        && str_of(f, "status") == Some("new")
    {
        match str_of(f, "to") {
            Some("question") => return "D",
            Some("task") => return "T",
            Some("action") => return "A",
            _ => {}
        }
    }
    if let Some(k) = kind_id(id) {
        return match k {
            'D' => "D",
            'T' => "T",
            _ => "A",
        };
    }
    if str_of(data, "kind") == Some("question") {
        return "D";
    }
    let r_digit = id
        .strip_prefix('R')
        .is_some_and(|r| r.starts_with(|c: char| c.is_ascii_digit()));
    if str_of(data, "kind") == Some("task") || r_digit {
        return "T";
    }
    "A"
}

/// `in_item_view(doc, view)`.
pub(crate) fn in_item_view(data: &PyValue, id: &str, view: &str) -> bool {
    let live = is_open_item(data);
    if view == "history" {
        return !live;
    }
    let want = ITEM_VIEWS.iter().find(|(v, _)| *v == view).map(|(_, k)| *k);
    live && want == Some(item_kind(data, id))
}

/// `rev_of(docs)`: sha1 over `id:version;` per doc.
pub(crate) fn rev_of<'a>(docs: impl Iterator<Item = (&'a str, String)>) -> String {
    let mut text = String::new();
    for (id, v) in docs {
        text.push_str(id);
        text.push(':');
        text.push_str(&v);
        text.push(';');
    }
    crate::sha1::sha1_hex(text.as_bytes())
}
