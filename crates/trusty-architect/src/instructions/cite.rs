//! The citation rules of `instructions_verify.py`: text normal form, quote matching, owner turns, refs (#12283).
//!
//! Why: an instruction is the owner's only if each source points at a real
//! owner turn holding the quoted words; the port must accept and refuse the
//! same quotes, with the same reason text, as the prototype.
//! What: [`normalize`] (NFKC, whitespace runs to one space), [`quote_sha256`],
//! [`parse_ts`] / [`ts_equal`] (ISO UTC, millisecond or second precision),
//! [`quote_in_turn`] (ellipsis segments in order on token boundaries, 3
//! tokens or 12 characters unless the whole turn), [`owner_turn`] (which
//! transcript lines are a human owner's words) and [`parse_ref`].
//! Known gap: a well-formed stamp with an impossible date (`02-30`) is `None`
//! here; the prototype raises `ValueError`.
//! Test: `instructions_vectors_match_python`.

use serde_json::{Map, Value};
use unicode_normalization::UnicodeNormalization;

use crate::pystr::{ascii_digits, collapse_space, is_digit, is_space, is_word, lstrip, py_repr};
use crate::pystrptime::strptime;
use crate::secondary::sender::{Guarded, marked};

/// Line prefixes of system and hook injections (`WRAPPERS`).
pub(crate) const WRAPPERS: [&str; 10] = [
    "<system-reminder",
    "<command-",
    "<local-command",
    "Caveat:",
    "<task-notification",
    "<cross-session-message",
    "Another Claude session sent a message",
    "[poll ",
    "[OUTSIDE MCP",
    "SESSION:",
];

/// `normalize(s)`: NFKC, whitespace runs collapsed, ends stripped.
pub(crate) fn normalize(s: &str) -> String {
    collapse_space(&s.nfkc().collect::<String>())
}

/// `quote_sha256(quote)`: SHA-256 hex of the normalized quote.
pub(crate) fn quote_sha256(quote: &str) -> String {
    crate::sha256::sha256_hex(normalize(quote).as_bytes())
}

/// `parse_ts(s)`: (milliseconds since the epoch, has a fraction), or `None`.
pub(crate) fn parse_ts(s: &str) -> Option<(i64, bool)> {
    let body = s.strip_suffix('Z')?;
    let (base, frac) = match body.char_indices().nth(19) {
        Some((i, '.')) => (&body[..i], Some(&body[i..])),
        Some(_) => return None,
        None => (body, None),
    };
    let shape = "dddd-dd-ddTdd:dd:dd";
    if base.chars().count() != shape.len()
        || !base.chars().zip(shape.chars()).all(|(c, p)| match p {
            'd' => is_digit(c),
            p => c == p,
        })
    {
        return None;
    }
    let (micros, _) = strptime(base, "%Y-%m-%dT%H:%M:%S")?;
    let millis = micros.div_euclid(1000);
    match frac {
        None => Some((millis, false)),
        Some(f) if f.len() > 1 && f[1..].chars().all(is_digit) => {
            // `int(float(".123") * 1000)`: the same float steps as the prototype.
            let v: f64 = format!("0{}", ascii_digits(f)).parse().ok()?;
            Some((millis + (v * 1000.0).trunc() as i64, true))
        }
        Some(_) => None,
    }
}

/// `ts_equal(a, b)`: to the millisecond when both carry one, else to the second.
pub(crate) fn ts_equal(a: &str, b: &str) -> bool {
    match (parse_ts(a), parse_ts(b)) {
        (Some((x, true)), Some((y, true))) => x == y,
        (Some((x, _)), Some((y, _))) => x.div_euclid(1000) == y.div_euclid(1000),
        _ => false,
    }
}

/// `_boundary_find(hay, seg, start)`: a byte index, or `None`.
fn boundary_find(hay: &str, seg: &str, start: usize) -> Option<usize> {
    let first_word = seg.chars().next().is_some_and(is_word);
    let last_word = seg.chars().next_back().is_some_and(is_word);
    let mut from = start;
    while from <= hay.len() {
        let i = from + hay[from..].find(seg)?;
        let before = hay[..i].chars().next_back();
        let after = hay[i + seg.len()..].chars().next();
        if before.is_none_or(|c| !is_word(c) || !first_word)
            && after.is_none_or(|c| !is_word(c) || !last_word)
        {
            return Some(i);
        }
        from = i + hay[i..].chars().next().map_or(1, char::len_utf8);
    }
    None
}

/// `ELLIPSIS.split(s)`: split at `...` and `…`, leftmost first.
fn split_ellipsis(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let (mut start, mut i) = (0, 0);
    while i < s.len() {
        let skip = if s[i..].starts_with("...") {
            3
        } else if s[i..].starts_with('…') {
            '…'.len_utf8()
        } else {
            0
        };
        if skip > 0 {
            out.push(&s[start..i]);
            i += skip;
            start = i;
        } else {
            i += s[i..].chars().next().map_or(1, char::len_utf8);
        }
    }
    out.push(&s[start..]);
    out
}

/// `quote_in_turn(quote, turn)`: `Ok(())` or the reason it fails.
pub(crate) fn quote_in_turn(quote: &str, turn: &str) -> Result<(), String> {
    let (nq, nt) = (normalize(quote), normalize(turn));
    let segs: Vec<String> = split_ellipsis(&nq)
        .into_iter()
        .map(|x| crate::pystr::strip(x).to_owned())
        .filter(|x| !x.is_empty())
        .collect();
    if nq.is_empty() || segs.is_empty() {
        return Err("empty quote".into());
    }
    let body = segs.join(" ");
    if nq != nt
        && body.split(is_space).filter(|w| !w.is_empty()).count() < 3
        && body.chars().count() < 12
    {
        return Err("quote shorter than 3 tokens or 12 characters".into());
    }
    let mut pos = 0;
    for seg in &segs {
        let Some(i) = boundary_find(&nt, seg, pos) else {
            let head: String = seg.chars().take(50).collect();
            return Err(format!("words not found in the turn: {}", py_repr(&head)));
        };
        pos = i + seg.len();
    }
    Ok(())
}

/// How an owner turn reached the transcript.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Trust {
    /// Typed by the owner.
    Direct,
    /// The owner's words as relayed by Codex.
    Relayed,
}

fn str_at<'a>(m: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    m.get(key).and_then(Value::as_str)
}

fn obj<'a>(m: &'a Map<String, Value>, key: &str) -> Option<&'a Map<String, Value>> {
    m.get(key).and_then(Value::as_object)
}

/// `repr()` of a JSON value as the prototype formats `{t!r}`.
fn value_repr(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => "None".into(),
        Some(Value::String(s)) => py_repr(s),
        Some(Value::Bool(b)) => if *b { "True" } else { "False" }.into(),
        Some(other) => other.to_string(),
    }
}

/// The text inside a leading `[...]` (after whitespace), and the byte index after `]`.
fn bracket(text: &str) -> Option<(&str, usize)> {
    let t = text.trim_start_matches(is_space);
    let inner = t.strip_prefix('[')?;
    let end = inner.find([']', '\n'])?;
    inner[end..]
        .starts_with(']')
        .then(|| (&inner[..end], text.len() - inner.len() + end + 1))
}

/// `ARCHITECT_MARKER.match(text)`: `[... Architect H:MMZ]` at the start.
fn architect_marker(text: &str) -> bool {
    let Some(rest) = bracket(text).and_then(|(inner, _)| inner.strip_suffix('Z')) else {
        return false;
    };
    let c: Vec<char> = rest.chars().collect();
    let n = c.len();
    if n < 3 || c[n - 3] != ':' || !is_digit(c[n - 2]) || !is_digit(c[n - 1]) {
        return false;
    }
    (1..=2).any(|h| {
        let Some(s) = n.checked_sub(13 + h) else {
            return false;
        };
        c[n - 3 - h..n - 3].iter().all(|x| is_digit(*x))
            && c[s..s + 10].iter().collect::<String>() == "Architect "
            && (s == 0 || !is_word(c[s - 1]))
    })
}

/// `CODEX_RELAY.match(text)`: the byte index where the relayed words start.
fn codex_relay(text: &str) -> Option<usize> {
    let (inner, after) = bracket(text)?;
    let c: Vec<char> = inner.chars().collect();
    let hit = (0..c.len()).any(|k| {
        (k == 0 || !is_word(c[k - 1])) && crate::pystr::starts_with_ci(&c[k..], "via codex")
    });
    hit.then(|| text.len() - lstrip_len(&text[after..]))
}

fn lstrip_len(s: &str) -> usize {
    s.trim_start_matches(is_space).len()
}

/// Why: #13875: the prototype's rule does not know a secondary user, so their
/// words could be filed, verified or dated as the owner's.
/// What: `owner_turn(d)`: the owner's text and how it came, or why the line is
/// not one. A line of `guarded` (its own transcript's), or text or relayed
/// words with a line that starts with the secondary user's marker, is not the owner's.
/// Test: `a_secondary_users_message_is_not_a_verified_source`,
/// `an_owner_turn_is_still_the_owners_on_every_citation_path`.
pub(crate) fn owner_turn(
    d: &Map<String, Value>,
    guarded: &Guarded,
) -> Result<(String, Trust), String> {
    let (text, trust) = human_turn(d)?;
    if guarded.has(d) || marked(&text) {
        return Err("secondary user's message".into());
    }
    Ok((text, trust))
}

/// The prototype's `owner_turn(d)`, secondary users apart.
fn human_turn(d: &Map<String, Value>) -> Result<(String, Trust), String> {
    let t = d.get("type");
    if t.and_then(Value::as_str) == Some("attachment") {
        let a = obj(d, "attachment");
        let human = a
            .and_then(|a| obj(a, "origin"))
            .and_then(|o| str_at(o, "kind"))
            == Some("human");
        return match a {
            Some(a) if str_at(a, "type") == Some("queued_command") && human => {
                match str_at(a, "prompt") {
                    Some(p) => Ok((p.to_owned(), Trust::Direct)),
                    None => Err("attachment is not a human queued command".into()),
                }
            }
            _ => Err("attachment is not a human queued command".into()),
        };
    }
    if t.and_then(Value::as_str) != Some("user") {
        return Err(format!("line type is {}, not user", value_repr(t)));
    }
    if d.get("isSidechain").is_some_and(crate::self_ctx::truthy) {
        return Err("sidechain turn".into());
    }
    if d.get("isMeta").is_some_and(crate::self_ctx::truthy) {
        return Err("meta turn".into());
    }
    // #14222: the harness's continuation summary quotes the owner; it is not an owner turn.
    if d.get("isCompactSummary")
        .is_some_and(crate::self_ctx::truthy)
    {
        return Err("compaction summary".into());
    }
    let text = match obj(d, "message").and_then(|m| m.get("content")) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(blocks)) => {
            let typed = |b: &Value, k: &str| b.get("type").and_then(Value::as_str) == Some(k);
            if blocks.iter().any(|b| typed(b, "tool_result")) {
                return Err("tool result".into());
            }
            crate::transcript::text_of(&Value::Array(blocks.clone()))
        }
        _ => return Err("no text".into()),
    };
    if WRAPPERS.iter().any(|w| lstrip(&text).starts_with(w)) {
        return Err("system or hook injection".into());
    }
    if architect_marker(&text) {
        return Err("Architect-authored relay".into());
    }
    // #13875: `via codex` in a secondary user's marker is no Codex relay.
    match codex_relay(&text).filter(|_| !marked(&text)) {
        Some(i) => Ok((text[i..].to_owned(), Trust::Relayed)),
        None => Ok((text, Trust::Direct)),
    }
}

/// A parsed citation ref (`REF`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Ref {
    /// `claude:<session>#<uuid>`.
    Claude(String, String),
    /// `codex:<12 hex>`.
    Codex(String),
    /// `dash:<id>@<answered_at>`.
    Dash(String, String),
    /// `palace:<drawer>`.
    Palace,
}

fn all(s: &str, ok: impl Fn(char) -> bool) -> bool {
    !s.is_empty() && s.chars().all(ok)
}

/// `REF.match(ref)`; `$` also matches before one final newline, as in Python.
pub(crate) fn parse_ref(r: &str) -> Option<Ref> {
    let r = r.strip_suffix('\n').unwrap_or(r);
    let uuidish = |s: &str| s.len() == 36 && all(s, |c| matches!(c, '0'..='9' | 'a'..='f' | '-'));
    let name = |s: &str| all(s, |c| c.is_ascii_alphanumeric() || "._-".contains(c));
    if let Some(rest) = r.strip_prefix("claude:") {
        let (s, u) = rest.split_once('#')?;
        return (uuidish(s) && uuidish(u)).then(|| Ref::Claude(s.into(), u.into()));
    }
    if let Some(id) = r.strip_prefix("codex:") {
        let hex = id.len() == 12 && all(id, |c| c.is_ascii_digit() || ('a'..='f').contains(&c));
        return hex.then(|| Ref::Codex(id.into()));
    }
    if let Some(rest) = r.strip_prefix("dash:") {
        let (id, at) = rest.split_once('@')?;
        let at_ok = all(at, |c| c.is_ascii_digit() || "TZ:.-".contains(c));
        return (name(id) && at_ok).then(|| Ref::Dash(id.into(), at.into()));
    }
    r.strip_prefix("palace:")
        .filter(|n| name(n))
        .map(|_| Ref::Palace)
}
