//! `dashboard_feed.py`'s subagent count: active and parked agents per session.
//!
//! Why: the dashboard row shows how many subagents each session runs; a
//! finished one must not count, and an abandoned one must stop counting.
//! What: [`count_agents`] walks `<base>/<project>/<session>/subagents` at
//! any depth (as `os.walk` does: symlinked directories listed, never
//! entered) for `agent-*.jsonl` files; a file written within [`PARK_AFTER`]
//! seconds is active, one older is parked, one older than [`PARK_MAX`] or
//! [`agent_finished`] (its tail's last assistant turn stopped other than on
//! `tool_use`) is skipped. Unreadable entries are skipped, as the script's
//! `OSError` handlers do.
//! Test: `feed_matches_python_goldens` (tests/views_parity.rs).
// #12299: W4b slice 5, split from feed.rs for the line cap.

use std::io::{Read, Seek, SeekFrom};

use super::ViewsError;
use crate::pyjson_load::PyValue;
use crate::pyval::{get, truthy};

/// `PARK_AFTER`: seconds without a write before an unfinished agent is parked.
pub(crate) const PARK_AFTER: f64 = 120.0;
/// `PARK_MAX`: older unfinished agents count as abandoned.
pub(crate) const PARK_MAX: f64 = 6.0 * 3600.0;
/// `TAIL`: the bytes of a transcript `agent_finished` reads.
const TAIL: u64 = 512 * 1024;
/// `float` seconds of a file's mtime (`os.stat`, symlinks followed).
pub(crate) fn mtime(path: &std::path::Path) -> Option<f64> {
    let m = std::fs::metadata(path).ok()?.modified().ok()?;
    Some(match m.duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => d.as_secs_f64(),
        Err(e) => -e.duration().as_secs_f64(),
    })
}

/// `agent_finished(path)`: the last assistant turn in the file's tail ended
/// with a `stop_reason` other than `tool_use`.
///
/// # Errors
/// `AttributeError` for a truthy `message` that is not a dict.
pub(crate) fn agent_finished(path: &std::path::Path) -> Result<bool, ViewsError> {
    let read = || -> std::io::Result<Vec<u8>> {
        let size = std::fs::metadata(path)?.len();
        let mut f = std::fs::File::open(path)?;
        f.seek(SeekFrom::Start(size.saturating_sub(TAIL)))?;
        let mut buf = Vec::new();
        f.read_to_end(&mut buf)?;
        Ok(buf)
    };
    let Ok(bytes) = read() else {
        return Ok(false);
    };
    let mut stop: Option<PyValue> = None;
    for raw in byte_lines(&bytes) {
        let Some(d) = std::str::from_utf8(raw)
            .ok()
            .and_then(|s| crate::pyjson_load::loads(s).ok())
        else {
            continue;
        };
        if matches!(d, PyValue::Dict(_)) && crate::pyval::is_str(get(&d, "type"), "assistant") {
            let msg = get(&d, "message").filter(|m| truthy(m));
            stop = match msg {
                None => None,
                Some(m) => super::get_attr(m, "stop_reason")?.cloned(),
            };
        }
    }
    Ok(match stop {
        None | Some(PyValue::Null) => false,
        Some(PyValue::Str(s)) => s != "tool_use",
        Some(_) => true,
    })
}

/// `bytes.splitlines()`: split on `\n`, `\r` and `\r\n`.
fn byte_lines(b: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let (mut start, mut i) = (0, 0);
    while i < b.len() {
        match b[i] {
            b'\n' => {
                out.push(&b[start..i]);
                start = i + 1;
            }
            b'\r' => {
                out.push(&b[start..i]);
                if b.get(i + 1) == Some(&b'\n') {
                    i += 1;
                }
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    if start < b.len() {
        out.push(&b[start..]);
    }
    out
}

/// Entries of `dir` (`os.scandir`); empty on an error.
fn scandir(dir: &std::path::Path) -> Option<Vec<std::fs::DirEntry>> {
    Some(std::fs::read_dir(dir).ok()?.flatten().collect())
}

/// Every file path under `top`, as `os.walk` lists them (symlinked
/// directories are listed, never entered).
fn walk_files(top: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
    let Some(entries) = scandir(top) else {
        return;
    };
    let mut dirs = Vec::new();
    for e in entries {
        let p = e.path();
        if p.is_dir() {
            if !e.file_type().is_ok_and(|t| t.is_symlink()) {
                dirs.push(p);
            }
        } else {
            out.push(p);
        }
    }
    for d in dirs {
        walk_files(&d, out);
    }
}

/// Per-session `[active, parked]` subagent counts, in first-seen order.
pub(crate) type AgentCounts = Vec<(String, [i64; 2])>;

/// `count_agents(base, now, out)`: unfinished `agent-*.jsonl` transcripts at
/// any depth under `<base>/<project>/<session>/subagents`, accumulated.
///
/// # Errors
/// [`agent_finished`]'s.
pub(crate) fn count_agents(base: &str, now: f64, out: &mut AgentCounts) -> Result<(), ViewsError> {
    let Some(projects) = scandir(std::path::Path::new(base)) else {
        return Ok(());
    };
    for pd in projects {
        if !pd.path().is_dir() {
            continue;
        }
        let Some(sessions) = scandir(&pd.path()) else {
            continue;
        };
        for sd in sessions {
            let sub = sd.path().join("subagents");
            if !sd.path().is_dir() || mtime(&sub).is_none_or(|m| m < now - PARK_MAX) {
                continue;
            }
            let mut files = Vec::new();
            walk_files(&sub, &mut files);
            let name = sd.file_name().to_string_lossy().into_owned();
            for path in files {
                let base_name = path.file_name().map(|n| n.to_string_lossy().into_owned());
                let ok = base_name.is_some_and(|n| n.starts_with("agent-"))
                    && path.to_string_lossy().ends_with(".jsonl");
                let Some(age) = mtime(&path).filter(|_| ok).map(|m| now - m) else {
                    continue;
                };
                if age > PARK_MAX || agent_finished(&path)? {
                    continue;
                }
                let at = usize::from(age > PARK_AFTER);
                match out.iter_mut().find(|(s, _)| *s == name) {
                    Some((_, c)) => c[at] += 1,
                    None => {
                        let mut c = [0, 0];
                        c[at] = 1;
                        out.push((name.clone(), c));
                    }
                }
            }
        }
    }
    Ok(())
}
