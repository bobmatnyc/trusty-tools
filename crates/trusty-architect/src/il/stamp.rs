//! `datg.py stamp` and the hook-warning log: the Stop hook's freshness stamp
//! (`turn_tools`, `stamp_turn`) and its helpers (`log_hook_warning`,
//! `_stamp_path`, `_read_json`, `_to_epoch`).
//!
//! Why: AC1 of #12298 has `hook`, `check-dispatch` and `stamp` replay the
//! frozen Python byte for byte before the Stop and SessionStart hooks switch;
//! this is the `stamp` part, plus the warn-path log line `hook` (slice 3)
//! writes after [`super::dispatch::check_dispatch`].
//! What: [`turn_tools`] reads the last assistant turn's `tool_use` blocks from
//! a transcript tail; [`stamp_turn`] decides whether that turn changed state
//! without an IL write and, under the ledger lock, rewrites `stamp.json` with
//! [`atomic_write`] and appends a `stale_il` notice. [`log_hook_warning`]
//! appends a `hook_warning` notice and swallows a failed write, as the Python
//! does. Where the Python raises on a value of the wrong shape, the port
//! returns the same exception as a [`PyErr`]. Source: Architect
//! `scripts/datg.py` 1553-1594 and 1662-1718 at freeze 78fc1e2888
//! (#12298: re-frozen from 2b2096bf06; these lines did not change). Unwired:
//! `trusty-architect-il stamp` still refuses (Architect ruling (c)).
//! Test: `stamp_golden_replays_against_the_port`,
//! `stamp_golden_records_its_source` (`tests/stamp_parity.rs`).
// #12298: S3 slice 2, ported unwired.

use super::error::{IlError, IlResult};
use super::guards::{PyErr, PyResult};
use super::json::{Json, obj};
use super::ledger::Ledger;
use super::ops::Ctx;
use super::store::{Paths, append_lines, atomic_write, load_state};
use crate::pyjson_load::loads;
use crate::pystr::{digit_value, is_space, is_word, py_repr, splitlines};
use crate::pystrptime::strptime;
use crate::pyval::{from_json, py_str, to_json, type_name};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// `turn_tools`' default `tail_bytes`: only the transcript's last 2 MB is read.
pub const TAIL_BYTES: u64 = 2_000_000;

/// `datg.MUTATING_TOOLS`: a tool use of any of these changes state.
pub const MUTATING_TOOLS: [&str; 9] = [
    "Edit",
    "Write",
    "MultiEdit",
    "NotebookEdit",
    "Agent",
    "Task",
    "SendMessage",
    "CronCreate",
    "CronDelete",
];

const GIT_VERBS: [&str; 11] = [
    "commit",
    "push",
    "merge",
    "rebase",
    "reset",
    "tag",
    "checkout",
    "switch",
    "cherry-pick",
    "apply",
    "am",
];
const GH_NOUNS: [&str; 4] = ["pr", "issue", "release", "run"];
const GH_VERBS: [&str; 9] = [
    "create", "merge", "close", "reopen", "edit", "comment", "review", "rerun", "cancel",
];

/// Why `stamp_turn` failed: a ledger error (`DatgError` or an `OSError`), or
/// an exception the Python raises on a value of the wrong shape.
#[derive(Debug, thiserror::Error)]
pub enum StampError {
    /// The lock, `state.json`, or the `stamp.json` write.
    #[error("{0}")]
    Il(#[from] IlError),
    /// `AttributeError`, `TypeError`, `ValueError` or `OverflowError`.
    #[error("{0}")]
    Py(#[from] PyErr),
    /// #12298: the caller withdrew the write (the bounded Stop hook ran past its budget); nothing was written.
    #[error("abandoned before the write; nothing written")]
    Abandoned,
}

fn err<T>(kind: &'static str, msg: String) -> PyResult<T> {
    Err(PyErr { kind, msg })
}

fn type_of(v: &Json) -> &'static str {
    type_name(&from_json(v))
}

/// `v.get(key)`: `AttributeError` on a non-dict.
fn dget<'a>(v: &'a Json, key: &str) -> PyResult<Option<&'a Json>> {
    match v {
        Json::Obj(_) => Ok(v.get(key)),
        other => err(
            "AttributeError",
            format!("'{}' object has no attribute 'get'", type_of(other)),
        ),
    }
}

/// `v or {}`, then `.get(key)`.
fn or_empty_get<'a>(v: Option<&'a Json>, key: &str) -> PyResult<Option<&'a Json>> {
    match v.filter(|m| m.truthy()) {
        Some(m) => dget(m, key),
        None => Ok(None),
    }
}

fn is_str(v: Option<&Json>, s: &str) -> bool {
    v.and_then(Json::as_str) == Some(s)
}

/// `_stamp_path`: `stamp.json` beside `state.json`.
pub fn stamp_path(paths: &Paths) -> &Path {
    &paths.stamp
}

/// `_read_json`: the file's JSON object; `{}` when unreadable, not JSON, or not an object.
pub fn read_json(path: &Path) -> Json {
    fs::read_to_string(path)
        .ok()
        .and_then(|t| loads(&t).ok())
        .map(|v| to_json(&v))
        .filter(|j| matches!(j, Json::Obj(_)))
        .unwrap_or(Json::Obj(Vec::new()))
}

/// `_to_epoch`: decimal digits as epoch seconds, else an ISO minute or second
/// time (`parse_ts`, with `strptime`'s case-blind literals and Unicode digits).
///
/// # Errors
/// `Invalid` (`DatgError`) for anything else.
pub fn to_epoch(v: &str) -> IlResult<f64> {
    if !v.is_empty() && v.chars().all(|c| digit_value(c).is_some()) {
        let ascii: String = v
            .chars()
            .filter_map(digit_value)
            .filter_map(|d| char::from_digit(d, 10))
            .collect();
        if let Ok(f) = ascii.parse::<f64>() {
            return Ok(f);
        }
    }
    ["%Y-%m-%dT%H:%MZ", "%Y-%m-%dT%H:%M:%SZ"]
        .iter()
        .find_map(|f| strptime(v, f))
        .map(|(us, _)| us as f64 / 1e6)
        .ok_or_else(|| {
            IlError::Invalid(format!(
                "bad time {}; use ISO YYYY-MM-DDTHH:MMZ or epoch seconds",
                py_repr(v)
            ))
        })
}

/// `log_hook_warning`: appends `{ts, session, kind: hook_warning, text}` to
/// `log.jsonl`. A failed write is dropped: the hook stays fail open and writes no state.
/// Test: `stamp_golden_replays_against_the_port`, `hook_warning_on_an_unwritable_log_is_silent`.
pub fn log_hook_warning(paths: &Paths, ctx: &Ctx, msg: &str) {
    let line = notice(ctx, "hook_warning", None, msg);
    // #12298: `except OSError: pass`.
    let _ = append_lines(&paths.log, line.as_bytes());
}

fn notice(ctx: &Ctx, kind: &str, n: Option<i64>, text: &str) -> String {
    let mut rec = obj([
        ("ts", ctx.now_iso().into()),
        ("session", ctx.env_session.clone().into()),
        ("kind", kind.into()),
    ]);
    if let Some(n) = n {
        rec.set("n", n);
    }
    rec.set("text", text);
    rec.dump() + "\n"
}

/// The transcript text `turn_tools` reads: all of it, or the last `tail`
/// bytes from the first line start. `None` when it cannot be opened or read.
fn read_tail(path: &Path, tail: u64) -> Option<String> {
    let mut f = File::open(path).ok()?;
    let meta = f.metadata().ok()?;
    if meta.is_dir() {
        return None; // `open()` raises IsADirectoryError
    }
    let mut buf = Vec::new();
    if meta.len() > tail {
        f.seek(SeekFrom::End(-i64::try_from(tail).ok()?)).ok()?;
        f.read_to_end(&mut buf).ok()?;
        let cut = buf
            .iter()
            .position(|&b| b == b'\n')
            .map_or(buf.len(), |i| i + 1);
        buf.drain(..cut);
    } else {
        f.read_to_end(&mut buf).ok()?;
    }
    Some(String::from_utf8_lossy(&buf).into_owned())
}

/// `turn_tools`: the `tool_use` blocks of the transcript's last assistant turn,
/// newest line first; `Ok(None)` when the file is unreadable.
///
/// # Errors
/// `AttributeError` on a JSON line that is not an object, or a truthy `message` that is not one.
pub fn turn_tools(path: &Path, tail_bytes: u64) -> PyResult<Option<Vec<Json>>> {
    let Some(text) = read_tail(path, tail_bytes) else {
        return Ok(None);
    };
    let mut tools = Vec::new();
    for ln in splitlines(&text).into_iter().rev() {
        let Ok(rec) = loads(ln) else { continue };
        let rec = to_json(&rec);
        let content = match rec {
            Json::Obj(_) => or_empty_get(rec.get("message"), "content")?,
            _ => None,
        };
        let kind = dget(&rec, "type")?;
        if is_str(kind, "user") {
            let ends = match content {
                Some(Json::Str(_)) => true,
                Some(Json::Arr(blocks)) => blocks
                    .iter()
                    .any(|b| matches!(b, Json::Obj(_)) && !is_str(b.get("type"), "tool_result")),
                _ => false,
            };
            if ends {
                break;
            }
        } else if is_str(kind, "assistant")
            && let Some(Json::Arr(blocks)) = content
        {
            tools.extend(
                blocks
                    .iter()
                    .filter(|b| matches!(b, Json::Obj(_)) && is_str(b.get("type"), "tool_use"))
                    .cloned(),
            );
        }
    }
    Ok(Some(tools))
}

/// Python's `\b` at `i`.
fn boundary(s: &[char], i: usize) -> bool {
    let before = i > 0 && s.get(i - 1).is_some_and(|c| is_word(*c));
    let after = s.get(i).is_some_and(|c| is_word(*c));
    before != after
}

/// The end of `w` when it starts at `i`.
fn lit(s: &[char], i: usize, w: &str) -> Option<usize> {
    let n = w.chars().count();
    let ok = s.get(i..i + n)?.iter().copied().eq(w.chars());
    ok.then_some(i + n)
}

/// `\s+` from `i`, greedy: the next token is a word, so only the longest run can match.
fn spaces1(s: &[char], i: usize) -> Option<usize> {
    let j = i + s[i.min(s.len())..]
        .iter()
        .take_while(|c| is_space(**c))
        .count();
    (j > i).then_some(j)
}

/// `\s+(w1|w2|…)` for each group in turn, then `\b`.
fn words_then_boundary(s: &[char], j: usize, groups: &[&[&str]]) -> bool {
    match groups.split_first() {
        None => boundary(s, j),
        Some((group, rest)) => spaces1(s, j).is_some_and(|k| {
            group
                .iter()
                .any(|w| lit(s, k, w).is_some_and(|e| words_then_boundary(s, e, rest)))
        }),
    }
}

/// `(^|[;&|]\s*)(rm|mv)\s` at `i`.
fn rm_mv_at(s: &[char], i: usize) -> bool {
    let tail = |k: usize| {
        ["rm", "mv"]
            .iter()
            .any(|w| lit(s, k, w).is_some_and(|e| s.get(e).is_some_and(|c| is_space(*c))))
    };
    if i == 0 && tail(0) {
        return true;
    }
    if !s.get(i).is_some_and(|c| matches!(c, ';' | '&' | '|')) {
        return false;
    }
    let k = i + 1 + s[i + 1..].iter().take_while(|c| is_space(**c)).count();
    tail(k)
}

/// `MUTATING_BASH.search(cmd)` is not `None`.
fn mutating_bash(cmd: &str) -> bool {
    let s: Vec<char> = cmd.chars().collect();
    let seq = |i: usize, head: &str, groups: &[&[&str]]| {
        boundary(&s, i) && lit(&s, i, head).is_some_and(|j| words_then_boundary(&s, j, groups))
    };
    (0..=s.len()).any(|i| {
        seq(i, "git", &[&GIT_VERBS])
            || seq(i, "gh", &[&GH_NOUNS, &GH_VERBS])
            || seq(i, "cargo", &[&["publish"]])
            || seq(i, "tmux", &[&["send-keys", "copy-mode"]]) // #14264: a send by hand starts with copy-mode
            || rm_mv_at(&s, i)
    })
}

/// Python `int(text)` for a `str`: surrounding whitespace, a sign, Unicode
/// decimal digits with single `_` between them.
fn int_of_str(text: &str) -> PyResult<i64> {
    let bad = || {
        err(
            "ValueError",
            format!("invalid literal for int() with base 10: {}", py_repr(text)),
        )
    };
    let t = text.trim_matches(is_space);
    let (neg, body) = match t.strip_prefix('-') {
        Some(b) => (true, b),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    if body.is_empty() || body.starts_with('_') || body.ends_with('_') || body.contains("__") {
        return bad();
    }
    let mut n: i64 = 0;
    for c in body.chars().filter(|c| *c != '_') {
        let Some(d) = digit_value(c) else {
            return bad();
        };
        n = match n.checked_mul(10).and_then(|m| m.checked_add(i64::from(d))) {
            Some(m) => m,
            None => return past_64_bits(),
        };
    }
    Ok(if neg { -n } else { n })
}

/// #12298: Python's `int` has no bound; the port refuses past `i64`.
fn past_64_bits<T>() -> PyResult<T> {
    err(
        "OverflowError",
        "stale_turns past 64 bits (a trusty-architect port limit)".to_owned(),
    )
}

/// `int(v or 0)`.
fn py_int(v: Option<&Json>) -> PyResult<i64> {
    match v.filter(|x| x.truthy()) {
        None => Ok(0),
        Some(Json::Bool(b)) => Ok(i64::from(*b)),
        Some(Json::Int(n)) => Ok(*n),
        Some(Json::Float(f)) if f.is_nan() => err(
            "ValueError",
            "cannot convert float NaN to integer".to_owned(),
        ),
        Some(Json::Float(f)) if f.is_infinite() => err(
            "OverflowError",
            "cannot convert float infinity to integer".to_owned(),
        ),
        Some(Json::Float(f)) if f.trunc().abs() < 9.2e18 => Ok(f.trunc() as i64),
        Some(Json::Float(_)) => past_64_bits(),
        Some(Json::Str(s)) => int_of_str(s),
        Some(other) => err(
            "TypeError",
            format!(
                "int() argument must be a string, a bytes-like object or a real number, not '{}'",
                type_of(other)
            ),
        ),
    }
}

/// `isinstance(v, int)` (a `bool` is one), as an integer.
fn int_like(v: Option<&Json>) -> Option<i64> {
    match v {
        Some(Json::Int(n)) => Some(*n),
        Some(Json::Bool(b)) => Some(i64::from(*b)),
        _ => None,
    }
}

/// Did the turn change state (`changed`), and did it run `datg.py` (`ours`)?
fn turn_effect(tools: &[Json]) -> PyResult<(bool, bool)> {
    let mut cmds = Vec::new();
    for t in tools.iter().filter(|t| is_str(t.get("name"), "Bash")) {
        let cmd = or_empty_get(t.get("input"), "command")?;
        cmds.push(cmd.map_or_else(String::new, |c| py_str(&from_json(c))));
    }
    let ours = cmds.iter().any(|c| c.contains("datg.py"));
    let mut changed = false;
    for t in tools {
        match t.get("name") {
            Some(v @ (Json::Arr(_) | Json::Obj(_))) => {
                let ty = type_of(v);
                return err(
                    "TypeError",
                    format!("cannot use '{ty}' as a set element (unhashable type: '{ty}')"),
                );
            }
            Some(Json::Str(n)) if MUTATING_TOOLS.contains(&n.as_str()) => {
                changed = true;
                break;
            }
            _ => {}
        }
    }
    changed = changed
        || cmds
            .iter()
            .filter(|c| !c.contains("datg.py"))
            .any(|c| mutating_bash(c));
    Ok((changed, ours))
}

/// Python's text of an `OSError` from the log append.
fn os_text(e: &IlError, path: &Path) -> String {
    match e {
        IlError::Io { source, .. } => crate::writers::errno_text(source, &path.to_string_lossy()),
        other => other.to_string(),
    }
}

/// `stamp_turn`, the Stop hook: when the finished turn changed state and no
/// `datg.py` write followed, count a stale turn, record `changed_epoch` and log
/// `stale_il`; a write (a `datg.py` call, or `v` past the stamp's) resets the
/// count. Returns the new stamp. A failed log append is reported in
/// `ctx.warnings` as `log write failed (<OSError>)` and the stamp is still written.
///
/// # Errors
/// A [`PyErr`] on a `transcript_path`, transcript or stamp value of the wrong
/// shape (before the lock when it is the path or the transcript); `Il` for the lock, `state.json`, or the
/// `stamp.json` write, which leaves the old stamp and no temp file.
/// Test: `stamp_golden_replays_against_the_port`,
/// `stamp_write_failure_keeps_the_old_stamp_and_leaves_no_temp`.
pub fn stamp_turn(ledger: &Ledger, payload: &Json, ctx: &mut Ctx) -> Result<Json, StampError> {
    stamp_turn_gated(ledger, payload, ctx, &|| true)
}

/// [`stamp_turn`] that asks `may_write` once, under the lock, after every read
/// and before the first write; `false` returns [`StampError::Abandoned`] with
/// nothing written (#12298: the bounded Stop hook's commit gate).
///
/// # Errors
/// As [`stamp_turn`], plus `Abandoned`.
/// Test: `a_slow_state_read_fails_the_stop_hook_open_and_writes_nothing`.
pub fn stamp_turn_gated(
    ledger: &Ledger,
    payload: &Json,
    ctx: &mut Ctx,
    may_write: &dyn Fn() -> bool,
) -> Result<Json, StampError> {
    let tools = match dget(payload, "transcript_path")?.filter(|p| p.truthy()) {
        Some(Json::Str(p)) => turn_tools(Path::new(p), TAIL_BYTES)?,
        // #12298: Python `open()`s an int (or bool) as a file descriptor; the port reads none.
        None | Some(Json::Int(_) | Json::Bool(_)) => None,
        // #12298: `open()` raises on any other truthy path, before the lock; nothing is written.
        Some(other) => {
            return Err(PyErr {
                kind: "TypeError",
                msg: format!(
                    "expected str, bytes or os.PathLike object, not {}",
                    type_of(other)
                ),
            }
            .into());
        }
    }
    .unwrap_or_default();
    let (changed, ours) = turn_effect(&tools)?;
    let _held = ledger.locked()?;
    let paths = &ledger.paths;
    let st = load_state(paths)?;
    let v = st.i("v").unwrap_or(0);
    let prev = read_json(&paths.stamp);
    let wrote = ours || int_like(prev.get("v")).is_some_and(|pv| v > pv);
    let mut stale = py_int(prev.get("stale_turns"))?;
    let mut new = obj([("v", v.into()), ("stale_turns", stale.into())]);
    if let Some(c) = prev.get("changed_epoch").filter(|c| c.truthy()) {
        new.set("changed_epoch", c.clone());
    }
    if wrote {
        stale = 0;
        new.remove("changed_epoch");
    }
    let mut line = None;
    if !wrote && changed {
        stale = stale.checked_add(1).map_or_else(past_64_bits, Ok)?;
        new.set("changed_epoch", ctx.epoch());
        let text = format!("turn changed state without an IL write ({stale} in a row)");
        line = Some(notice(ctx, "stale_il", Some(stale), &text));
    }
    new.set("stale_turns", stale);
    // #12298: past this gate the writes run; before it nothing has been written.
    if !may_write() {
        return Err(StampError::Abandoned);
    }
    if let Some(line) = line
        && let Err(e) = ledger.append_log(line.as_bytes())
    {
        ctx.warnings
            .push(format!("log write failed ({})", os_text(&e, &paths.log)));
    }
    atomic_write(&paths.stamp, (new.dump() + "\n").as_bytes(), false)?;
    Ok(new)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mutating_bash_matches_python_shapes() {
        for c in [
            "git commit -m x",
            "x && git  push",
            "gh pr create",
            "cargo publish",
            "tmux send-keys -t =a",
            "tmux copy-mode -q -t =a \\; send-keys -t =a x",
            "rm x",
            "a;mv b c",
            "a |  rm x",
            "git\u{1f}commit",
        ] {
            assert!(mutating_bash(c), "{c:?}");
        }
        for c in [
            "git status",
            "git amend",
            "agit push",
            "gh pr view",
            "  rm x",
            "ls; rm",
            "rmdir x",
            "farm x",
            "cargo publishing",
            "",
        ] {
            assert!(!mutating_bash(c), "{c:?}");
        }
    }

    #[test]
    fn int_of_str_follows_python_int() {
        assert_eq!(int_of_str(" 1_0 ").ok(), Some(10));
        assert_eq!(int_of_str("-7").ok(), Some(-7));
        assert_eq!(int_of_str("+٣").ok(), Some(3));
        for bad in ["x", "1__0", "_1", "1_", "", "+", "1.5"] {
            assert!(int_of_str(bad).is_err(), "{bad:?}");
        }
        assert_eq!(
            int_of_str("99999999999999999999").err().map(|e| e.kind),
            Some("OverflowError")
        );
    }
}
