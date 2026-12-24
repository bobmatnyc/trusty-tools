//! `Sources.verify`: locate one cited owner turn and check the quote against it (#12283).
//!
//! Why: a source counts only when the turn it names exists, is the owner's,
//! holds the quoted words and carries the cited time (DOC-87 steps 1-6).
//! What: [`verify`] returns `{state, at, by[, step, why]}` for `claude:`
//! (a transcript line by uuid, or a queued command's `source_uuid`),
//! `codex:` (an MCP inbox row from Codex), `dash:` (an answered item, live
//! or pruned, whose id AND answered time match; or an owner page action on
//! an instruction) and `palace:` (never checkable). A cited file that
//! vanished turns a verified source `unavailable`, not `unverified`.
//! Test: `instructions_steps_match_python_goldens` (the `create` refusals, `check`).

use std::path::Path;

use serde_json::{Map, Value};

use super::cite::{Ref, Trust, owner_turn, parse_ref, quote_in_turn, quote_sha256, ts_equal};
use super::{Ctx, dict, is_code, s, text};
use crate::pyjson_load::{PyValue, loads};
use crate::pystr::py_repr;
use crate::pyval::{get, py_str, truthy};
use crate::secondary::sender::Guarded;

/// A transcript line and the guarded lines of its file (#13875).
type CitedLine = (Map<String, Value>, Guarded);

/// The transcript line with `uuid` (or a queued command's `source_uuid`) in
/// `<transcripts>/*/<session>.jsonl` with its file's guarded lines (#13875), and
/// whether any such file exists.
fn claude(transcripts: &str, session: &str, uuid: &str) -> (Option<CitedLine>, bool) {
    let mut dirs: Vec<_> = std::fs::read_dir(transcripts)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path().join(format!("{session}.jsonl")))
        .filter(|p| p.is_file())
        .collect();
    dirs.sort();
    for path in &dirs {
        let Ok(bytes) = std::fs::read(path) else {
            continue;
        };
        for raw in bytes.split_inclusive(|b| *b == b'\n') {
            if !raw.windows(uuid.len()).any(|w| w == uuid.as_bytes()) {
                continue;
            }
            let Ok(Value::Object(d)) = serde_json::from_slice::<Value>(raw) else {
                continue;
            };
            let source = d
                .get("attachment")
                .and_then(|a| a.get("source_uuid"))
                .and_then(Value::as_str);
            if d.get("uuid").and_then(Value::as_str) == Some(uuid) || source == Some(uuid) {
                return (Some((d, Guarded::scan(&bytes))), true);
            }
        }
    }
    (None, !dirs.is_empty())
}

/// The inbox row with `id`, and whether the inbox could be read.
fn codex(inbox: &str, id: &str) -> (Option<PyValue>, bool) {
    let Ok(body) = std::fs::read_to_string(inbox) else {
        return (None, false);
    };
    for line in body.lines().filter(|l| l.contains(id)) {
        if let Ok(row) = loads(line)
            && text(&row, "id") == id
        {
            return (Some(row), true);
        }
    }
    (None, true)
}

/// The answered item (live, else pruned) whose id and answered time match, and whether the id was seen.
fn dash_item(ctx: &Ctx, item: &str, at: &str) -> (Option<PyValue>, bool) {
    let mut saw = false;
    for coll in ["items", "questions"] {
        let Ok(doc) = ctx.store.get(&s(coll), &s(item)) else {
            continue;
        };
        saw = true;
        if ts_equal(text(&doc.data, "answered_at"), at) {
            return (Some(doc.data), true);
        }
    }
    let needle = format!("\"{item}\"");
    if let Ok(body) = std::fs::read_to_string(ctx.store.prune_log_path()) {
        for line in body.lines().filter(|l| l.contains(&needle)) {
            let Ok(r) = loads(line) else {
                continue;
            };
            if text(&r, "id") == item && matches!(text(&r, "collection"), "items" | "questions") {
                saw = true;
                let data = get(&r, "data").cloned().unwrap_or(PyValue::Null);
                if ts_equal(text(&data, "answered_at"), at) {
                    return (Some(data), true);
                }
            }
        }
    }
    (None, saw)
}

/// The text of an owner page action on instruction `code` at `at`: live, else logged.
fn dash_action(ctx: &Ctx, code: &str, at: &str) -> Option<String> {
    let hit = |a: Option<&PyValue>| {
        let a = a?;
        (get(a, "text").is_some_and(truthy) && ts_equal(text(a, "at"), at))
            .then(|| text(a, "text").to_owned())
    };
    if let Ok(doc) = ctx.store.get(&s("instructions"), &s(code))
        && let Some(t) = hit(get(&doc.data, "owner_action"))
    {
        return Some(t);
    }
    let body = std::fs::read_to_string(&ctx.paths.log).ok()?;
    body.lines()
        .filter(|l| l.contains("\"action\""))
        .filter_map(|l| loads(l).ok())
        .filter(|r| text(r, "code") == code)
        .find_map(|r| hit(get(&r, "action")))
}

/// `Sources.verify(src, prev)`: steps 1-6 for one source.
pub(crate) fn verify(ctx: &Ctx, src: &PyValue, prev: Option<&str>) -> PyValue {
    let at = ctx.now();
    let res = |state: &str, step: Option<(&str, String)>| {
        let mut pairs = vec![
            ("state", s(state)),
            ("at", s(&at)),
            ("by", s("instructions.py")),
        ];
        if let Some((step, why)) = step {
            pairs.push(("step", s(step)));
            pairs.push(("why", PyValue::Str(why)));
        }
        dict(pairs)
    };
    let lost = |step: &str, why: &str| {
        let state = if matches!(prev, Some("verified" | "relayed")) {
            "unavailable"
        } else {
            "unverified"
        };
        res(state, Some((step, why.to_owned())))
    };
    let cite = get(src, "cite").cloned().unwrap_or(PyValue::Null);
    let quote = text(src, "quote");
    if text(src, "quote_sha256") != quote_sha256(quote) {
        let why = "quote_sha256 does not match the stored quote (the quote was edited)";
        return res("unverified", Some(("hash", why.into())));
    }
    let r = text(&cite, "ref");
    let Some(kind) = parse_ref(r) else {
        return res(
            "unverified",
            Some(("locate", format!("unknown ref form {}", py_repr(r)))),
        );
    };
    let quote_fail = |why: String| res("unverified", Some(("quote", why)));
    let cite_ts = text(&cite, "ts");
    let turn_text = match kind {
        Ref::Palace => {
            let why = "palace drawer: not checkable against a transcript (recorded)";
            return res("unverified", Some(("locate", why.into())));
        }
        Ref::Claude(session, uuid) => {
            let (d, had) = claude(&ctx.paths.transcripts, &session, &uuid);
            let Some((d, guarded)) = d else {
                return lost(
                    "locate",
                    if had {
                        "no transcript line with that uuid"
                    } else {
                        "transcript not found"
                    },
                );
            };
            let (body, trust) = match owner_turn(&d, &guarded) {
                Ok(t) => t,
                Err(why) => return res("unverified", Some(("owner_turn", why))),
            };
            let attach = d
                .get("attachment")
                .and_then(|a| a.get("timestamp"))
                .and_then(Value::as_str);
            let ts = d
                .get("timestamp")
                .and_then(Value::as_str)
                .filter(|t| !t.is_empty())
                .or(attach)
                .unwrap_or("");
            if let Err(why) = quote_in_turn(quote, &body) {
                return quote_fail(why);
            }
            if !ts_equal(cite_ts, ts) {
                return res(
                    "unverified",
                    Some(("time", format!("cite.ts {cite_ts} != turn {ts}"))),
                );
            }
            return res(
                if trust == Trust::Relayed {
                    "relayed"
                } else {
                    "verified"
                },
                None,
            );
        }
        Ref::Codex(id) => {
            let (row, had) = codex(&ctx.paths.inbox, &id);
            let Some(row) = row else {
                return lost(
                    "locate",
                    if had {
                        "no inbox row with that id"
                    } else {
                        "inbox not found"
                    },
                );
            };
            let sender = get(&row, "sender").map(py_str).unwrap_or_default();
            if sender.to_lowercase() != "codex" {
                let shown =
                    get(&row, "sender").map_or_else(|| "None".to_owned(), crate::pyval::repr);
                return res(
                    "unverified",
                    Some(("owner_turn", format!("sender is {shown}, not Codex"))),
                );
            }
            if let Err(why) = quote_in_turn(quote, text(&row, "text")) {
                return quote_fail(why);
            }
            if !ts_equal(cite_ts, text(&row, "ts")) {
                let shown = get(&row, "ts").map_or_else(|| "None".to_owned(), py_str);
                return res(
                    "unverified",
                    Some(("time", format!("cite.ts {cite_ts} != message {shown}"))),
                );
            }
            return res("relayed", None);
        }
        Ref::Dash(item, at_ts) if is_code(&item) => match dash_action(ctx, &item, &at_ts) {
            Some(t) => t,
            None => {
                return lost(
                    "locate",
                    "no owner action with that time on the instruction",
                );
            }
        },
        Ref::Dash(item, at_ts) => match dash_item(ctx, &item, &at_ts) {
            (Some(doc), _) => text(&doc, "answer").to_owned(),
            (None, saw) => {
                let why = if saw {
                    format!("{item} exists but with another answered_at (recycled id)")
                } else {
                    format!("no item {item} answered at {at_ts}")
                };
                return res("unverified", Some(("locate", why)));
            }
        },
    };
    match quote_in_turn(quote, &turn_text) {
        Ok(()) => res("verified", None),
        Err(why) => quote_fail(why),
    }
}

/// True when `path` exists as a directory (used by intake).
pub(crate) fn is_dir(path: &str) -> bool {
    Path::new(path).is_dir()
}
