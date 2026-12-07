//! `reply_check()` and `sweep()`: the reply filter and retention (#12286).
//!
//! Why: a reply to a secondary user must not leak the owner's private data
//! (SPEC SU-24), and the audit and thread logs keep 30 days, 180 for denials
//! (SU-30).
//! What: [`reply_check`] returns `(ok, reasons)` in the script's check order;
//! [`sweep`] prunes `audit.jsonl` and every `*/thread.jsonl` under a lock,
//! keeping any row it cannot date.
//! Test: the `reply-*` and `sweep*` goldens in `tests/secondary_parity.rs`.

use std::path::Path;

use super::fsio::{exists, read_text, rewrite};
use super::pyerr::PyErr;
use super::registry::load_registry;
use super::text::{money_or_goal, private_path, redact, session_names};
use super::time::{Stamp, days, parse_value};
use crate::pyjson_load::{PyValue, loads};
use crate::pystr::{is_space, splitlines};
use crate::pyval::get;

const SHINGLE_WORDS: usize = 8;
const RETAIN_DAYS: i64 = 30;
const RETAIN_DENY_DAYS: i64 = 180;

fn words(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(is_space)
        .filter(|w| !w.is_empty())
        .map(str::to_owned)
        .collect()
}

/// `reply_check(d, user, text, profile_path)`.
///
/// # Errors
/// The profile's read error, which the script does not catch.
pub(crate) fn reply_check(
    d: &Path,
    user: &str,
    text: &str,
    profile: &Path,
) -> Result<Vec<String>, PyErr> {
    let users = match load_registry(d, true) {
        Ok(u) => u,
        Err(e) => return Ok(vec![format!("registry unusable: {}", e.repr)]),
    };
    let Some(u) = users.iter().find(|u| u.name == user) else {
        return Ok(vec![format!(
            "registry unusable: {}",
            PyErr::key(user).repr
        )]);
    };
    let mut why = Vec::new();
    if private_path(text) {
        why.push("path under local/ or owner/".to_owned());
    }
    if session_names(text).iter().any(|s| !u.sessions.contains(s)) {
        why.push("session name outside the user's list".to_owned());
    }
    if money_or_goal(text) {
        why.push("dollar figure or goal id".to_owned());
    }
    if redact(text) != text {
        why.push("token-shaped string".to_owned());
    }
    if exists(profile) {
        let w = words(&read_text(profile)?);
        let hay = words(text).join(" ");
        let span = (w.len() + 1).saturating_sub(SHINGLE_WORDS);
        if (0..span).any(|i| hay.contains(&w[i..i + SHINGLE_WORDS].join(" "))) {
            why.push("text copied from the owner profile".to_owned());
        }
    }
    Ok(why)
}

/// `_prune(path, keep)`: rows removed.
fn prune(path: &Path, keep: impl Fn(&PyValue) -> Result<bool, PyErr>) -> Result<usize, PyErr> {
    if !exists(path) {
        return Ok(0);
    }
    let mut removed = 0;
    rewrite(path, |text| {
        let mut kept = Vec::new();
        for line in splitlines(text) {
            // Unparseable or undatable rows are kept, never silently dropped.
            if loads(line).map_or(true, |row| keep(&row).unwrap_or(true)) {
                kept.push(line.to_owned());
            } else {
                removed += 1;
            }
        }
        kept
    })?;
    Ok(removed)
}

/// `now - parse_ts(r["ts"])` in microseconds.
fn age(r: &PyValue, now: Stamp) -> Result<i64, PyErr> {
    let ts = match r {
        PyValue::Dict(_) => get(r, "ts").ok_or_else(|| PyErr::key("ts"))?,
        _ => return Err(PyErr::type_error("not subscriptable")),
    };
    Ok(now.instant() - parse_value(ts)?.instant())
}

/// `sweep(d, now)`: `(audit_removed, thread_removed)`.
///
/// # Errors
/// The first prune that fails; prunes before it stay done, as in the script.
pub(crate) fn sweep(d: &Path, now: Stamp) -> Result<(usize, usize), PyErr> {
    let audit_removed = prune(&d.join("audit.jsonl"), |r| {
        let deny = matches!(get(r, "decision"), Some(PyValue::Str(s)) if s == "deny");
        let limit = days(if deny { RETAIN_DENY_DAYS } else { RETAIN_DAYS });
        Ok(age(r, now)? <= limit)
    })?;
    let mut names: Vec<std::ffi::OsString> = std::fs::read_dir(d)
        .map(|it| it.filter_map(|e| e.ok().map(|e| e.file_name())).collect())
        .unwrap_or_default();
    names.sort();
    let mut thread_removed = 0;
    for n in names {
        let t = d.join(n).join("thread.jsonl");
        if exists(&t) {
            thread_removed += prune(&t, |r| Ok(age(r, now)? <= days(RETAIN_DAYS)))?;
        }
    }
    Ok((audit_removed, thread_removed))
}
