//! Bounded reads and the transcript-directory join of `dashboard_harness.py`:
//! `tail_lines`, `tail_json`, `read_json`, `encode_cwd`, `fold_worktree`,
//! `session_sids`, `session_cwds`, `name_dirs` and `dir_mtime`.
//!
//! Why: the Live view reads only tails and stats, never a full scan.
//! What: paths are strings as in Python; maps that Python keeps as dicts are
//! `Vec<(key, value)>` in insertion order, because the build iterates them.
//! Test: `harness_build_matches_python` (src/dashboard/harness/tests.rs).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use crate::pyjson_load::PyValue;
use crate::pyval::get;

/// `TAIL_BYTES`.
pub(crate) const TAIL_BYTES: u64 = 256 * 1024;

/// An ordered `{transcript dir: [session]}`.
pub(crate) type DirSessions = Vec<(String, Vec<String>)>;

/// `os.stat(p).st_mtime` (follows links).
pub(crate) fn mtime(p: &Path) -> Option<f64> {
    let m = std::fs::metadata(p).ok()?.modified().ok()?;
    Some(match m.duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => d.as_secs_f64(),
        Err(e) => -e.duration().as_secs_f64(),
    })
}

/// `tail_lines(path, nbytes)`: the last `nbytes` as complete lines; `None`
/// when the file cannot be read.
pub(crate) fn tail_lines(path: &Path, nbytes: u64) -> Option<Vec<String>> {
    let mut f = std::fs::File::open(path).ok()?;
    let size = f.seek(SeekFrom::End(0)).ok()?;
    f.seek(SeekFrom::Start(size.saturating_sub(nbytes))).ok()?;
    let mut data = Vec::new();
    f.read_to_end(&mut data).ok()?;
    let text = String::from_utf8_lossy(&data);
    let lines: Vec<String> = crate::pystr::splitlines(&text)
        .into_iter()
        .map(str::to_owned)
        .collect();
    Some(if size > nbytes {
        lines.into_iter().skip(1).collect()
    } else {
        lines
    })
}

/// `tail_json(path, nbytes)`: the JSON-object lines of the tail.
pub(crate) fn tail_json(path: &Path, nbytes: u64) -> Option<Vec<PyValue>> {
    let lines = tail_lines(path, nbytes)?;
    Some(
        lines
            .iter()
            .filter_map(|l| crate::pyjson_load::loads(l).ok())
            .filter(|v| matches!(v, PyValue::Dict(_)))
            .collect(),
    )
}

/// `read_json(path)`: a JSON object, else `None`.
pub(crate) fn read_json(path: &Path) -> Option<PyValue> {
    let text = std::fs::read_to_string(path).ok()?;
    crate::pyjson_load::loads(&text)
        .ok()
        .filter(|v| matches!(v, PyValue::Dict(_)))
}

/// `encode_cwd(cwd)`: every character outside `[A-Za-z0-9-]` becomes `-`.
pub(crate) fn encode_cwd(cwd: &str) -> String {
    cwd.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect()
}

/// `fold_worktree(dirname)`.
pub(crate) fn fold_worktree(d: &str) -> String {
    d.split("--claude-worktrees-")
        .next()
        .unwrap_or(d)
        .to_owned()
}

fn str_of<'a>(r: &'a PyValue, k: &str) -> Option<&'a str> {
    match get(r, k)? {
        PyValue::Str(s) => Some(s),
        _ => None,
    }
}

/// `session_sids(rows)`: `{session_id: tmux session}` from the newest event
/// per tmux session.
pub(crate) fn session_sids(rows: &[PyValue]) -> HashMap<String, String> {
    let mut newest: Vec<(String, String)> = Vec::new();
    for r in rows {
        if let (Some(s), Some(i)) = (str_of(r, "tmux_session"), str_of(r, "session_id")) {
            match newest.iter_mut().find(|(k, _)| k == s) {
                Some(slot) => slot.1 = i.to_owned(),
                None => newest.push((s.to_owned(), i.to_owned())),
            }
        }
    }
    newest.into_iter().map(|(s, i)| (i, s)).collect()
}

/// `session_cwds(None, projects, rows)`: `{encoded dir: [session]}` from
/// the newest event cwd per session, `projects` as the fallback.
pub(crate) fn session_cwds(rows: &[PyValue], projects: &[(String, String)]) -> DirSessions {
    let mut newest: BTreeMap<String, String> = BTreeMap::new();
    for r in rows {
        if let (Some(s), Some(c)) = (str_of(r, "tmux_session"), str_of(r, "cwd")) {
            newest.insert(s.to_owned(), c.to_owned());
        }
    }
    for (s, c) in projects {
        newest.entry(s.clone()).or_insert_with(|| c.clone());
    }
    let mut out: DirSessions = Vec::new();
    for (s, c) in newest {
        push(&mut out, fold_worktree(&encode_cwd(&c)), s);
    }
    out
}

/// `out.setdefault(d, []).append(s)`.
pub(crate) fn push(out: &mut DirSessions, d: String, s: String) {
    match out.iter_mut().find(|(k, _)| *k == d) {
        Some(slot) => slot.1.push(s),
        None => out.push((d, vec![s])),
    }
}

/// `(name, path, is_dir)` of a directory's entries, in `scandir` order.
pub(crate) fn scandir(dir: &Path) -> Option<Vec<(String, std::path::PathBuf)>> {
    let rd = std::fs::read_dir(dir).ok()?;
    Some(
        rd.filter_map(Result::ok)
            .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
            .collect(),
    )
}

/// `name_dirs(projects_dir, names, taken)`: a session with no event cwd
/// joins the newest untaken dir ending `-<stem>` (`tm-<stem>[-NN]`).
pub(crate) fn name_dirs(projects_dir: &Path, names: &[String], taken: &[String]) -> DirSessions {
    let Some(ents) = scandir(projects_dir) else {
        return Vec::new();
    };
    let dirs: Vec<_> = ents
        .into_iter()
        .filter(|(n, p)| p.is_dir() && !n.contains("--claude-worktrees-"))
        .collect();
    let mut out: DirSessions = Vec::new();
    let mut used: HashSet<String> = taken.iter().cloned().collect();
    for n in names {
        let stem = super::text::strip_dash_digits(n.strip_prefix("tm-").unwrap_or(n));
        if stem.is_empty() {
            continue;
        }
        let suffix = format!("-{stem}");
        let mut best: Option<(f64, &String)> = None;
        for (dn, p) in &dirs {
            if used.contains(dn) || !dn.ends_with(&suffix) {
                continue;
            }
            let m = mtime(p).unwrap_or(0.0);
            if best.is_none_or(|(bm, _)| m > bm) {
                best = Some((m, dn));
            }
        }
        if let Some((_, d)) = best {
            let d = d.clone();
            used.insert(d.clone());
            push(&mut out, d, n.clone());
        }
    }
    out
}

/// `agent-*.jsonl` under `<dir>/subagents`, in `glob` order.
pub(crate) fn agent_files(session_dir: &Path) -> Vec<std::path::PathBuf> {
    scandir(&session_dir.join("subagents"))
        .unwrap_or_default()
        .into_iter()
        .filter(|(n, _)| n.starts_with("agent-") && n.ends_with(".jsonl"))
        .map(|(_, p)| p)
        .collect()
}

/// `dir_mtime(projects_dir, d)`: the newest main or subagent transcript
/// write under a transcript dir; 0 when none.
pub(crate) fn dir_mtime(projects_dir: &Path, d: &str) -> f64 {
    let mut best: f64 = 0.0;
    let Some(ents) = scandir(&projects_dir.join(d)) else {
        return best;
    };
    for (n, p) in ents {
        if p.is_file() && n.ends_with(".jsonl") {
            match mtime(&p) {
                Some(m) => best = best.max(m),
                None => return best,
            }
        } else if p.is_dir() {
            for a in agent_files(&p) {
                match mtime(&a) {
                    Some(m) => best = best.max(m),
                    None => return best,
                }
            }
        }
    }
    best
}
