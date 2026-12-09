//! `chat_thread.py`, transcript half: Claude Code transcript lines to chat
//! events, and the reply's `il` card and suggestion fences.
//!
//! Why: the delivery loop attaches a session's replies from its transcript,
//! and every reply shows its ```` ```il ```` block as a card and its
//! ```` ```suggestions ```` as chips; the text shown carries neither fence.
//! What: [`parse_transcript`], [`parse_block`], [`parse_suggestions`],
//! [`strip_blocks`], [`strip_reminders`] and [`cross_tags`] (the
//! `<cross-session-message ...>` tag). Pure over their inputs.
//! Not ported, no live caller (only the superseded `chat-serve.py`):
//! `ids_in`, `event_ids`, `aliases_from_ledger`, `build_threads`,
//! `thread_order`, `attach_metrics`, `orgs_from_text`.
//! Not ported, RENDERING (waits for the rendering decision): `segments`,
//! `il_segments`, `event_segments`, `render_text`, `render_il`,
//! `render_event`. Their `DEFAULT_ORGS` repo-to-owner table is rig data and
//! must arrive as configuration, not a constant. // See #12025 S0
//! Test: `chat_transcript_matches_python`.

use std::collections::{HashMap, HashSet};

use serde_json::{Value, json};

use super::rx::{at, chars, find, st};
use super::{get_str, obj, py_str, truthy};
use crate::pystr::{is_digit, is_space, is_word, splitlines, strip};

/// Suggestions kept per reply, and characters per suggestion.
pub const SUGGEST_MAX: usize = 8;
pub const SUGGEST_LEN: usize = 300;
const CROSS_OPEN: &str = "<cross-session-message";
const CROSS_CLOSE: &str = "</cross-session-message>";

/// `REMINDER.sub("", text)`: every `<system-reminder>...</system-reminder>` cut.
pub fn strip_reminders(text: &str) -> String {
    super::rx::cut_spans(text, "<system-reminder>", "</system-reminder>")
}

/// The bodies of every `` ```<tag>[ \t]*\n(.*?)``` `` fence, with their spans.
/// `plural` admits one optional `s` after the tag (`suggestions?`).
fn fences(c: &[char], tag: &str, plural: bool) -> Vec<(usize, usize, String)> {
    let open = format!("```{tag}");
    let (mut out, mut i) = (Vec::new(), 0);
    while i < c.len() {
        if at(c, i, &open) {
            let mut j = i + open.chars().count();
            if plural && c.get(j) == Some(&'s') && fence_body_start(c, j + 1).is_some() {
                j += 1;
            }
            if let Some(b) = fence_body_start(c, j)
                && let Some(e) = find(c, b, "```")
            {
                out.push((i, e + 3, st(&c[b..e])));
                i = e + 3;
                continue;
            }
        }
        i += 1;
    }
    out
}

/// `[ \t]*\n` at `j`: the index after the newline.
fn fence_body_start(c: &[char], mut j: usize) -> Option<usize> {
    while matches!(c.get(j), Some(' ' | '\t')) {
        j += 1;
    }
    (c.get(j) == Some(&'\n')).then_some(j + 1)
}

fn cut_fences(text: &str, tag: &str, plural: bool) -> String {
    let c = chars(text);
    let (mut out, mut last) = (String::new(), 0);
    for (s, e, _) in fences(&c, tag, plural) {
        out.push_str(&st(&c[last..s]));
        last = e;
    }
    out + &st(&c[last..])
}

/// The fields of the LAST ```` ```il ```` fence as `(field, value)`, or `None`.
pub fn parse_block(text: &str) -> Option<Vec<(String, String)>> {
    let body = fences(&chars(text), "il", false).pop()?.2;
    Some(
        splitlines(&body)
            .into_iter()
            .filter(|ln| !strip(ln).is_empty())
            .map(|ln| match ln.split_once(':') {
                Some((k, v)) => (strip(k).to_owned(), strip(v).to_owned()),
                None => ("?".to_owned(), strip(ln).to_owned()),
            })
            .collect(),
    )
}

/// `SUGGEST_BULLET.sub("", s)`: `^(?:[-*•]|\d{1,2}[.)])\s+` cut.
fn drop_bullet(s: &str) -> String {
    let c = chars(s);
    let mut j = match c.first() {
        Some('-' | '*' | '•') => 1,
        Some(x) if is_digit(*x) => {
            let n = if c.get(1).is_some_and(|y| is_digit(*y)) {
                2
            } else {
                1
            };
            if !matches!(c.get(n), Some('.' | ')')) {
                return s.to_owned();
            }
            n + 1
        }
        _ => return s.to_owned(),
    };
    let start = j;
    while c.get(j).is_some_and(|x| is_space(*x)) {
        j += 1;
    }
    if j == start {
        s.to_owned()
    } else {
        st(&c[j..])
    }
}

/// The suggestion lines of every ```` ```suggestions ```` fence (bullet or
/// number dropped), then the il block's `suggest:` field split on `|`;
/// blanks and repeats dropped, at most [`SUGGEST_MAX`] of [`SUGGEST_LEN`].
pub fn parse_suggestions(text: &str, il: Option<&[(String, String)]>) -> Vec<String> {
    let mut items: Vec<String> = Vec::new();
    for (_, _, body) in fences(&chars(text), "suggestion", true) {
        items.extend(
            splitlines(&body)
                .into_iter()
                .map(|ln| drop_bullet(strip(ln))),
        );
    }
    for (k, v) in il.unwrap_or_default() {
        if k == "suggest" {
            items.extend(v.split('|').map(|x| strip(x).to_owned()));
        }
    }
    let mut out: Vec<String> = Vec::new();
    for x in items {
        let x = super::head(strip(&x), SUGGEST_LEN).to_owned();
        if !x.is_empty() && !out.contains(&x) {
            out.push(x);
        }
    }
    out.truncate(SUGGEST_MAX);
    out
}

/// Reply text without its ```` ```il ```` and ```` ```suggestions ```` fences.
pub fn strip_blocks(text: &str) -> String {
    strip(&cut_fences(
        &cut_fences(text, "il", false),
        "suggestion",
        true,
    ))
    .to_owned()
}

/// `ATTR.findall`: `([\w-]+)="([^"]*)"` pairs, the last of a name winning.
pub fn attrs(s: &str) -> HashMap<String, String> {
    let c = chars(s);
    let (mut out, mut i) = (HashMap::new(), 0);
    while i < c.len() {
        let n = c[i..]
            .iter()
            .take_while(|x| is_word(**x) || **x == '-')
            .count();
        if n > 0
            && at(&c, i + n, "=\"")
            && let Some(q) = (i + n + 2..c.len()).find(|&k| c[k] == '"')
        {
            out.insert(st(&c[i..i + n]), st(&c[i + n + 2..q]));
            i = q + 1;
            continue;
        }
        i += if n > 0 { n } else { 1 };
    }
    out
}

/// `CROSS.finditer`: `(attribute text, body)` of every
/// `<cross-session-message ...>body` up to its closing tag or the end (`$`).
pub fn cross_tags(text: &str) -> Vec<(String, String)> {
    let c = chars(text);
    let (mut out, mut i) = (Vec::new(), 0);
    while let Some(s) = find(&c, i, CROSS_OPEN) {
        let a = s + CROSS_OPEN.chars().count();
        let Some(gt) = (a..c.len()).find(|&k| c[k] == '>') else {
            break;
        };
        let b = gt + 1;
        let nl_end = (c.last() == Some(&'\n')).then(|| c.len() - 1);
        let close = find(&c, b, CROSS_CLOSE);
        let (body_end, end) = match (close, nl_end) {
            (Some(k), Some(n)) if n >= b && n < k => (n, n),
            (Some(k), _) => (k, k + CROSS_CLOSE.chars().count()),
            (None, Some(n)) if n >= b => (n, n),
            (None, _) => (c.len(), c.len()),
        };
        out.push((st(&c[a..gt]), st(&c[b..body_end])));
        i = end.max(s + 1);
    }
    out
}

/// `[(to, text, via)]` relayed by one assistant `tool_use` block.
fn relays(block: &Value, ts: &str) -> Vec<(String, String, &'static str)> {
    let name = get_str(block, "name").unwrap_or("");
    let empty = json!({});
    let inp = block
        .get("input")
        .filter(|v| truthy(Some(v)))
        .unwrap_or(&empty);
    let hhmm = if ts.is_empty() {
        String::new()
    } else {
        format!("{}Z", super::slice(ts, 11, 16))
    };
    if name == "Bash" {
        return relay_sh(get_str(inp, "command").unwrap_or(""))
            .into_iter()
            .map(|(to, text)| {
                (
                    to,
                    text.replace("\\\"", "\"").replace("$N", &hhmm),
                    "relay.sh",
                )
            })
            .collect();
    }
    if name == "SendMessage" && truthy(inp.get("message")) {
        let to = inp.get("to").map(py_str).unwrap_or_default();
        return vec![(
            to,
            inp.get("message").map(py_str).unwrap_or_default(),
            "SendMessage",
        )];
    }
    if name.ends_with("architect_send") && truthy(inp.get("text")) {
        return vec![(
            "tm-architect".to_owned(),
            inp.get("text").map(py_str).unwrap_or_default(),
            "architect_send",
        )];
    }
    Vec::new()
}

/// `RELAY_SH.finditer`: `scripts/relay\.sh\s+(\S+)\s+"((?:[^"\\]|\\.)*)"`.
/// #12897: plus leading `--no-task` / `--owner` flags, skipped before the
/// session (`relay_sh_flags_are_never_the_session` in `tests/chat_parity.rs`).
fn relay_sh(cmd: &str) -> Vec<(String, String)> {
    let c = chars(cmd);
    let (mut out, mut i) = (Vec::new(), 0);
    while let Some(s) = find(&c, i, "scripts/relay.sh") {
        i = s + 1;
        let mut j = s + 16;
        let sp = |j: &mut usize| {
            let st0 = *j;
            while c.get(*j).is_some_and(|x| is_space(*x)) {
                *j += 1;
            }
            *j > st0
        };
        if !sp(&mut j) {
            continue;
        }
        // #12897: relay.sh's leading flags are never the session name.
        let mut to;
        loop {
            let t0 = j;
            while c.get(j).is_some_and(|x| !is_space(*x)) {
                j += 1;
            }
            to = st(&c[t0..j]);
            if !matches!(to.as_str(), "--no-task" | "--owner") {
                break;
            }
            if !sp(&mut j) {
                break;
            }
        }
        if !sp(&mut j) || c.get(j) != Some(&'"') {
            continue;
        }
        let b = j + 1;
        let mut k = b;
        while k < c.len() && c[k] != '"' {
            k += if c[k] == '\\' {
                if k + 1 < c.len() { 2 } else { break }
            } else {
                1
            };
        }
        if c.get(k) == Some(&'"') {
            out.push((to, st(&c[b..k])));
            i = k + 1;
        }
    }
    out
}

/// `_text_of`: a message content's text blocks joined by newlines.
pub(crate) fn text_of(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(a)) => a
            .iter()
            .filter(|b| get_str(b, "type") == Some("text"))
            .map(|b| get_str(b, "text").unwrap_or("").to_owned())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn is_owner(text: &str, rec: &Value) -> bool {
    if truthy(rec.get("isMeta")) || truthy(rec.get("isSidechain")) {
        return false;
    }
    let t = strip_reminders(text);
    let t = strip(&t);
    !t.is_empty() && !t.starts_with('<') && !t.starts_with("Stop hook feedback")
}

/// The il fields as JSON pairs (`[[k, v], ...]`, Python's tuples).
pub(crate) fn il_json(il: &[(String, String)]) -> Value {
    Value::Array(il.iter().map(|(k, v)| json!([k, v])).collect())
}

/// Transcript JSONL lines to events in file order: `{uuid, ts, kind: owner |
/// assistant | relay | cross, text, il?, suggest?, to?, frm?, via?}`.
/// Malformed lines are skipped; a repeated uuid is read once.
pub fn parse_transcript<S: AsRef<str>>(lines: &[S]) -> Vec<Value> {
    let (mut events, mut seen, mut uds) = (Vec::new(), HashSet::new(), HashMap::new());
    for (n, line) in lines.iter().enumerate() {
        let Ok(rec) = serde_json::from_str::<Value>(line.as_ref()) else {
            continue;
        };
        let kind = get_str(&rec, "type");
        if !rec.is_object() || !matches!(kind, Some("user" | "assistant")) {
            continue;
        }
        let uid = match rec.get("uuid") {
            v if truthy(v) => v.map(py_str).unwrap_or_default(),
            _ => format!("line{n}"),
        };
        if !seen.insert(uid.clone()) {
            continue;
        }
        let ts_val = rec.get("timestamp").cloned().unwrap_or_else(|| json!(""));
        let ts = ts_val.as_str().unwrap_or("").to_owned();
        let content = rec
            .get("message")
            .filter(|m| truthy(Some(m)))
            .and_then(|m| m.get("content"));
        if kind == Some("user") {
            let text = text_of(content);
            if text.contains(CROSS_OPEN) {
                for (i, (a, body)) in cross_tags(&text).into_iter().enumerate() {
                    let ab = attrs(&a);
                    let frm = ab
                        .get("from-name")
                        .filter(|s| !s.is_empty())
                        .or_else(|| ab.get("from"))
                        .cloned()
                        .unwrap_or_default();
                    if let (Some(f), Some(fname)) = (ab.get("from"), ab.get("from-name"))
                        && !f.is_empty()
                        && !fname.is_empty()
                    {
                        uds.insert(f.clone(), fname.clone());
                    }
                    events.push(obj(vec![
                        ("uuid", json!(format!("{uid}:{i}"))),
                        ("ts", ts_val.clone()),
                        ("kind", json!("cross")),
                        ("frm", json!(frm)),
                        ("text", json!(strip(&body))),
                    ]));
                }
            } else if is_owner(&text, &rec) {
                let t = strip_reminders(&text);
                events.push(obj(vec![
                    ("uuid", json!(uid)),
                    ("ts", ts_val.clone()),
                    ("kind", json!("owner")),
                    ("text", json!(strip(&t))),
                ]));
            }
            continue;
        }
        let Some(Value::Array(blocks)) = content else {
            continue;
        };
        for (i, b) in blocks.iter().enumerate() {
            match get_str(b, "type") {
                Some("text") if !strip(get_str(b, "text").unwrap_or("")).is_empty() => {
                    let t = get_str(b, "text").unwrap_or("");
                    let mut ev = obj(vec![
                        ("uuid", json!(format!("{uid}:{i}"))),
                        ("ts", ts_val.clone()),
                        ("kind", json!("assistant")),
                        ("text", json!(strip_blocks(t))),
                    ]);
                    let blk = parse_block(t);
                    let sug = parse_suggestions(t, blk.as_deref());
                    if let Some(m) = ev.as_object_mut() {
                        if let Some(blk) = &blk {
                            m.insert("il".to_owned(), il_json(blk));
                        }
                        if !sug.is_empty() {
                            m.insert("suggest".to_owned(), json!(sug));
                        }
                    }
                    events.push(ev);
                }
                Some("tool_use") => {
                    for (j, (to, text, via)) in relays(b, &ts).into_iter().enumerate() {
                        events.push(obj(vec![
                            ("uuid", json!(format!("{uid}:{i}:{j}"))),
                            ("ts", ts_val.clone()),
                            ("kind", json!("relay")),
                            ("to", json!(to)),
                            ("text", json!(text)),
                            ("via", json!(via)),
                        ]));
                    }
                }
                _ => {}
            }
        }
    }
    for ev in &mut events {
        let to = get_str(ev, "to").and_then(|t| uds.get(t)).cloned();
        if get_str(ev, "kind") == Some("relay")
            && let (Some(name), Some(m)) = (to, ev.as_object_mut())
        {
            m.insert("to".to_owned(), json!(name));
        }
    }
    events
}
