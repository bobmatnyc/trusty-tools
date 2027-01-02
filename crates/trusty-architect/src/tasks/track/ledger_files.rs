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
use serde_json::{Number, Value};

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

/// Why: a refresh reads only transcripts written inside the horizon.
/// What: `discover(base, cutoff)`: mains sort before subagents, then by
/// path. A session's `subagents/` is scanned when the directory or the
/// parent `<session>.jsonl` was written since `cutoff` (a resumed agent
/// leaves the directory's mtime alone).
/// Test: `token_resumed_subagent_matches_python`.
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
                let Ok(sub_meta) = std::fs::metadata(&sub) else {
                    continue;
                };
                // A resumed agent appends to its file and leaves the
                // directory's mtime alone; its parent transcript moves.
                let mut parent = e.clone().into_os_string();
                parent.push(".jsonl");
                let parent_fresh =
                    std::fs::metadata(&parent).is_ok_and(|m| m.is_file() && mtime(&m) >= cutoff);
                if mtime(&sub_meta) < cutoff && !parent_fresh {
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

/// Why: the script's `PERSIST` keys must survive a load and a save, or a
/// restarted ledger rereads a returned transcript and counts it twice.
/// What: one file's state. Persisted: `kind`, `off`, `ino`, `mtime`, `hi`,
/// `skip`, `last`, `cur`, `tl`, `bind`, `bound`, each absent key staying
/// absent; `mtime`, `hi` and `skip` keep the JSON number as read (an int
/// stays an int). `session` and `project` come from discovery.
/// Test: `token_reread_matches_python`, `token_state_round_trip_matches_python`.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct FileState {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) bind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) bound: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) cur: Option<(i64, String)>,
    /// The newest turn time this file has shown (fractional epoch seconds).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) hi: Option<Number>,
    pub(crate) ino: Option<u64>,
    pub(crate) kind: String,
    pub(crate) last: Vec<Value>,
    /// The last seen write time (`os.stat().st_mtime`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) mtime: Option<Number>,
    pub(crate) off: u64,
    /// Turns at or before this time were counted before a reread.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) skip: Option<Number>,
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
            hi: number(v, "hi"),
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
            mtime: number(v, "mtime"),
            off: v.get("off").and_then(Value::as_u64).unwrap_or(0),
            skip: number(v, "skip"),
            tl: v
                .get("tl")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(pair).collect()),
            session: None,
            project: String::new(),
        }
    }
}

/// The JSON number at `v[key]`, as read.
fn number(v: &Value, key: &str) -> Option<Number> {
    match v.get(key) {
        Some(Value::Number(n)) => Some(n.clone()),
        _ => None,
    }
}

/// A float as a JSON number; 0 when it is not finite.
pub(crate) fn num(x: f64) -> Number {
    Number::from_f64(x).unwrap_or_else(zero)
}

/// The integer 0 (`st.get(key, 0)`).
pub(crate) fn zero() -> Number {
    Number::from(0u8)
}

fn as_f(n: &Number) -> f64 {
    n.as_f64().unwrap_or(0.0)
}

/// Python `max(a, b)`: `a` unless `b` is greater.
pub(crate) fn py_max(a: Number, b: Number) -> Number {
    if as_f(&b) > as_f(&a) { b } else { a }
}

/// `os.stat().st_mtime`: CPython's `sec + nsec * 1e-9`.
pub(crate) fn py_mtime(m: &std::fs::Metadata) -> f64 {
    use std::os::unix::fs::MetadataExt as _;
    m.mtime() as f64 + m.mtime_nsec() as f64 * 1e-9
}

/// Why: a replaced, cut or returned transcript is reread from 0, and the
/// turns already counted must not count again (Architect 9222f6e13b).
/// What: the script's `max(skip or 0, hi or skip or mtime or 0)` (`or` is
/// Python truthiness: a zero falls through): the new `skip`.
/// Test: `token_reread_matches_python` (case `no_inode_state`).
pub(crate) fn reread_skip(st: &FileState) -> Number {
    let truthy = |n: &&Number| as_f(n) != 0.0;
    let pick = st
        .hi
        .as_ref()
        .filter(truthy)
        .or_else(|| st.skip.as_ref().filter(truthy))
        .cloned()
        .or_else(|| st.mtime.clone())
        .unwrap_or_else(zero);
    py_max(st.skip.clone().unwrap_or_else(zero), pick)
}

/// Why: `hi` and `skip` compare turn times with their fraction, so a turn
/// a second after a counted one is not skipped with it.
/// What: `task_tokens.stamp(s)`: `datetime.fromisoformat(...).timestamp()`,
/// the exact microsecond count over 10^6 (CPython's true division), or
/// `None` when [`super::iso::epoch`] rejects `s`. Fraction digits past six are cut, as
/// `fromisoformat` does.
/// Test: `token_reread_matches_python` (the fixture's turn times carry 1, 3
/// and 6 fraction digits).
pub(crate) fn stamp(s: &str) -> Option<f64> {
    let secs = super::iso::epoch(s)?;
    let b = s.as_bytes();
    let micros: i64 = if matches!(b.get(19), Some(b'.' | b',')) {
        b[20..]
            .iter()
            .take_while(|c| c.is_ascii_digit())
            .chain(std::iter::repeat(&b'0'))
            .take(6)
            .fold(0, |m, d| m * 10 + i64::from(d - b'0'))
    } else {
        0
    };
    // `epoch` truncates toward zero; the microsecond count is from the floor.
    let floor = if secs < 0 && micros > 0 {
        secs - 1
    } else {
        secs
    };
    Some((floor * 1_000_000 + micros) as f64 / 1_000_000.0)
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
