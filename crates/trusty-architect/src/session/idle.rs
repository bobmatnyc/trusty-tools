//! `architect-idle.py`: the Architect's transcript says no turn is running
//! (#12289).
//!
//! Why: the pane test can read idle mid-turn when the line above the box is
//! not a spinner; the transcript is a second, layout-independent signal.
//! What: [`newest_transcript`] picks the newest `*.jsonl` file of a
//! directory; [`check`] reads its last 64 KB: exit 0 idle, 1 busy, 2
//! unknown, with the script's reason text.
//! Test: `tests/session_parity.rs` (`idle_check_goldens_replay`,
//! `idle_cli_goldens_replay`).

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use crate::pyjson_load::{PyValue, loads};
use crate::pystr::splitlines;
use crate::pyval::{get, type_name};
use crate::writers::errno_text;

/// `MIN_AGE`: a transcript written this recently is busy.
const MIN_AGE: f64 = 20.0;
/// `TAIL`: only the last 64 KB are read.
const TAIL: u64 = 64 * 1024;

fn mtime(meta: &std::fs::Metadata) -> f64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0.0, |d| d.as_secs_f64())
}

/// `newest_transcript(d)`: the newest `*.jsonl` regular file (symlinks
/// followed), the first seen on a tie.
///
/// # Errors
/// The `OSError` text when `d` cannot be listed (the script raises there).
pub(crate) fn newest_transcript(d: &Path) -> Result<Option<PathBuf>, String> {
    let rd = std::fs::read_dir(d).map_err(|e| errno_text(&e, &d.to_string_lossy()))?;
    let mut best: Option<(PathBuf, f64)> = None;
    for e in rd.flatten() {
        let path = e.path();
        if !e.file_name().to_string_lossy().ends_with(".jsonl") {
            continue;
        }
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        let m = mtime(&meta);
        if meta.is_file() && best.as_ref().is_none_or(|(_, b)| m > *b) {
            best = Some((path, m));
        }
    }
    Ok(best.map(|(p, _)| p))
}

/// `tail_idle(data)`: `Some(idle)` from the newest user or assistant record,
/// `None` when the tail holds none.
///
/// # Errors
/// A line that is JSON but not an object (the script's `AttributeError`).
fn tail_idle(data: &[u8]) -> Result<Option<bool>, String> {
    let text = String::from_utf8_lossy(data);
    let is = |v: Option<&PyValue>, s: &str| matches!(v, Some(PyValue::Str(x)) if x == s);
    for line in splitlines(&text).into_iter().rev() {
        // A partial first line of the tail, or a torn write.
        let Ok(rec) = loads(line) else {
            continue;
        };
        if !matches!(rec, PyValue::Dict(_)) {
            let t = type_name(&rec);
            return Err(format!(
                "AttributeError: '{t}' object has no attribute 'get'"
            ));
        }
        let msg = get(&rec, "message");
        let kind = get(&rec, "type");
        if !(is(kind, "assistant") || is(kind, "user")) || !matches!(msg, Some(PyValue::Dict(_))) {
            continue;
        }
        let field = |k: &str| msg.and_then(|m| get(m, k));
        if !is(field("role"), "assistant") {
            return Ok(Some(false)); // a user prompt or tool_result: a reply is owed
        }
        if let Some(PyValue::List(content)) = field("content")
            && content.iter().any(|c| is(get(c, "type"), "tool_use"))
        {
            return Ok(Some(false));
        }
        return Ok(Some(is(field("stop_reason"), "end_turn")));
    }
    Ok(None)
}

/// `check(path, now)`: `(exit code, reason)`.
///
/// # Errors
/// As [`tail_idle`].
pub(crate) fn check(path: &Path, now: f64) -> Result<(i32, String), String> {
    let shown = path.to_string_lossy();
    let unknown = |e: std::io::Error| Ok((2, format!("unknown: {}", errno_text(&e, &shown))));
    let meta = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(e) => return unknown(e),
    };
    let age = now - mtime(&meta);
    if age < MIN_AGE {
        return Ok((1, format!("busy: transcript written {age:.0}s ago")));
    }
    let mut data = Vec::new();
    let read = File::open(path).and_then(|mut f| {
        f.seek(SeekFrom::Start(meta.len().saturating_sub(TAIL)))?;
        f.read_to_end(&mut data)
    });
    if let Err(e) = read {
        return unknown(e);
    }
    Ok(match tail_idle(&data)? {
        None => (2, "unknown: no assistant/user record in tail".to_owned()),
        Some(true) => (0, "idle".to_owned()),
        Some(false) => (1, "busy: last record is not end_turn".to_owned()),
    })
}
