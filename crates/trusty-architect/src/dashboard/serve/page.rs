//! The page: the shim and tokens link injected after `<head>`, the
//! `X-Page-Rev` hash, the session nav and the session-mode config.
//!
//! Why: an open tab reloads once when the served page changes, so every
//! response carries the page's hash; the page itself was written for the
//! claude.ai runtime and needs the `window.claude.use` shim.
//! What: [`inject`] (`_HEAD_OPEN` matched by hand), [`RevCache::page_rev`]
//! (`page_rev` and its `_REV_CACHE`, owned by the server), [`load_nav`],
//! [`session_config`].
//! Test: `page-*`, `live*`, `config-json`, `broken-*` in
//! `tests/dashboard_serve_parity.rs`; `head_open_matches_the_python_regex`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::pyjson_load::{PyInt, PyValue};

/// `SHIM`, byte for byte, less the task-id prefixes on its comments (`record.py` `TASK_ID`).
pub(crate) const SHIM: &str = include_str!("shim.html");

/// `tokens_link(rev)`.
pub(crate) fn tokens_link(rev: &str) -> String {
    let q = if rev.is_empty() {
        String::new()
    } else {
        format!("?v={rev}")
    };
    format!("<link rel=\"stylesheet\" href=\"/static/tokens.css{q}\">")
}

fn skip_ws(s: &str, i: usize) -> usize {
    i + s[i..].len() - s[i..].trim_start().len()
}

fn starts_ci(s: &str, i: usize, lit: &str) -> bool {
    s.get(i..i + lit.len())
        .is_some_and(|t| t.eq_ignore_ascii_case(lit))
}

/// After a tag name: `(?:\s[^>]*)?>`; the index after `>`.
fn tag_rest(s: &str, i: usize) -> Option<usize> {
    let rest = &s[i..];
    if rest.starts_with('>') {
        return Some(i + 1);
    }
    let c = rest.chars().next()?;
    if !c.is_whitespace() {
        return None;
    }
    rest.find('>').map(|j| i + j + 1)
}

/// The end of `_HEAD_OPEN.match(html)`:
/// `\s*(?:<!doctype[^>]*>\s*)?(?:<html(?:\s[^>]*)?>\s*)?<head(?:\s[^>]*)?>`, case-insensitive.
pub(crate) fn head_open(html: &str) -> Option<usize> {
    let mut i = skip_ws(html, 0);
    if starts_ci(html, i, "<!doctype")
        && let Some(j) = html[i..].find('>')
    {
        i = skip_ws(html, i + j + 1);
    }
    if starts_ci(html, i, "<html")
        && let Some(j) = tag_rest(html, i + 5)
    {
        i = skip_ws(html, j);
    }
    if starts_ci(html, i, "<head") {
        return tag_rest(html, i + 5);
    }
    None
}

/// `inject(html, rev, shim_on)`.
pub(crate) fn inject(html: &str, rev: &str, shim_on: bool) -> String {
    let mut head = tokens_link(rev);
    if shim_on {
        head.push('\n');
        head.push_str(&SHIM.replace("__PAGE_REV__", rev));
    }
    match head_open(html) {
        Some(end) => format!("{}\n{head}{}", &html[..end], &html[end..]),
        None => head + html,
    }
}

/// Why `page_rev` failed: the path that could not be read and whether it is missing.
#[derive(Debug)]
pub(crate) struct RevError {
    /// `e.filename`.
    pub(crate) path: PathBuf,
    /// `FileNotFoundError` (404) rather than another `OSError` (500).
    pub(crate) missing: bool,
}

type Stamp = Vec<(i128, u64)>;

/// `_REV_CACHE`: `{paths: (stamps, rev)}`, owned by the server.
#[derive(Debug, Default)]
pub(crate) struct RevCache {
    hits: Mutex<HashMap<Vec<PathBuf>, (Stamp, String)>>,
}

fn stamp(p: &Path) -> Result<(i128, u64), RevError> {
    let md = std::fs::metadata(p).map_err(|e| RevError {
        path: p.to_owned(),
        missing: e.kind() == std::io::ErrorKind::NotFound,
    })?;
    let ns = md
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos() as i128);
    Ok((ns, md.len()))
}

impl RevCache {
    /// `page_rev(path, extra)`: the first 16 hex of the sha1 of the files,
    /// re-read only when a file's `(mtime_ns, size)` changes.
    pub(crate) fn page_rev(&self, paths: &[PathBuf]) -> Result<String, RevError> {
        let key: Stamp = paths.iter().map(|p| stamp(p)).collect::<Result<_, _>>()?;
        if let Ok(h) = self.hits.lock()
            && let Some((k, rev)) = h.get(paths)
            && *k == key
        {
            return Ok(rev.clone());
        }
        let mut all = Vec::new();
        for p in paths {
            let data = std::fs::read(p).map_err(|e| RevError {
                path: p.clone(),
                missing: e.kind() == std::io::ErrorKind::NotFound,
            })?;
            all.extend_from_slice(&data);
        }
        let rev = crate::sha1::sha1_hex(&all)[..16].to_owned();
        if let Ok(mut h) = self.hits.lock() {
            h.insert(paths.to_vec(), (key, rev.clone()));
        }
        Ok(rev)
    }
}

/// `load_nav(path)`: `[{name, port}]` entries with a non-empty string name
/// and an integer (not bool) port; `[]` for a missing or bad file.
pub(crate) fn load_nav(path: &Path) -> PyValue {
    let Ok(text) = std::fs::read_to_string(path) else {
        return PyValue::List(Vec::new());
    };
    let Ok(PyValue::List(items)) = crate::pyjson_load::loads(&text) else {
        return PyValue::List(Vec::new());
    };
    let out = items
        .iter()
        .filter_map(|e| {
            let name = crate::pyval::get(e, "name")?;
            let port = crate::pyval::get(e, "port")?;
            match (name, port) {
                (PyValue::Str(n), PyValue::Int(_)) if !n.is_empty() => Some(PyValue::Dict(vec![
                    ("name".into(), name.clone()),
                    ("port".into(), port.clone()),
                ])),
                _ => None,
            }
        })
        .collect();
    PyValue::List(out)
}

/// `session_config(title, briefs_base, session)`.
pub fn session_config(title: &str, briefs_base: &str, session: &str) -> Vec<(String, String)> {
    let title = if !title.is_empty() {
        title.to_owned()
    } else if !session.is_empty() {
        format!("{session}: IL Dashboard")
    } else {
        "IL Dashboard".to_owned()
    };
    let src = if session.is_empty() {
        title.to_lowercase()
    } else {
        format!("{session} il dashboard").to_lowercase()
    };
    let mut slug = String::new();
    for c in src.chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            slug.push(c);
        } else if !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let slug = slug.trim_matches('-');
    let slug = if slug.is_empty() { "ledger" } else { slug };
    vec![
        ("mode".into(), "session".into()),
        ("title".into(), title),
        ("briefs_base".into(), briefs_base.into()),
        ("storage_key".into(), slug.into()),
    ]
}

/// `int` as a `PyValue`.
pub(crate) fn int(n: i64) -> PyValue {
    PyValue::Int(PyInt::Small(n))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn head_open_matches_the_python_regex() {
        assert_eq!(head_open("<head>x"), Some(6));
        assert_eq!(
            head_open("  <!DOCTYPE html>\n<HTML lang=en>\n<head data-x>y"),
            Some(46)
        );
        assert_eq!(head_open("<header>"), None);
        assert_eq!(head_open("<html><body><head>"), None);
        assert_eq!(head_open("<p>no head</p>"), None);
        assert_eq!(
            inject("<p>x</p>", "", false),
            "<link rel=\"stylesheet\" href=\"/static/tokens.css\"><p>x</p>"
        );
        let cfg = session_config("", "", "tm-a.b");
        assert_eq!(cfg[3].1, "tm-a-b-il-dashboard");
    }
}
