//! `audit()` and the denial-burst suspension (#12286).
//!
//! Why: every guard decision leaves a row in `audit.jsonl` (SPEC SU-18), and
//! five denials for one user inside ten minutes suspend that user until the
//! owner answers (SU-22). An unwritable log must deny, never allow.
//! What: [`audit`] appends one sorted-key row per non-`inactive` decision;
//! after a deny with a user, [`check_burst`] counts that user's denials in
//! the window, writes `burst.json` and appends one `escalate` row the first
//! time the count reaches five. Every error propagates to the caller, which
//! turns it into a fault deny.
//! Test: the `burst-*` and `audit-dir` goldens; `audit_error_propagates`.

use std::path::Path;

use super::decide::Decision;
use super::fsio::{append_row, exists, read_text, write_text};
use super::pyerr::PyErr;
use super::text::redact;
use super::time::{Stamp, parse_value};
use crate::pyjson_load::{PyValue, loads};
use crate::pyval::{dumps, get, type_name};

const BURST_COUNT: usize = 5;
const BURST_MINUTES: i64 = 10;
const AUDIT_CHARS: usize = 200;

fn s(v: &str) -> PyValue {
    PyValue::Str(v.to_owned())
}

/// A `json.dumps(..., sort_keys=True)` row: `pairs` sorted by key.
pub(crate) fn sorted(mut pairs: Vec<(&str, PyValue)>) -> PyValue {
    pairs.sort_by(|a, b| a.0.cmp(b.0));
    PyValue::Dict(pairs.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
}

/// `redact(text)[:n]`, counted in characters.
pub(crate) fn redact_head(text: &str, n: usize) -> String {
    redact(text).chars().take(n).collect()
}

/// `_read_rows(path)`: every line that parses as JSON.
///
/// # Errors
/// The read's `OSError` or `UnicodeDecodeError`.
fn read_rows(path: &Path) -> Result<Vec<PyValue>, PyErr> {
    if !exists(path) {
        return Ok(Vec::new());
    }
    let text = read_text(path)?;
    Ok(crate::pystr::splitlines(&text)
        .into_iter()
        .filter_map(|l| loads(l).ok())
        .collect())
}

/// `audit(d, dec, text, now)`.
///
/// Why: the audit trail is the guard's evidence (module doc).
/// What: nothing for `inactive`; else one row, then the burst check for a
/// deny that names a user.
/// Test: `audit_error_propagates`, the `burst-*` goldens.
///
/// # Errors
/// Any write or read failure, as the script raises it.
pub(crate) fn audit(d: &Path, dec: &Decision, text: &str, now: Stamp) -> Result<(), PyErr> {
    if dec.decision == "inactive" {
        return Ok(());
    }
    let row = sorted(vec![
        ("ts", s(&now.iso())),
        ("request_id", s(&dec.request_id)),
        ("user", s(&dec.user)),
        ("channel", s(&dec.channel)),
        ("class", s(&dec.cls)),
        ("target_session", s(&dec.target_session)),
        ("agent_type", s(&dec.agent_type)),
        ("decision", s(dec.decision)),
        ("rule", s(&dec.rule)),
        (
            "text_sha256",
            s(&crate::sha256::sha256_hex(text.as_bytes())),
        ),
        ("text", s(&redact_head(text, AUDIT_CHARS))),
    ]);
    append_row(&d.join("audit.jsonl"), &row)?;
    if dec.decision == "deny" && !dec.user.is_empty() {
        check_burst(d, dec, now)?;
    }
    Ok(())
}

/// `r.get(key) == want` with Python's `AttributeError` on a non-dict row.
fn row_is(r: &PyValue, key: &str, want: &str) -> Result<bool, PyErr> {
    if !matches!(r, PyValue::Dict(_)) {
        return Err(PyErr::attribute(type_name(r), "get"));
    }
    Ok(matches!(get(r, key), Some(PyValue::Str(v)) if v == want))
}

/// `burst.json` as `_check_burst` reads it: the flag's pairs, or `None`
/// when the user is already in it. A missing or undecodable flag is `{}`.
fn burst_flag(flag: &Path, user: &str) -> Result<Option<Vec<(String, PyValue)>>, PyErr> {
    if !exists(flag) {
        return Ok(Some(Vec::new()));
    }
    let bytes = std::fs::read(flag).map_err(super::fsio::os(flag))?;
    let parsed = super::fsio::decode(&bytes)
        .ok()
        .and_then(|t| loads(&t).ok());
    let member = |hit: bool, assign: &str| {
        if hit {
            Ok(None)
        } else {
            Err(PyErr::type_error(assign))
        }
    };
    match parsed {
        None => Ok(Some(Vec::new())),
        Some(PyValue::Dict(m)) => Ok((!m.iter().any(|(k, _)| k == user)).then_some(m)),
        Some(PyValue::List(items)) => member(
            items
                .iter()
                .any(|x| matches!(x, PyValue::Str(v) if v == user)),
            "list indices must be integers or slices, not str",
        ),
        Some(PyValue::Str(t)) => member(
            t.contains(user),
            "'str' object does not support item assignment",
        ),
        Some(other) => Err(PyErr::type_error(&format!(
            "argument of type '{}' is not a container or iterable",
            type_name(&other)
        ))),
    }
}

fn check_burst(d: &Path, dec: &Decision, now: Stamp) -> Result<(), PyErr> {
    let lo = now.plus_minutes(-BURST_MINUTES).instant();
    let mut n = 0;
    for r in read_rows(&d.join("audit.jsonl"))? {
        if !(row_is(&r, "user", &dec.user)? && row_is(&r, "decision", "deny")?) {
            continue;
        }
        let ts = get(&r, "ts").ok_or_else(|| PyErr::key("ts"))?;
        let t = parse_value(ts)?.instant();
        if lo < t && t <= now.instant() {
            n += 1;
        }
    }
    if n < BURST_COUNT {
        return Ok(());
    }
    let flag = d.join("burst.json");
    let mut cur = match burst_flag(&flag, &dec.user)? {
        Some(cur) => cur,
        None => return Ok(()),
    };
    cur.push((dec.user.clone(), s(&now.iso())));
    write_text(&flag, &dumps(&PyValue::Dict(cur), None, true))?;
    let text = format!("{n} denials in {BURST_MINUTES} min; user suspended");
    let row = sorted(vec![
        ("ts", s(&now.iso())),
        ("request_id", s(&dec.request_id)),
        ("user", s(&dec.user)),
        ("channel", s(&dec.channel)),
        ("decision", s("escalate")),
        ("rule", s("SU-22")),
        ("class", s("")),
        ("target_session", s("")),
        ("agent_type", s("")),
        ("text_sha256", s("")),
        ("text", s(&text)),
    ]);
    append_row(&d.join("audit.jsonl"), &row)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audit_error_propagates() {
        let dir = tempfile::tempdir().unwrap();
        let gone = dir.path().join("gone");
        let dec = Decision::new("allow", "SU-19", "allowed");
        let now = super::super::time::parse_ts("2026-11-30T12:00:00Z").unwrap();
        let e = audit(&gone, &dec, "x", now).unwrap_err();
        assert_eq!(e.class, "FileNotFoundError");
        assert!(audit(&gone, &Decision::inactive(), "x", now).is_ok());
    }
}
