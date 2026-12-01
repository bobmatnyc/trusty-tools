//! The dashboard chat's storage and data model (W1c port of the Architect's
//! `chat_*.py` scripts; #12280, epic #12025).
//!
//! Why: the Architect dashboard chat (`dashboard-serve.py --chat`) keeps its
//! threads in files and reads its sessions' transcripts; this port moves the
//! storage and the conversation data model to Rust. Rendering for display
//! (`chat_md.py`, `chat_view.py`, `chat_thread.py`'s hydration segments and
//! HTML, `chat_tree.py`'s block markdown and tree layout) waits for the
//! rendering decision; serving, tmux and delivery stay in Python.
//! What: [`store`] (`chat_store.py`: `messages.jsonl`, the write token, posts),
//! [`blobs`] (`chat_blobs.py`: the content-addressed attachment store),
//! [`files`] (`chat_files.py`: reads of the older `uploads/` attachments),
//! [`thread`] (`chat_thread.py`: transcript parsing, il and suggestion
//! fences), [`thr`] (`chat_thr.py`), [`turns`] (`chat_turns.py`) and
//! [`tree`] (`chat_tree.py`: block ids, reply parents, resend text). Records
//! are `serde_json::Value`; records written to disk keep the prototype's key
//! order.
//! Seams: `chat_activity.redact` is a [`Redact`] callback, and the transcript
//! tail reader (`chat_activity.Tail`) feeds [`turns::Conversation::ingest`].
//! Test: `tests/chat_parity.rs` (goldens from the Python on synthetic input).

pub mod blobs;
pub mod files;
mod footer;
mod rx;
pub mod store;
pub mod thr;
pub mod thread;
pub mod tree;
mod turn_kind;
pub mod turns;
mod ucat;

use serde_json::{Map, Value};

/// A refused chat request: `ValueError` (400) or `TooLarge` (413) in the
/// prototype, or a file-system failure.
#[derive(Debug, thiserror::Error)]
pub enum ChatError {
    /// The prototype's `ValueError` with its short reason.
    #[error("{0}")]
    Invalid(String),
    /// The prototype's `TooLarge`: a size cap was hit.
    #[error("{0}")]
    TooLarge(String),
    /// A read or write of the chat dir failed.
    #[error("chat store i/o: {0}")]
    Io(#[from] std::io::Error),
    /// A record could not be serialized.
    #[error("chat record json: {0}")]
    Json(#[from] serde_json::Error),
}

pub(crate) fn invalid(msg: impl Into<String>) -> ChatError {
    ChatError::Invalid(msg.into())
}

/// `chat_activity.redact`: the seam to the out-of-slice redactor.
pub type Redact<'a> = &'a dyn Fn(&str) -> String;

/// A redactor that changes nothing (tests, and text already redacted).
pub fn no_redact(s: &str) -> String {
    s.to_owned()
}

/// `{k: v, ...}` in the given key order (insertion order matters only for
/// records written to disk, which use serde structs instead).
pub(crate) fn obj(pairs: Vec<(&str, Value)>) -> Value {
    let mut m = Map::new();
    for (k, v) in pairs {
        m.insert(k.to_owned(), v);
    }
    Value::Object(m)
}

/// `d.get(k)` as a `str`, `None` for a missing key or another type.
pub(crate) fn get_str<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v.get(k).and_then(Value::as_str)
}

/// Python `bool(v)`.
pub(crate) fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(o)) => !o.is_empty(),
    }
}

/// Python `int(v or 0)` for an offset field: an integer, a float (truncated)
/// or a decimal string; anything else reads as 0.
pub(crate) fn int_of(v: Option<&Value>) -> i64 {
    match v {
        Some(Value::Number(n)) => n
            .as_i64()
            .or_else(|| n.as_f64().map(|f| f.trunc() as i64))
            .unwrap_or(0),
        Some(Value::String(s)) => crate::pystr::strip(s).parse().unwrap_or(0),
        Some(Value::Bool(true)) => 1,
        _ => 0,
    }
}

/// Python `str(v)` for a JSON scalar (a list or dict prints as JSON, where
/// Python would print its `repr`; no live record holds one there).
pub(crate) fn py_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Bool(b) => (if *b { "True" } else { "False" }).to_owned(),
        Value::Null => "None".to_owned(),
        Value::Number(n) => n.to_string(),
        other => other.to_string(),
    }
}

/// Python `str(v or "")`.
pub(crate) fn str_or_empty(v: Option<&Value>) -> String {
    if truthy(v) {
        v.map(py_str).unwrap_or_default()
    } else {
        String::new()
    }
}

/// Bytes, content type and extra headers of a served attachment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Served {
    pub data: Vec<u8>,
    pub content_type: String,
    pub headers: Vec<(String, String)>,
}

/// The sandbox policy every attachment answer carries.
pub const CSP: &str = "sandbox; default-src 'none'";

/// An attachment answer: `inline` as `inline_type` for a raster image, else
/// `application/octet-stream` with `Content-Disposition: attachment` naming
/// `name` (ASCII fallback plus the RFC 5987 UTF-8 form).
pub(crate) fn served(data: Vec<u8>, name: &str, inline_type: Option<&str>) -> Served {
    let csp = ("Content-Security-Policy".to_owned(), CSP.to_owned());
    if let Some(t) = inline_type {
        return Served {
            data,
            content_type: t.to_owned(),
            headers: vec![("Content-Disposition".to_owned(), "inline".to_owned()), csp],
        };
    }
    let ascii: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "._-".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect();
    let disp = format!(
        "attachment; filename=\"{ascii}\"; filename*=UTF-8''{}",
        url_quote(name)
    );
    Served {
        data,
        content_type: "application/octet-stream".to_owned(),
        headers: vec![("Content-Disposition".to_owned(), disp), csp],
    }
}

/// The first `n` characters of `s` (Python `s[:n]`).
pub(crate) fn head(s: &str, n: usize) -> &str {
    match s.char_indices().nth(n) {
        Some((i, _)) => &s[..i],
        None => s,
    }
}

/// Python `s[a:b]` over characters, clamped.
pub(crate) fn slice(s: &str, a: usize, b: usize) -> String {
    s.chars().skip(a).take(b.saturating_sub(a)).collect()
}

/// Python `len(s)`.
pub(crate) fn clen(s: &str) -> usize {
    s.chars().count()
}

/// Python `os.path.splitext(name)[1]`: the last dot's suffix unless the dot
/// leads the basename (only leading dots).
pub(crate) fn splitext(name: &str) -> (&str, &str) {
    let base_at = name.rfind('/').map_or(0, |i| i + 1);
    let base = &name[base_at..];
    match base.rfind('.') {
        Some(dot) if base[..dot].chars().any(|c| c != '.') => {
            (&name[..base_at + dot], &name[base_at + dot..])
        }
        _ => (name, ""),
    }
}

/// Python `os.path.basename`.
pub(crate) fn basename(p: &str) -> &str {
    p.rfind('/').map_or(p, |i| &p[i + 1..])
}

/// `urllib.parse.quote(s)` (safe `/`): UTF-8 bytes outside
/// `A-Za-z0-9_.-~/` as `%XX`.
pub(crate) fn url_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"_.-~/".contains(&b) {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Python `os.path.abspath`: joined to the current directory and normalized
/// lexically (`.` and `..` folded, symlinks not resolved).
pub(crate) fn abspath(p: &std::path::Path) -> std::io::Result<String> {
    use std::path::Component;
    let full = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir()?.join(p)
    };
    let mut parts: Vec<String> = Vec::new();
    for c in full.components() {
        match c {
            Component::Normal(s) => parts.push(s.to_string_lossy().into_owned()),
            Component::ParentDir => {
                parts.pop();
            }
            _ => {}
        }
    }
    Ok(format!("/{}", parts.join("/")))
}

/// One character's Unicode category starts with `C` (Cc, Cf, Cn, Co; Cs
/// cannot occur in a Rust string).
pub(crate) fn is_category_c(c: char) -> bool {
    c.is_control() || is_cf(c) || in_ranges(ucat::CN, c) || is_private_use(c)
}

/// Category Cf.
pub(crate) fn is_cf(c: char) -> bool {
    in_ranges(ucat::CF, c)
}

fn is_private_use(c: char) -> bool {
    matches!(u32::from(c), 0xE000..=0xF8FF | 0xF0000..=0xFFFFD | 0x100000..=0x10FFFD)
}

fn in_ranges(table: &[(u32, u32)], c: char) -> bool {
    let cp = u32::from(c);
    let i = table.partition_point(|(lo, _)| *lo <= cp);
    i > 0 && table[i - 1].1 >= cp
}
