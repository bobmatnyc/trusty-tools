//! Small file and text helpers the W3d2 ports share.
//!
//! Why: the work driver, the goal reconcile, the factory check and the
//! steering log each read a JSON state, append JSON lines and stamp a UTC
//! time, with the same Python spellings.
//! What: [`gm_iso`] (`time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(t))`),
//! [`ascii`] (`json.dumps`' default `ensure_ascii=True` over a
//! [`Json::dump_spaced`] text), [`read_state`] (an absent file is `None`, an
//! unreadable or corrupt one is an error), [`append_lines`] and
//! [`atomic_write`], and [`DashWrite`] with [`record_dash_writes`] (the
//! planned dashboard updates, appended to the trial store's dashboard log by
//! [`append_dash_lines`], which creates no file for no update).
//! Test: `work_driver_matches_python`, `work_driver_corrupt_state_fails_closed`.
// #12293: W3d2 tasks part 2.

use std::io::Write as _;
use std::path::Path;

use super::shadow::ShadowRoot;
use crate::il::json::{Json, obj};

/// `time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(t))`.
pub fn gm_iso(t: f64) -> String {
    chrono::DateTime::from_timestamp(t.floor() as i64, 0)
        .map(|d| d.format("%Y-%m-%dT%H:%M:%SZ").to_string())
        .unwrap_or_default()
}

/// `json.dumps(v)` with `ensure_ascii=True`: every non-ASCII character of
/// `text` (which only occurs inside strings) as `\uXXXX`.
pub fn ascii(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_ascii() {
            out.push(c);
            continue;
        }
        let mut buf = [0u16; 2];
        for unit in c.encode_utf16(&mut buf) {
            out.push_str(&format!("\\u{unit:04x}"));
        }
    }
    out
}

/// `json.dumps(v)` (default separators, `ensure_ascii=True`).
pub fn dumps(v: &Json) -> String {
    ascii(&v.dump_spaced())
}

/// A JSON state file: `Ok(None)` when absent.
///
/// # Errors
/// `"<path>: <reason>"` when it cannot be read or does not parse.
pub fn read_state(path: &Path) -> Result<Option<Json>, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Json::parse(&text)
            .map(Some)
            .map_err(|e| format!("{}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// Appends `lines` (each without its newline) to `path`, creating it and
/// its directory; an empty batch still creates the file, as `open("a")` does.
///
/// # Errors
/// `"<path>: <reason>"`.
pub fn append_lines(path: &Path, lines: &[String]) -> Result<(), String> {
    let err = |e: std::io::Error| format!("{}: {e}", path.display());
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(err)?;
    }
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(err)?;
    let mut text = String::new();
    for l in lines {
        text.push_str(l);
        text.push('\n');
    }
    f.write_all(text.as_bytes()).map_err(err)
}

/// Writes `text` to `<path>.tmp`, then renames it over `path`.
///
/// # Errors
/// `"<path>: <reason>"`; a failed write removes the temp file.
pub fn atomic_write(path: &Path, text: &str) -> Result<(), String> {
    let err = |e: std::io::Error| format!("{}: {e}", path.display());
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(err)?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = std::path::PathBuf::from(tmp);
    std::fs::write(&tmp, text)
        .and_then(|()| std::fs::rename(&tmp, path))
        .map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            err(e)
        })
}

/// One store write the script would make (`update` pinned to a version, or
/// `set` of a new document at version 0).
#[derive(Debug, Clone, PartialEq)]
pub struct DashWrite {
    /// `update` or `set`.
    pub op: &'static str,
    /// The collection.
    pub coll: &'static str,
    /// The document id.
    pub id: String,
    /// `if_version` of an update, `version` of a set.
    pub version: i64,
    /// The patch or the new document.
    pub data: Json,
}

impl DashWrite {
    /// The write as one JSON object (`{"op", "coll", "id", "if_version"|"version", "data"}`).
    pub fn to_json(&self) -> Json {
        let vkey = if self.op == "set" {
            "version"
        } else {
            "if_version"
        };
        obj([
            ("op", self.op.into()),
            ("coll", self.coll.into()),
            ("id", self.id.as_str().into()),
            (vkey, Json::Int(self.version)),
            ("data", self.data.clone()),
        ])
    }
}

/// Appends `writes` to `<shadow>/dashboard-writes.jsonl`.
///
/// # Errors
/// The append failure.
pub fn record_dash_writes(shadow: &ShadowRoot, writes: &[DashWrite]) -> Result<(), String> {
    let lines: Vec<String> = writes.iter().map(|w| ascii(&w.to_json().dump())).collect();
    append_dash_lines(shadow, &lines)
}

/// Why: the scripts write one store update at a time, so no update means no
/// trial log (#12471: a dry run created an empty one).
/// What: appends `lines` to `<shadow>/dashboard-writes.jsonl`; no lines, no file.
/// Test: `cli_dry_runs_create_no_dashboard_log`, `steer_records_no_log_for_no_writes`.
///
/// # Errors
/// The append failure.
pub fn append_dash_lines(shadow: &ShadowRoot, lines: &[String]) -> Result<(), String> {
    if lines.is_empty() {
        return Ok(());
    }
    append_lines(&shadow.dashboard_writes(), lines)
}

/// A JSON number as `f64` (`int` or `float`), else `None`.
pub fn num(v: &Json) -> Option<f64> {
    match v {
        Json::Int(n) => Some(*n as f64),
        Json::Float(f) => Some(*f),
        _ => None,
    }
}

/// Python `fnmatch.fnmatchcase(name, pat)`: `*`, `?`, `[seq]`, `[!seq]`.
pub fn fnmatchcase(name: &str, pat: &str) -> bool {
    let n: Vec<char> = name.chars().collect();
    let p: Vec<char> = pat.chars().collect();
    glob(&n, &p)
}

fn glob(n: &[char], p: &[char]) -> bool {
    let Some((&first, rest)) = p.split_first() else {
        return n.is_empty();
    };
    match first {
        '*' => (0..=n.len()).any(|k| glob(&n[k..], rest)),
        '?' => !n.is_empty() && glob(&n[1..], rest),
        '[' => match class(rest) {
            Some((set, after)) => {
                n.first().is_some_and(|c| set(*c)) && glob(&n[1..], &p[1 + after..])
            }
            None => n.first() == Some(&'[') && glob(&n[1..], rest),
        },
        c => n.first() == Some(&c) && glob(&n[1..], rest),
    }
}

/// `[...]` after the `[`: the matcher and the length up to and including `]`.
#[allow(clippy::type_complexity)]
fn class(p: &[char]) -> Option<(Box<dyn Fn(char) -> bool>, usize)> {
    let mut i = 0;
    let neg = p.first() == Some(&'!');
    if neg {
        i += 1;
    }
    if p.get(i) == Some(&']') {
        i += 1;
    }
    let close = i + p[i..].iter().position(|c| *c == ']')?;
    let start = usize::from(neg);
    let body: Vec<char> = p[start..close].to_vec();
    let mut ranges = Vec::new();
    let mut k = 0;
    while k < body.len() {
        if k + 2 < body.len() && body[k + 1] == '-' {
            ranges.push((body[k], body[k + 2]));
            k += 3;
        } else {
            ranges.push((body[k], body[k]));
            k += 1;
        }
    }
    let f = move |c: char| ranges.iter().any(|(a, b)| *a <= c && c <= *b) != neg;
    Some((Box::new(f), close + 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fnmatchcase_matches_python() {
        // Values printed by Python's fnmatch.fnmatchcase.
        for (n, p, want) in [
            ("tm-a", "tm-*", true),
            ("tm-", "tm-?", false),
            ("tm-xz", "tm-[xy]z", true),
            ("tm-zz", "tm-[!xy]z", true),
            ("tm-xz", "tm-[!xy]z", false),
            ("a]", "[]]]", false),
            ("]]", "[]]]", true),
            ("b", "[a-c]", true),
            ("[x", "[x", true),
            ("TM-A", "tm-*", false),
        ] {
            assert_eq!(fnmatchcase(n, p), want, "{n} {p}");
        }
    }

    #[test]
    fn ascii_escapes_like_json_dumps() {
        assert_eq!(ascii("a\u{e9}\u{1f600}"), "a\\u00e9\\ud83d\\ude00");
        assert_eq!(gm_iso(1_795_176_000.9), "2026-11-20T12:00:00Z");
    }
}
