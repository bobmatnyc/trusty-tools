//! `usage.py`'s `invalidate_row`: mark a bad ledger row invalid in place
//! (#12030 P3c3).
//!
//! Why: a reading recorded under the wrong account (the old meter right
//! after a `/login`) has to leave the readings without leaving the file, so
//! the row and the reason stay for review (Architect 45a62e8470).
//! What: [`invalidate_row`] rewrites every row whose `ts` and `account`
//! equal the arguments and whose `invalid` is falsy, setting
//! `invalid: true` and `invalid_reason`, and keeps every other line as it
//! was. Crash safety: the new text goes to a temp file beside the ledger,
//! is fsynced and renamed over it, and the directory is fsynced
//! ([`crate::ledger::store::write_atomic`]); the prototype renames without
//! fsync. The whole read-modify-write holds the ledger lock
//! ([`super::ledger::lock_ledger`]), which [`super::append_ledger`] takes
//! too.
//! Divergence `invalidate_splits_lines_as_read_ledger`: the prototype splits
//! the file with `str.splitlines`, which also breaks a line at U+2028,
//! U+2029 or U+0085 inside a JSON string, so a rewrite splits such a row in
//! two and the reading is lost. The port splits at `\n` only, after the
//! universal-newline translation, which is how `read_ledger` reads lines.
//! Test: `invalidate_row_matches_python_goldens`,
//! `invalidate_keeps_a_row_holding_a_line_separator`
//! (`tests/parity_usage_writers.rs`).

use std::fs;
use std::path::Path;

use super::ledger::lock_ledger;
use crate::error::UsageError;
use crate::ledger::store::write_atomic;
use crate::pyjson_load::{PyValue, loads};
use crate::pyval::{dumps, get, truthy};
use crate::writers::universal_newlines;

fn io_err<'a>(
    what: &'static str,
    path: &'a Path,
) -> impl FnOnce(std::io::Error) -> UsageError + 'a {
    move |source| UsageError::Io {
        what,
        path: path.to_owned(),
        source,
    }
}

/// Sets `key` to `value` where the dict holds it, else appends it, as a
/// Python dict assignment does.
fn assign(pairs: &mut Vec<(String, PyValue)>, key: &str, value: PyValue) {
    match pairs.iter_mut().find(|(k, _)| k == key) {
        Some(slot) => slot.1 = value,
        None => pairs.push((key.to_owned(), value)),
    }
}

/// The lines of `text` as `read_ledger` iterates them: split at `\n`, the
/// final newline ending the last line rather than starting an empty one.
fn ledger_lines(text: &str) -> Vec<&str> {
    if text.is_empty() {
        return Vec::new();
    }
    text.strip_suffix('\n')
        .unwrap_or(text)
        .split('\n')
        .collect()
}

/// The rewritten line when `line` is a dict row of (`ts`, `account`) whose
/// `invalid` is falsy, else `None`.
fn mark(line: &str, ts: &str, account: &str, reason: &str) -> Option<String> {
    let row = loads(line).ok()?;
    let is = |key: &str, want: &str| matches!(get(&row, key), Some(PyValue::Str(s)) if s == want);
    if !is("ts", ts) || !is("account", account) || get(&row, "invalid").is_some_and(truthy) {
        return None;
    }
    let PyValue::Dict(mut pairs) = row else {
        return None;
    };
    assign(&mut pairs, "invalid", PyValue::Bool(true));
    assign(
        &mut pairs,
        "invalid_reason",
        PyValue::Str(reason.to_owned()),
    );
    Some(dumps(&PyValue::Dict(pairs), None, false))
}

/// `invalidate_row(ts, account, reason, path)`: the number of rows marked.
/// Nothing is written when none matches, so a file with `\r\n` lines keeps
/// them; a rewrite writes every line with `\n` and a final newline.
///
/// # Errors
/// [`UsageError::Io`] when the ledger is missing or unreadable (the
/// prototype raises `FileNotFoundError` / `OSError`); [`UsageError::NotUtf8`];
/// [`UsageError::Store`] when the lock is not granted or the temp file,
/// fsync or rename fails. On every error the ledger keeps its old bytes and
/// no count is returned.
///
/// Test: `invalidate_row_matches_python_goldens`,
/// `invalidate_refuses_while_the_ledger_lock_is_held`,
/// `invalidate_in_a_read_only_directory_leaves_the_ledger`.
pub fn invalidate_row(
    ledger: &Path,
    ts: &str,
    account: &str,
    reason: &str,
) -> Result<usize, UsageError> {
    // Checked before the lock, which would create a missing directory.
    fs::metadata(ledger).map_err(io_err("read", ledger))?;
    let _lock = lock_ledger(ledger)?;
    let bytes = fs::read(ledger).map_err(io_err("read", ledger))?;
    let text = String::from_utf8(bytes).map_err(|_| UsageError::NotUtf8(ledger.to_owned()))?;
    let text = universal_newlines(text);
    let mut lines: Vec<String> = ledger_lines(&text).into_iter().map(str::to_owned).collect();
    let mut marked = 0;
    for line in &mut lines {
        if let Some(new) = mark(line, ts, account, reason) {
            *line = new;
            marked += 1;
        }
    }
    if marked > 0 {
        let mut out = lines.join("\n");
        out.push('\n');
        write_atomic(ledger, out).map_err(UsageError::Store)?;
    }
    Ok(marked)
}
