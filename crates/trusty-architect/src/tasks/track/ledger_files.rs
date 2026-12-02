//! The file side of `task_tokens.py`: transcript discovery, the per-file
//! state the ledger persists, and the byte helpers it reads lines with.
//!
//! Why: split from [`super::token_ledger`] to keep each file under the
//! 500-SLOC cap; the ledger's behaviour is documented there.
//! What: [`discover`], [`FileState`] (its JSON form is the script's
//! `PERSIST` keys, sorted), [`split_lines`] (`bytes.splitlines`), and
//! [`raw_total`], the independent check total over the raw transcripts.
//! Test: `token_ledger_matches_python` (tests/tasks_track_part2.rs),
//! `raw_total_matches_python`.
// #12292: W3d1 part 2.

use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde::Serialize;
use serde_json::Value;

/// One transcript to read: `(path, kind, project dir, session id)`.
pub type Found = (String, &'static str, String, String);

/// One row: `[in, out, cc5, cc1h, read, turns, thinking]`.
pub type Counts = Vec<i64>;

fn mtime(m: &std::fs::Metadata) -> f64 {
    m.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0.0, |d| d.as_secs_f64())
}

fn entries(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .map(|rd| rd.flatten().map(|e| e.path()).collect())
        .unwrap_or_default()
}

fn name(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// `discover(base, cutoff)`: mains sort before subagents, then by path.
pub fn discover(base: &Path, cutoff: f64) -> Vec<Found> {
    let mut out: Vec<Found> = Vec::new();
    for pd in entries(base).into_iter().filter(|p| p.is_dir()) {
        let project = name(&pd);
        for e in entries(&pd) {
            let Ok(meta) = std::fs::metadata(&e) else {
                continue;
            };
            let n = name(&e);
            if meta.is_file() && n.ends_with(".jsonl") {
                if mtime(&meta) >= cutoff {
                    let session = n[..n.len() - 6].to_owned();
                    out.push((
                        e.to_string_lossy().into_owned(),
                        "main",
                        project.clone(),
                        session,
                    ));
                }
            } else if meta.is_dir() {
                let sub = e.join("subagents");
                if std::fs::metadata(&sub).map_or(true, |m| mtime(&m) < cutoff) {
                    continue;
                }
                for a in entries(&sub) {
                    let an = name(&a);
                    let fresh = std::fs::metadata(&a).is_ok_and(|m| mtime(&m) >= cutoff);
                    if an.starts_with("agent-") && an.ends_with(".jsonl") && fresh {
                        out.push((
                            a.to_string_lossy().into_owned(),
                            "sub",
                            project.clone(),
                            n.clone(),
                        ));
                    }
                }
            }
        }
    }
    out.sort_by(|a, b| (a.1 != "main", &a.0).cmp(&(b.1 != "main", &b.0)));
    out
}

/// One file's state. Persisted: `kind`, `off`, `ino`, `last`, `cur`, `tl`,
/// `bind`, `bound`; `session` and `project` come from discovery.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct FileState {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) bind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) bound: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) cur: Option<(i64, String)>,
    pub(crate) ino: Option<u64>,
    pub(crate) kind: String,
    pub(crate) last: Vec<Value>,
    pub(crate) off: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) tl: Option<Vec<(i64, String)>>,
    #[serde(skip)]
    pub(crate) session: Option<String>,
    #[serde(skip)]
    pub(crate) project: String,
}

impl FileState {
    pub(crate) fn fresh(kind: &str) -> Self {
        Self {
            kind: kind.to_owned(),
            ..Self::default()
        }
    }

    pub(crate) fn bound(&self) -> bool {
        self.bound == Some(true)
    }

    /// One persisted entry of a loaded state file; unreadable fields read as
    /// their defaults.
    pub(crate) fn from_json(v: &Value) -> Self {
        let pair = |x: &Value| match x.as_array().map(Vec::as_slice) {
            Some([t, id]) => Some((t.as_i64()?, id.as_str()?.to_owned())),
            _ => None,
        };
        Self {
            bind: v.get("bind").and_then(Value::as_str).map(str::to_owned),
            bound: v.get("bound").and_then(Value::as_bool),
            cur: v.get("cur").and_then(pair),
            ino: v.get("ino").and_then(Value::as_u64),
            kind: v
                .get("kind")
                .and_then(Value::as_str)
                .unwrap_or("main")
                .to_owned(),
            last: v
                .get("last")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
            off: v.get("off").and_then(Value::as_u64).unwrap_or(0),
            tl: v
                .get("tl")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(pair).collect()),
            session: None,
            project: String::new(),
        }
    }
}

/// `bytes.splitlines()`: `\r\n`, `\r` and `\n` end a line.
pub(crate) fn split_lines(data: &[u8]) -> Vec<&[u8]> {
    let (mut out, mut start, mut i) = (Vec::new(), 0, 0);
    while i < data.len() {
        if data[i] == b'\n' || data[i] == b'\r' {
            out.push(&data[start..i]);
            if data[i] == b'\r' && data.get(i + 1) == Some(&b'\n') {
                i += 1;
            }
            start = i + 1;
        }
        i += 1;
    }
    if start < data.len() {
        out.push(&data[start..]);
    }
    out
}

pub(crate) fn has(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

/// Escape every character Python's `ensure_ascii` escapes.
pub(crate) fn ascii(compact: &str) -> String {
    let mut out = String::with_capacity(compact.len());
    for c in compact.chars() {
        if c <= '~' {
            out.push(c);
        } else {
            let mut units = [0u16; 2];
            for u in c.encode_utf16(&mut units) {
                out.push_str(&format!("\\u{u:04x}"));
            }
        }
    }
    out
}

/// Why: `raw_total(base, session, files)`: the check total the ledger's
/// rows must reconcile with.
/// What: units and turns over every transcript of `session` (all when
/// `None`): one per `message.id` run of assistant lines with a usage dict.
/// `files` is a precomputed [`discover`] list, else every transcript.
/// Test: `raw_total_matches_python`.
///
/// # Errors
/// The script raises on an unreadable transcript (`OSError`) and on a line
/// whose JSON or `message` is not an object (`AttributeError`); so does this.
// #12292: W3d1, raw_total.
pub fn raw_total(
    base: &Path,
    session: Option<&str>,
    files: Option<&[Found]>,
) -> Result<(f64, i64), String> {
    let owned;
    let files = match files {
        Some(f) => f,
        None => {
            owned = discover(base, 0.0);
            &owned
        }
    };
    let (mut tot, mut turns) = (0.0, 0);
    for (path, _, _, sid) in files {
        if session.is_some_and(|s| !s.is_empty() && s != sid) {
            continue;
        }
        let data = std::fs::read(path).map_err(|e| format!("OSError: {path}: {e}"))?;
        let mut last: Option<Value> = None;
        for ln in data.split_inclusive(|b| *b == b'\n') {
            if !(has(ln, b"\"type\":\"assistant\"") && has(ln, b"\"usage\"")) {
                continue;
            }
            let Ok(d) = serde_json::from_slice::<Value>(ln) else {
                continue;
            };
            let m = match d {
                Value::Object(mut o) => o.remove("message").filter(super::events::is_truthy),
                _ => return Err(format!("AttributeError: {path}")),
            };
            let m = match m {
                None => Value::Object(serde_json::Map::new()),
                Some(m @ Value::Object(_)) => m,
                Some(_) => return Err(format!("AttributeError: {path}")),
            };
            let id = m.get("id").filter(|v| !v.is_null()).cloned();
            if let Some(u) = m.get("usage").filter(|u| u.is_object())
                && id != last
            {
                let mut row = super::tokens::usage_counts(u).to_vec();
                row.push(0);
                tot += super::tokens::unit(&row);
                turns += 1;
            }
            last = id;
        }
    }
    Ok((tot, turns))
}
