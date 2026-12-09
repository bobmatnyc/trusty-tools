//! A session's live registry entry and transcript readings (#12294).
//!
//! Why: every clear signal starts from the session's own transcript: the
//! context of its last assistant turn, when that turn was, and the last
//! `CTX-USE:` self-report.
//! What: [`registry_entry`] picks the newest live entry of Claude Code's
//! session registry for a tmux session; [`transcript_for`] finds
//! `<base>/*/<sid>.jsonl`; [`last_turn`], [`turn_at_or_before`] and
//! [`transcript_ctx_use`] read the transcript from the tail
//! ([`crate::self_ctx::scan_tail_with`]); [`proxy_stale`] is the
//! calibration share. Lines the script would crash on (a `message`, `usage`
//! or `content` of the wrong type, a usage count that is not an integer)
//! are skipped with one warning each (#12294).
//! Test: `ctx_use_lines_parse_like_the_regex`, `ctxwatch_goldens_replay_against_the_port`.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde_json::{Map, Value};

use super::{CtxWatchError, Warn, iso, num, parse_iso, py_str};
use crate::il::json::Json;
use crate::pyjson_file::{LoadError, load};
use crate::pystr::{digit_value, is_space, strip};
use crate::self_ctx::{USAGE_TAIL_START, scan_tail_with, truthy};

/// The last assistant turn of a transcript.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Turn {
    /// input + cache_read + cache_creation tokens.
    pub ctx: i64,
    /// Epoch seconds of its `timestamp`, `None` when it does not parse.
    pub ts: Option<f64>,
}

/// Python `int(d["pid"])` for the shapes a registry file holds.
fn pid_of(v: &Json) -> Option<i64> {
    match v {
        Json::Int(n) => Some(*n),
        Json::Float(f) if f.is_finite() => Some(f.trunc() as i64),
        Json::Bool(b) => Some(i64::from(*b)),
        Json::Str(s) => crate::poller::pyfmt::py_int(s),
        _ => None,
    }
}

/// `(d.get("updatedAt") or 0)`; `None` for a value Python cannot compare.
fn updated_at(d: &Json) -> Option<f64> {
    match d.get("updatedAt") {
        Some(v) if v.truthy() => num(v),
        _ => Some(0.0),
    }
}

/// `registry_entry(session, sessions_dir)`: the newest live registry entry
/// whose `tmux` field is `<session>:...`, or `None`.
///
/// Why: the registry maps a tmux session to its Claude `sessionId`.
/// What: reads every `*.json` in `sessions_dir`; an entry counts when its
/// `tmux` starts with `<session>:` and `alive(pid)` holds (`os.kill(pid,
/// 0)`, EPERM alive); the largest `updatedAt` wins, a later file a tie.
/// #12294: an unreadable directory, a file that does not load or is not an
/// object, a missing or bad `pid`, or an `updatedAt` that is not a number
/// warns once and is skipped (the script skips silently, or crashes on a
/// non-object file). A dead pid is skipped silently.
/// Test: `ctxwatch_goldens_replay_against_the_port` (`registry-*` cases).
pub fn registry_entry(
    session: &str,
    sessions_dir: &Path,
    alive: &dyn Fn(i64) -> bool,
    warn: Warn<'_>,
) -> Option<Json> {
    let names = match std::fs::read_dir(sessions_dir) {
        Ok(r) => r,
        // #12294: departure: the script returns None silently.
        Err(e) => {
            warn(&format!(
                "ctx-watch: warning: session registry {} is unreadable ({e})",
                sessions_dir.display()
            ));
            return None;
        }
    };
    let prefix = format!("{session}:");
    let mut best: Option<(f64, Json)> = None;
    for e in names.filter_map(Result::ok) {
        if !e.file_name().to_string_lossy().ends_with(".json") {
            continue;
        }
        let path = e.path();
        let skip = |why: &str| {
            warn(&format!(
                "ctx-watch: warning: registry file {} skipped: {why}",
                path.display()
            ));
        };
        let d = match load(&path) {
            Ok(d @ Json::Obj(_)) => d,
            // #12294: departure: the script crashes (AttributeError) on a non-object.
            Ok(_) => {
                skip("not a JSON object");
                continue;
            }
            Err(LoadError::NotFound(_)) => continue,
            Err(LoadError::Other(why)) => {
                skip(&why);
                continue;
            }
        };
        let tmux = d.get("tmux").map_or_else(String::new, |v| py_str(Some(v)));
        if !tmux.starts_with(&prefix) {
            continue;
        }
        let Some(pid) = d.get("pid").and_then(pid_of) else {
            skip("no integer pid");
            continue;
        };
        // #12294: departure: the script crashes (OverflowError) past the pid range.
        if i32::try_from(pid).is_err() {
            skip("pid out of range");
            continue;
        }
        if !alive(pid) {
            continue;
        }
        let Some(at) = updated_at(&d) else {
            skip("updatedAt is not a number");
            continue;
        };
        if best.as_ref().is_none_or(|(b, _)| at >= *b) {
            best = Some((at, d));
        }
    }
    best.map(|(_, d)| d)
}

/// `transcript_for(sid, base)`: the newest `<base>/*/<sid>.jsonl` by mtime
/// (hidden folders skipped, as `glob` does), or `None`.
///
/// # Errors
/// The `OSError` (caught) of a match whose mtime cannot be read (a broken link).
pub fn transcript_for(sid: &str, base: &Path) -> Result<Option<PathBuf>, CtxWatchError> {
    let Ok(entries) = std::fs::read_dir(base) else {
        return Ok(None);
    };
    let mut best: Option<(SystemTime, PathBuf)> = None;
    for e in entries.filter_map(Result::ok) {
        if e.file_name().to_string_lossy().starts_with('.') || !e.path().is_dir() {
            continue;
        }
        let path = e.path().join(format!("{sid}.jsonl"));
        if std::fs::symlink_metadata(&path).is_err() {
            continue;
        }
        let mtime = std::fs::metadata(&path)
            .and_then(|m| m.modified())
            .map_err(|err| CtxWatchError::os(&err, &path))?;
        // `max` keeps the first of equal keys.
        if best.as_ref().is_none_or(|(b, _)| mtime > *b) {
            best = Some((mtime, path));
        }
    }
    Ok(best.map(|(_, p)| p))
}

/// `_ctx_of(usage)`: input + cache_read + cache_creation tokens, each
/// `(usage.get(k) or 0)`; `None` when a count is not an integer.
pub fn ctx_of(usage: &Map<String, Value>) -> Option<i64> {
    let mut total: i64 = 0;
    for k in [
        "input_tokens",
        "cache_read_input_tokens",
        "cache_creation_input_tokens",
    ] {
        let n = match usage.get(k) {
            Some(v) if truthy(v) => match v {
                Value::Bool(true) => 1,
                Value::Number(n) => n.as_i64()?,
                _ => return None,
            },
            _ => 0,
        };
        total = total.checked_add(n)?;
    }
    Some(total)
}

/// What one assistant line's `message` gives, or `Err` with why the script would crash.
fn message(o: &Map<String, Value>) -> Option<Result<&Map<String, Value>, &'static str>> {
    if o.get("type").and_then(Value::as_str) != Some("assistant") {
        return None;
    }
    match o.get("message") {
        Some(Value::Object(m)) => Some(Ok(m)),
        Some(v) if truthy(v) => Some(Err("message is not an object")),
        _ => None,
    }
}

/// The usage context of an assistant line, `None` to keep scanning; a line
/// the script would crash on warns and is skipped.
fn usage_ctx(o: &Map<String, Value>, path: &Path, warn: Warn<'_>) -> Option<i64> {
    let bad = |why: &str| {
        warn(&format!(
            "ctx-watch: warning: transcript {} line skipped: {why}",
            path.display()
        ));
    };
    let m = match message(o)? {
        Ok(m) => m,
        Err(why) => {
            bad(why);
            return None;
        }
    };
    match m.get("usage") {
        Some(Value::Object(u)) if !u.is_empty() => {
            let ctx = ctx_of(u);
            // #12294: departure: the script crashes on a non-integer count, or prints a float.
            if ctx.is_none() {
                bad("a usage count is not an integer");
            }
            ctx
        }
        Some(v) if truthy(v) && !v.is_object() => {
            bad("usage is not an object");
            None
        }
        _ => None,
    }
}

fn line_ts(o: &Map<String, Value>) -> Option<f64> {
    match o.get("timestamp") {
        Some(Value::String(s)) => parse_iso(s),
        Some(Value::Number(n)) => n.as_i64().and_then(|n| parse_iso(&n.to_string())),
        _ => None,
    }
}

/// `last_turn(path)`: the context and time of the last assistant turn that
/// carries a usage, read from the tail; `None` when there is none.
///
/// # Errors
/// The `OSError` (caught) of an unreadable transcript.
pub fn last_turn(path: &Path, warn: Warn<'_>) -> Result<Option<Turn>, CtxWatchError> {
    scan_tail_with(path, USAGE_TAIL_START, |o| {
        usage_ctx(o, path, warn).map(|ctx| Turn {
            ctx,
            ts: line_ts(o),
        })
    })
    .map_err(|e| CtxWatchError::os(&e, path))
}

/// `turn_at_or_before(path, epoch)`: the context of the newest assistant
/// turn at or before `epoch` (scans the whole file backward).
///
/// # Errors
/// The `OSError` (caught) of an unreadable transcript.
pub fn turn_at_or_before(
    path: &Path,
    epoch: f64,
    warn: Warn<'_>,
) -> Result<Option<i64>, CtxWatchError> {
    scan_tail_with(path, USAGE_TAIL_START, |o| {
        if line_ts(o).is_none_or(|ts| ts > epoch) {
            // The script reads `message` before the time, `usage` only after it.
            if let Some(Err(why)) = message(o) {
                warn(&format!(
                    "ctx-watch: warning: transcript {} line skipped: {why}",
                    path.display()
                ));
            }
            return None;
        }
        usage_ctx(o, path, warn)
    })
    .map_err(|e| CtxWatchError::os(&e, path))
}

fn skip_ws(c: &[char], mut i: usize) -> usize {
    while c.get(i).is_some_and(|ch| is_space(*ch)) {
        i += 1;
    }
    i
}

fn lit(c: &[char], i: usize, word: &str) -> Option<usize> {
    let w: Vec<char> = word.chars().collect();
    (c.get(i..i + w.len())? == w.as_slice()).then_some(i + w.len())
}

/// `~(\d{1,2})%` after the `~`: the value and the index past `%`.
fn pct(c: &[char], i: usize) -> Option<(i64, usize)> {
    let n = c[i..]
        .iter()
        .take(2)
        .take_while(|ch| digit_value(**ch).is_some())
        .count();
    if n == 0 || c.get(i + n) != Some(&'%') {
        return None;
    }
    let v = c[i..i + n]
        .iter()
        .filter_map(|ch| digit_value(*ch))
        .fold(0_i64, |a, d| a * 10 + i64::from(d));
    Some((v, i + n + 1))
}

/// One match of `CTX_USE_RE` starting right after `CTX-USE:` at `i`.
fn match_at(c: &[char], i: usize) -> Option<Json> {
    let i = lit(c, skip_ws(c, i), "active")?;
    let (active, i) = pct(c, lit(c, skip_ws(c, i), "~")?)?;
    let i = lit(c, skip_ws(c, i), "\u{b7}")?;
    let i = lit(c, skip_ws(c, i), "stale")?;
    let (stale, i) = pct(c, lit(c, skip_ws(c, i), "~")?)?;
    let keep = (|| {
        let k = lit(c, skip_ws(c, i), "\u{b7}")?;
        let k = skip_ws(c, lit(c, skip_ws(c, k), "keep:")?);
        let end = c[k..]
            .iter()
            .position(|ch| *ch == '\n')
            .map_or(c.len(), |p| k + p);
        Some(c[k..end].iter().collect::<String>())
    })()
    .unwrap_or_default();
    let keep: String = strip(&keep).chars().take(160).collect();
    Some(Json::Obj(vec![
        ("active".into(), Json::Int(active)),
        ("stale".into(), Json::Int(stale)),
        ("keep".into(), Json::Str(keep)),
    ]))
}

/// `parse_ctx_use(text)`: the first `CTX-USE: active ~A% · stale ~S%[ ·
/// keep: K]` in `text` as `{active, stale, keep}` (keep stripped, at most
/// 160 characters), or `None`. `\d` and `\s` are Unicode, as in Python's `re`.
pub fn parse_ctx_use(text: &str) -> Option<Json> {
    let c: Vec<char> = text.chars().collect();
    let tag: Vec<char> = "CTX-USE:".chars().collect();
    (0..c.len())
        .filter(|&s| c[s..].starts_with(&tag))
        .find_map(|s| match_at(&c, s + tag.len()))
}

/// The text of an assistant line's `content`, `Err` where the script would crash.
fn content_text(m: &Map<String, Value>) -> Result<String, &'static str> {
    match m.get("content") {
        Some(Value::String(s)) => Ok(s.clone()),
        Some(Value::Array(items)) => {
            let mut parts = Vec::new();
            for item in items {
                if let Value::Object(o) = item {
                    match o.get("text") {
                        None => parts.push(String::new()),
                        Some(Value::String(s)) => parts.push(s.clone()),
                        Some(_) => return Err("a content text is not a string"),
                    }
                }
            }
            Ok(parts.join(" "))
        }
        // #12294: departure: the script crashes (TypeError) on these.
        Some(v) if truthy(v) && !v.is_object() => Err("content is not a list"),
        _ => Ok(String::new()),
    }
}

/// `transcript_ctx_use(path)`: the last `CTX-USE:` line of an assistant
/// message as `{active, stale, keep, at}`, or `None`.
///
/// # Errors
/// The `OSError` (caught) of an unreadable transcript; the `ValueError`
/// (caught) of a stamp `iso` cannot print.
pub fn transcript_ctx_use(path: &Path, warn: Warn<'_>) -> Result<Option<Json>, CtxWatchError> {
    let failed = RefCell::new(None);
    let found = scan_tail_with(path, USAGE_TAIL_START, |o| {
        let m = match message(o)? {
            Ok(m) => m,
            Err(why) => {
                warn(&format!(
                    "ctx-watch: warning: transcript {} line skipped: {why}",
                    path.display()
                ));
                return None;
            }
        };
        let text = match content_text(m) {
            Ok(t) => t,
            Err(why) => {
                warn(&format!(
                    "ctx-watch: warning: transcript {} line skipped: {why}",
                    path.display()
                ));
                return None;
            }
        };
        if !text.contains("CTX-USE:") {
            return None;
        }
        let mut r = parse_ctx_use(&text)?;
        match iso(line_ts(o).unwrap_or(0.0)) {
            Ok(at) => r.set("at", at),
            Err(e) => *failed.borrow_mut() = Some(e),
        }
        Some(r)
    })
    .map_err(|e| CtxWatchError::os(&e, path))?;
    match failed.into_inner() {
        Some(e) => Err(e),
        None => Ok(found),
    }
}

/// `proxy_stale(path, boundary_epoch, ctx, base)`: the share of the current
/// context already present at the last boundary turn (calibration only,
/// never a trigger), 0..=99, or `None`.
///
/// # Errors
/// As [`turn_at_or_before`].
pub fn proxy_stale(
    path: &Path,
    boundary_epoch: Option<f64>,
    ctx: i64,
    base: f64,
    warn: Warn<'_>,
) -> Result<Option<i64>, CtxWatchError> {
    let Some(b) = boundary_epoch.filter(|b| *b != 0.0) else {
        return Ok(None);
    };
    if ctx == 0 || ctx as f64 <= base {
        return Ok(None);
    }
    let Some(before) = turn_at_or_before(path, b + 60.0, warn)? else {
        return Ok(None);
    };
    let share = 100.0 * (before as f64 - base).max(0.0) / (ctx as f64 - base);
    Ok(Some((share.trunc() as i64).clamp(0, 99)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn get(text: &str) -> Option<(i64, i64, String)> {
        let r = parse_ctx_use(text)?;
        Some((r.i("active")?, r.i("stale")?, r.s("keep").to_owned()))
    }

    #[test]
    fn ctx_use_lines_parse_like_the_regex() {
        let dot = '\u{b7}';
        assert_eq!(
            get(&format!(
                "done. CTX-USE: active ~20% {dot} stale ~80% {dot} keep: PR 12 review"
            )),
            Some((20, 80, "PR 12 review".into()))
        );
        assert_eq!(
            get(&format!("CTX-USE:active~5%{dot}stale~95%")),
            Some((5, 95, String::new()))
        );
        assert_eq!(get(&format!("CTX-USE: active ~100% {dot} stale ~0%")), None);
        assert_eq!(
            get(&format!(
                "CTX-USE: x CTX-USE: active ~1% {dot} stale ~2% {dot} keep:\n  next line\nmore"
            )),
            Some((1, 2, "next line".into()))
        );
        let long = "k".repeat(200);
        assert_eq!(
            get(&format!(
                "CTX-USE: active ~1% {dot} stale ~2% {dot} keep: {long}"
            ))
            .map(|r| r.2.len()),
            Some(160)
        );
    }
}
