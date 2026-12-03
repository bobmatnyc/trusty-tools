//! The read-only `tasks.db` access and the inbox reads of
//! `dashboard_tasks.py`.
//!
//! Why: the Tasks view reads SQL only; the crate links no SQLite (#9171
//! A1), so each query runs through the host `sqlite3` opened `-readonly`
//! (nothing can be written, not even a journal), as `track_events` does.
//! What: [`query`] (one `SELECT`, columns aliased `c0..`, rows back as
//! JSON; a failure is the `sqlite3.DatabaseError` or `OperationalError`
//! Python raises), [`real`] (a `quote()`d REAL back to its exact double),
//! [`lit`] (a float as an SQL literal) and [`rc_urls`].
//! Test: `tasks_matches_python_goldens`, `tasks_stream_matches_python_goldens`
//! (tests/views_parity.rs).
// #12299: W4b slice 2.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use serde_json::Value;

use super::ViewsError;
use crate::pystr::{is_space, is_word};

/// The longest a single query may run.
const QUERY_TIMEOUT: Duration = Duration::from_secs(60);

/// The class and message of a failed `sqlite3` run, as Python's `sqlite3`
/// module would raise them: `SQLITE_CORRUPT` (11) and `SQLITE_NOTADB` (26)
/// are `DatabaseError`, the rest `OperationalError`.
pub(super) fn sql_error(stderr: &str) -> ViewsError {
    // #12299: a parse error is followed by the SQL and a caret line, both
    // indented; the message is the last unindented line.
    let last = stderr
        .lines()
        .rfind(|l| !l.trim().is_empty() && !l.starts_with(char::is_whitespace))
        .unwrap_or_default()
        .trim();
    let mut msg = last.strip_prefix("Error: ").unwrap_or(last);
    for pre in ["Parse error", "Runtime error", "near line"] {
        if let Some(rest) = msg.strip_prefix(pre)
            && let Some((_, tail)) = rest.split_once(": ")
        {
            msg = tail;
        }
    }
    for pre in ["in prepare, ", "stepping, "] {
        msg = msg.strip_prefix(pre).unwrap_or(msg);
    }
    let (body, code) = match msg.rsplit_once(" (") {
        Some((b, c))
            if c.ends_with(')') && c[..c.len() - 1].bytes().all(|x| x.is_ascii_digit()) =>
        {
            (b, c[..c.len() - 1].parse::<u32>().ok())
        }
        _ => (msg, None),
    };
    let corrupt = matches!(code, Some(11 | 26))
        || body.contains("file is not a database")
        || body.contains("database disk image is malformed");
    let class = if corrupt {
        "DatabaseError"
    } else {
        "OperationalError"
    };
    ViewsError::new(class, body)
}

/// Why: one read-only `SELECT` against `tasks.db`.
/// What: runs `sqlite3 -readonly -json` with a 5 s busy timeout; each row's
/// columns must be aliased `c0`, `c1`, ... and come back in that order.
/// Test: `tasks_matches_python_goldens`.
///
/// # Errors
/// The `sqlite3` failure as Python's exception; a missing or failed
/// `sqlite3` binary or unreadable output is an `OperationalError` (the
/// view raises, never renders a partial answer).
pub(crate) fn query(db: &Path, sql: &str) -> Result<Vec<Vec<Value>>, ViewsError> {
    let mut cmd = Command::new("sqlite3");
    cmd.args(["-batch", "-bail", "-noheader", "-readonly", "-json"])
        .args(["-cmd", ".timeout 5000"])
        .arg(db);
    let run = crate::process::run_bounded_input(
        cmd,
        Some(format!("{sql};\n").into_bytes()),
        QUERY_TIMEOUT,
    );
    let done = match run {
        Ok(d) if d.status.success() => d,
        Ok(d) => return Err(sql_error(&String::from_utf8_lossy(&d.stderr))),
        Err(e) => {
            let why = match e {
                crate::process::RunFailure::Spawn(e) => format!("sqlite3 did not start: {e}"),
                crate::process::RunFailure::Timeout => "sqlite3 timed out".to_owned(),
                crate::process::RunFailure::Wait(e) => format!("sqlite3 wait failed: {e}"),
            };
            return Err(ViewsError::new("OperationalError", why));
        }
    };
    let out = String::from_utf8_lossy(&done.stdout);
    if out.trim().is_empty() {
        return Ok(Vec::new());
    }
    let rows: Vec<Value> = serde_json::from_str(&out)
        .map_err(|e| ViewsError::new("OperationalError", format!("sqlite3 output: {e}")))?;
    Ok(rows
        .iter()
        .map(|r| {
            (0..)
                .map_while(|i| r.get(format!("c{i}")).cloned())
                .collect()
        })
        .collect())
}

/// A `quote()`d REAL (or a plain number) as its exact double.
pub(crate) fn real(v: &Value) -> Option<f64> {
    match v {
        Value::String(s) => s.parse().ok(),
        Value::Number(n) => n.as_f64(),
        _ => None,
    }
}

/// An integer column (`sum`, `count`); a stored REAL is truncated as
/// Python's `int()` would.
pub(crate) fn int_col(v: &Value) -> i64 {
    match v {
        Value::Number(n) => n
            .as_i64()
            .or_else(|| n.as_f64().map(|f| f.trunc() as i64))
            .unwrap_or(0),
        _ => 0,
    }
}

/// A text column (`NULL` reads as `None`).
pub(crate) fn text_col(v: &Value) -> Option<String> {
    v.as_str().map(str::to_owned)
}

/// `x` as the SQL literal Python's bound float would compare as.
pub(crate) fn lit(x: f64) -> String {
    if x.is_nan() {
        "NULL".to_owned()
    } else if x.is_infinite() {
        if x > 0.0 { "1e999" } else { "-1e999" }.to_owned()
    } else {
        crate::poller::pyfmt::py_float_repr(x)
    }
}

/// A string as an SQL literal.
pub(crate) fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// The first `RC_LINE` match of a line
/// (`(\S+) rc: (https://claude\.ai/code/session_\w+)`).
fn rc_match(line: &str) -> Option<(String, String)> {
    const MID: &str = " rc: https://claude.ai/code/session_";
    let mut from = 0;
    while let Some(i) = line[from..].find(MID).map(|i| i + from) {
        let head = &line[..i];
        let name_start = head
            .char_indices()
            .rev()
            .find(|(_, c)| is_space(*c))
            .map_or(0, |(j, c)| j + c.len_utf8());
        let tail = &line[i + MID.len()..];
        let word: String = tail.chars().take_while(|c| is_word(*c)).collect();
        if name_start < i && !word.is_empty() {
            let url = format!("{}{word}", &MID[5..]);
            return Some((head[name_start..].to_owned(), url));
        }
        from = i + 1;
    }
    None
}

/// Why: `rc_urls(inbox)`: `{tm session: newest Remote Control URL}` from
/// `inbox/relaunch.log` (later lines win).
/// What: the log is read with undecodable bytes replaced; a missing or
/// unreadable log is `{}`.
/// Test: `tasks_matches_python_goldens`.
pub(crate) fn rc_urls(inbox: &Path) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let Ok(bytes) = std::fs::read(inbox.join("relaunch.log")) else {
        return out;
    };
    let text = crate::writers::universal_newlines(String::from_utf8_lossy(&bytes).into_owned());
    for line in text.split('\n') {
        if let Some((name, url)) = rc_match(line) {
            out.insert(name, url);
        }
    }
    out
}
