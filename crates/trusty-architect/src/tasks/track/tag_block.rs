//! `task_tag.py`'s structured `il` block (DOC-89 v1, #11133): `find_block`,
//! `parse_block` and `parse_handback`, with `_fence_close`, `_check_id`
//! and `_parse_new`.
//!
//! Why: every PM turn and agent hand-back carries one fenced `il` block of
//! `key: value` lines that scripts read directly; a block that breaks the
//! grammar is rejected with its first violation, never repaired, and a
//! block holding a credential is rejected, never masked.
//! What: [`find_block`], [`parse_block`] (`none`, `reject` with the first
//! violation, or the record as the script's dict, key order kept) and
//! [`parse_handback`] (the block when one is fenced, else
//! [`super::tag_pulse::parse_pulse`]). Each regex is a hand matcher; the
//! secret test is [`super::mask_shapes::secret_shape`]. This is not the
//! `il/ilio` block grammar.
//! Source: the bundled `task_tag.py`.
//! Test: `tag_block_matches_python`.
// #12471: W3d3 item b, the structured il block.

use super::mask_shapes::secret_shape;
use super::tag::b34;
use super::tag_pulse::{Parsed, Pulse, parse_pulse};
use crate::il::json::Json;
use crate::pystr::{digit_value, is_digit, is_space, py_repr, rstrip, splitlines, strip};

const REQUIRED: [&str; 5] = ["goal", "task", "done", "pct", "next"];
const SINGLE: [&str; 10] = [
    "goal",
    "task",
    "done",
    "pct",
    "next",
    "est",
    "remaining",
    "open",
    "error",
    "feedback",
];
const REPEAT: [&str; 2] = ["new", "evidence"];
const LINE_MAX: usize = 240;
const DONE_MAX: usize = 200;

/// `parse_block`'s and `parse_handback`'s three answers.
#[derive(Debug, Clone, PartialEq)]
pub enum Handback {
    /// No block (and, for `parse_handback`, no tag line).
    None,
    /// The first violation.
    Reject(String),
    /// The record, keyed as the script's dict.
    Ok(Json),
}

/// `find_block`'s answer: the opening line, the body lines, the error.
pub type Found = (Option<usize>, Option<Vec<String>>, Option<String>);

/// `^(`{3,}|~{3,})[ \t]*il[ \t]*$` on a stripped line: the fence.
fn fence(line: &str) -> Option<(char, usize)> {
    let t: Vec<char> = line.chars().collect();
    let c = *t.first().filter(|c| **c == '`' || **c == '~')?;
    let n = t.iter().take_while(|x| **x == c).count();
    let blank = |x: &&char| **x == ' ' || **x == '\t';
    let mut i = n + t[n..].iter().take_while(blank).count();
    if n < 3 || t.get(i..i + 2) != Some(&['i', 'l']) {
        return None;
    }
    i += 2;
    i += t[i..].iter().take_while(blank).count();
    (i == t.len()).then_some((c, n))
}

/// `_fence_close(fence).match(line)` on a stripped line: the same
/// character, at least as many, then only spaces or tabs.
fn closes(line: &str, (c, n): (char, usize)) -> bool {
    let t: Vec<char> = line.chars().collect();
    let k = t.iter().take_while(|x| **x == c).count();
    k >= n && t[k..].iter().all(|x| *x == ' ' || *x == '\t')
}

/// Why: a hand-back holds at most one closed `il` block.
/// What: `find_block(text)`: the opening line index, the body lines (right
/// stripped), or an error for an unclosed or second block; `(None, None,
/// None)` when no fence opens.
/// Test: `tag_block_matches_python`.
pub fn find_block(text: &str) -> Found {
    let lines: Vec<&str> = splitlines(text).into_iter().map(rstrip).collect();
    let mut found: Option<(usize, Vec<String>)> = None;
    let mut i = 0;
    while i < lines.len() {
        let Some(f) = fence(strip(lines[i])) else {
            i += 1;
            continue;
        };
        let Some(j) = (i + 1..lines.len()).find(|k| closes(strip(lines[*k]), f)) else {
            let start = found.map_or(i, |(s, _)| s);
            return (
                Some(start),
                None,
                Some("il block has no closing fence".into()),
            );
        };
        if let Some((s, _)) = found {
            return (Some(s), None, Some("more than one il block".into()));
        }
        found = Some((i, lines[i + 1..j].iter().map(|l| (*l).to_owned()).collect()));
        i = j + 1;
    }
    match found {
        Some((s, body)) => (Some(s), Some(body), None),
        None => (None, None, None),
    }
}

fn ascii_lower(c: char) -> bool {
    c.is_ascii_lowercase()
}

/// `^[a-z][a-z0-9]{1,7}-[GDAT][0-9a-km-np-z]{2}$`, then the kind letter in `letters`.
/// Test: `tag_block_matches_python` (`block.json`), `check_id_takes_base34_and_hex_and_refuses_o_l`.
fn check_id(value: &str, letters: &str, key: &str) -> Option<String> {
    let t: Vec<char> = value.chars().collect();
    let code = t
        .iter()
        .take_while(|c| ascii_lower(**c) || c.is_ascii_digit())
        .count();
    // #11135: base-34 digits (no o, no l); hex ids are a subset and still pass.
    let digit = |c: Option<&char>| c.is_some_and(|c| b34(*c));
    let ok = t.first().is_some_and(|c| ascii_lower(*c))
        && (2..=8).contains(&code)
        && t.len() == code + 4
        && t[code] == '-'
        && letters.contains(t[code + 1])
        && digit(t.get(code + 2))
        && digit(t.get(code + 3));
    if ok {
        return None;
    }
    let want = letters
        .chars()
        .map(String::from)
        .collect::<Vec<_>>()
        .join("|");
    Some(format!(
        "{key}: bad id {} (want <code>-<{want}><b34x2>, code [a-z][a-z0-9]{{1,7}})",
        py_repr(value)
    ))
}

/// One `new:` value's parts: the type, the title, and `(opts|decided, value)`.
type NewParts = (char, String, Option<(&'static str, String)>);

/// `^(?P<type>[DA]) (?P<title>[^|]+?)(?: \| (?P<k>opts|decided): (?P<v>.+))?$`:
/// `(type, title, (k, v))`; the lazy title stops at the first place the rest matches.
fn new_re(value: &str) -> Option<NewParts> {
    let t: Vec<char> = value.chars().collect();
    let kind = *t.first().filter(|c| **c == 'D' || **c == 'A')?;
    if t.get(1) != Some(&' ') {
        return None;
    }
    let mut e = 3;
    while e <= t.len() {
        if t[e - 1] == '|' {
            return None;
        }
        let title: String = t[2..e].iter().collect();
        for k in ["opts", "decided"] {
            let head: Vec<char> = format!(" | {k}: ").chars().collect();
            if t[e..].starts_with(&head) && t.len() > e + head.len() {
                return Some((kind, title, Some((k, t[e + head.len()..].iter().collect()))));
            }
        }
        if e == t.len() {
            return Some((kind, title, None));
        }
        e += 1;
    }
    None
}

/// `_parse_new(value)`: the item, or the reason.
fn parse_new(value: &str) -> Result<Json, String> {
    let Some((kind, title, rest)) = new_re(value) else {
        return Err(
            "new: want 'D|A <title> | opts: a*; b' or 'D <title> | decided: <option> @ <cite>'"
                .into(),
        );
    };
    let mut opts = Vec::new();
    let mut decided = Json::Null;
    match rest {
        Some(("opts", v)) => {
            let raw: Vec<&str> = v.split(';').map(strip).collect();
            if raw.iter().any(|o| o.is_empty() || *o == "*") {
                return Err("new: an empty option in opts".into());
            }
            for o in raw {
                let l = rstrip(o.trim_end_matches('*'));
                opts.push(Json::Obj(vec![
                    ("l".into(), l.into()),
                    ("rec".into(), Json::Bool(o.ends_with('*'))),
                ]));
            }
            if opts
                .iter()
                .filter(|o| o.get("rec") == Some(&Json::Bool(true)))
                .count()
                > 1
            {
                return Err("new: more than one recommended option (*)".into());
            }
        }
        Some((_, v)) => decided = strip(&v).into(),
        None => {}
    }
    Ok(Json::Obj(vec![
        ("type".into(), kind.to_string().into()),
        ("title".into(), strip(&title).into()),
        ("opts".into(), Json::Arr(opts)),
        ("decided".into(), decided),
    ]))
}

/// `[\x00-\x1f\x7f-\x9f]`.
fn ctrl(c: char) -> bool {
    matches!(u32::from(c), 0..=0x1f | 0x7f..=0x9f)
}

/// `^([a-z]+): (.+)$`.
fn key_value(line: &str) -> Option<(&str, &str)> {
    let n = line.chars().take_while(|c| ascii_lower(*c)).count();
    let rest = line.get(n..)?.strip_prefix(": ")?;
    (n > 0 && !rest.is_empty()).then(|| (&line[..n], rest))
}

/// `re.fullmatch(r"\d{m,n}", s)`.
fn digits(s: &str, lo: usize, hi: usize) -> bool {
    let n = s.chars().count();
    (lo..=hi).contains(&n) && s.chars().all(is_digit)
}

fn int(s: &str) -> i64 {
    s.chars()
        .filter_map(digit_value)
        .fold(0, |a, d| a * 10 + i64::from(d))
}

/// One value's grammar check after the secret test.
fn check(key: &str, value: &str) -> Result<Option<Json>, String> {
    let bad = match key {
        "done" if value.chars().count() > DONE_MAX => Some(format!(
            "done is {} characters (max {DONE_MAX})",
            value.chars().count()
        )),
        "goal" => check_id(value, "G", "goal"),
        "task" => {
            let (tid, stamp) = value
                .split_once('@')
                .map_or((value, None), |(a, b)| (a, Some(b)));
            check_id(tid, "T", "task").or_else(|| {
                (!stamp.is_some_and(|s| digits(s, 4, 4)))
                    .then(|| format!("task: want <id>@MMDD, got {}", py_repr(value)))
            })
        }
        "pct" => (!(digits(value, 1, 3) && int(value) <= 100))
            .then(|| format!("pct must be an integer 0-100, got {}", py_repr(value))),
        "open" => value
            .split(is_space)
            .filter(|i| !i.is_empty())
            .find_map(|i| check_id(i, "DA", "open")),
        "new" => return parse_new(value).map(Some),
        _ => None,
    };
    bad.map_or(Ok(None), Err)
}

/// Why: DOC-89 v1: the one fenced `il` block, read directly, rejected on
/// the first violation.
/// What: `parse_block(text)`: the checks in the script's line order, then
/// a missing required key; the record carries `parse_pulse`'s fields plus
/// `source`, `goal`, `next`, `open`, `new`, `evidence`, `error` and
/// `feedback`. `pct` out of range is rejected, never clamped.
/// Test: `tag_block_matches_python`.
pub fn parse_block(text: &str) -> Handback {
    let (start, body, err) = find_block(text);
    if start.is_none() {
        return Handback::None;
    }
    if let Some(e) = err {
        return Handback::Reject(e);
    }
    let body = body.unwrap_or_default();
    let mut seen: Vec<(String, Json)> = Vec::new();
    for (n, line) in body.iter().enumerate().map(|(i, l)| (i + 1, l)) {
        if strip(line).is_empty() {
            continue;
        }
        let reject = |m: String| Handback::Reject(format!("line {n}: {m}"));
        if line.chars().any(ctrl) {
            return reject("control character (C0, C1 or ESC); remove it".into());
        }
        let Some((key, raw)) = key_value(line) else {
            return reject("not 'key: value' (key, colon, one space)".into());
        };
        let value = strip(raw);
        let single = SINGLE.contains(&key);
        if !single && !REPEAT.contains(&key) {
            return reject(format!("unknown key {}", py_repr(key)));
        }
        if single && seen.iter().any(|(k, _)| k == key) {
            return reject(format!("repeated key {}", py_repr(key)));
        }
        let len = line.chars().count();
        if len > LINE_MAX {
            return reject(format!("{key} is {len} characters (max {LINE_MAX})"));
        }
        if value.is_empty() {
            return reject(format!("{key} is empty"));
        }
        if let Some(shape) = secret_shape(value) {
            return reject(format!(
                "{key} holds a secret-shaped span ({shape}); remove it, never mask it"
            ));
        }
        let stored = match check(key, value) {
            Err(bad) => return reject(bad),
            Ok(item) => item.unwrap_or_else(|| value.into()),
        };
        if single {
            seen.push((key.to_owned(), stored));
        } else if let Some((_, Json::Arr(a))) = seen.iter_mut().find(|(k, _)| k == key) {
            a.push(stored);
        } else {
            seen.push((key.to_owned(), Json::Arr(vec![stored])));
        }
    }
    let get = |k: &str| seen.iter().find(|(x, _)| x == k).map(|(_, v)| v.clone());
    if let Some(m) = REQUIRED.iter().find(|k| get(k).is_none()) {
        return Handback::Reject(format!("missing required key {}", py_repr(m)));
    }
    record(&body, &get)
}

/// The `ok` record of a block whose required keys are all present.
fn record(body: &[String], get: &dyn Fn(&str) -> Option<Json>) -> Handback {
    let s = |k: &str| get(k).map_or_else(String::new, |v| v.py_str());
    let task = s("task");
    let (tid, stamp) = task.split_once('@').unwrap_or((&task, ""));
    let open: Vec<Json> = s("open")
        .split(is_space)
        .filter(|w| !w.is_empty())
        .map(Json::from)
        .collect();
    let line = body
        .iter()
        .filter(|l| !strip(l).is_empty())
        .cloned()
        .collect::<Vec<_>>()
        .join("\n");
    let or_null = |k: &str| get(k).unwrap_or(Json::Null);
    let list = |k: &str| get(k).unwrap_or(Json::Arr(Vec::new()));
    Handback::Ok(Json::Obj(vec![
        ("kind".into(), "il".into()),
        ("id".into(), tid.into()),
        ("stamp".into(), stamp.into()),
        ("done".into(), or_null("done")),
        ("est".into(), or_null("est")),
        ("remaining".into(), or_null("remaining")),
        ("pct".into(), Json::Int(int(&s("pct")))),
        ("line".into(), line.into()),
        ("source".into(), "block".into()),
        ("goal".into(), or_null("goal")),
        ("next".into(), or_null("next")),
        ("open".into(), Json::Arr(open)),
        ("new".into(), list("new")),
        ("evidence".into(), list("evidence")),
        ("error".into(), or_null("error")),
        ("feedback".into(), or_null("feedback")),
    ]))
}

/// `parse_pulse`'s tag as the script's dict.
pub fn pulse_json(p: &Pulse) -> Json {
    let opt = |v: &Option<String>| v.as_deref().map_or(Json::Null, Json::from);
    Json::Obj(vec![
        ("kind".into(), p.kind.into()),
        ("id".into(), p.id.as_str().into()),
        ("stamp".into(), opt(&p.stamp)),
        ("done".into(), opt(&p.done)),
        ("est".into(), opt(&p.est)),
        ("remaining".into(), opt(&p.remaining)),
        ("pct".into(), p.pct.map_or(Json::Null, Json::Int)),
        ("line".into(), p.line.as_str().into()),
    ])
}

/// Why: DOC-89 section 9: the block wins over a legacy `Task:` last line,
/// and a text with only the legacy line keeps the legacy parse.
/// What: `parse_handback(text)`: [`parse_block`] when [`find_block`] finds
/// an opening fence, else `parse_pulse` as a [`Handback`].
/// Test: `tag_block_matches_python`.
pub fn parse_handback(text: &str) -> Handback {
    if find_block(text).0.is_some() {
        return parse_block(text);
    }
    match parse_pulse(text) {
        Parsed::None => Handback::None,
        Parsed::Reject(r) => Handback::Reject(r),
        Parsed::Ok(p) => Handback::Ok(pulse_json(&p)),
    }
}

#[cfg(test)]
mod tests {
    use super::check_id;

    // #11135: a block id takes base-34 digits; hex ids still pass; o, l and other bad forms are refused.
    #[test]
    fn check_id_takes_base34_and_hex_and_refuses_o_l() {
        for ok in ["zyx-T0g", "zyx-Tzz", "zyx-G0m", "zyx-T0b", "zyx-Gff"] {
            assert_eq!(check_id(ok, "GT", "task"), None, "{ok}");
        }
        for bad in ["zyx-T0o", "zyx-Tl1", "zyx-T0G", "zyx-T0", "zyx-D0g"] {
            let msg = check_id(bad, "GT", "task").unwrap_or_default();
            assert!(msg.contains("<code>-<G|T><b34x2>"), "{bad}: {msg}");
        }
    }
}
