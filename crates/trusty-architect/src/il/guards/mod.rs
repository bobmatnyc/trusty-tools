//! `guards`: the Architect's `datg_guards.py` checks over an Intent Ledger (#12298).
//!
//! Why: the dispatch hook, the resume digest and `datg.py guards` read these
//! verdicts and lines; a Rust caller must give the same words, the same
//! `guards.jsonl` bytes and the same exception text where the Python raises.
//! What: a port of the frozen Architect copy (freeze `a0c198320b`). G1
//! [`policy::policy_flags`]; G2 [`card_check`], [`evidence_gaps`] and
//! [`dispatch_card`] (shadow: warn plus a `guards.jsonl` line; enforce:
//! block); G3 [`delivery::delivery_flags`]; G-5 [`delivery::delivery_gaps`];
//! G-4 [`policy::supersession_flags`]; and [`guard_lines`], which turns any
//! raised error into one `FLAG guards not checked` line. A Python exception
//! is a [`PyErr`] carrying its last traceback line. Card and goal ids are
//! hex-only, as the frozen copy is. Not wired to any entry point yet.
//! Test: `guards_golden_replays_against_the_port`, `guards_golden_records_its_source`.

pub mod delivery;
pub mod policy;
mod rx;

use std::fs::OpenOptions;
use std::io::Write as _;
use std::path::Path;

use super::json::{Json, obj};
use super::log::{Rec, log_rec, read_tail};
use super::store::Paths;
use super::time::fmt_min;
use crate::pystr::{is_space, py_repr, splitlines};
use crate::pyval::{
    from_json, get as pv_get, is_str, py_str as pv_str, repr as pv_repr, type_name,
};

/// Minutes without a write before open work counts as idle.
pub const IDLE_MIN: i64 = 15;
/// Checker or repair closes in 24 h that make a repair loop.
pub const REPAIR_LOOP: usize = 3;
/// The suffix a shadow-mode warning carries.
pub const SHADOW: &str = " (shadow: not enforced)";
/// Import hops `policy_files` follows, as Claude Code does.
pub const IMPORT_DEPTH: usize = 5;
/// Characters read from one policy file or `state.json`.
pub const READ_MAX: usize = 256 * 1024;
/// Bytes of `log.jsonl` `guard_lines` reads (`read_log(project, 262144)`).
pub const LOG_TAIL: u64 = 262_144;

/// A Python exception the frozen script would raise: its last traceback line is `{kind}: {msg}`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{kind}: {msg}")]
pub struct PyErr {
    /// The exception class, e.g. `KeyError`.
    pub kind: &'static str,
    /// `str(exception)`.
    pub msg: String,
}

/// A result that fails the way the Python raises.
pub type PyResult<T> = Result<T, PyErr>;

fn err<T>(kind: &'static str, msg: String) -> PyResult<T> {
    Err(PyErr { kind, msg })
}

/// `type(v).__name__`.
fn type_of(v: &Json) -> &'static str {
    type_name(&from_json(v))
}

/// `str(v)`.
fn str_of(v: &Json) -> String {
    pv_str(&from_json(v))
}

/// `str(d.get(k))`: `None` for a missing key.
fn str_opt(v: Option<&Json>) -> String {
    v.map_or_else(|| "None".to_owned(), str_of)
}

/// `repr(v)`.
fn repr_of(v: &Json) -> String {
    pv_repr(&from_json(v))
}

/// `v.get(key)`; a non-dict raises `AttributeError` as Python does.
// #12298: a duplicated JSON key reads its first value here; Python keeps the last.
fn dget<'a>(v: &'a Json, key: &str) -> PyResult<Option<&'a Json>> {
    match v {
        Json::Obj(_) => Ok(v.get(key)),
        other => err(
            "AttributeError",
            format!("'{}' object has no attribute 'get'", type_of(other)),
        ),
    }
}

/// `v[key]` on a dict: `KeyError` when missing.
fn index<'a>(v: &'a Json, key: &str) -> PyResult<&'a Json> {
    dget(v, key)?.map_or_else(|| err("KeyError", py_repr(key)), Ok)
}

/// `bool(v)` of `d.get(k)`.
fn truthy(v: Option<&Json>) -> bool {
    v.is_some_and(Json::truthy)
}

/// `str(v or "")`.
fn text_of(v: Option<&Json>) -> String {
    v.filter(|v| v.truthy()).map(str_of).unwrap_or_default()
}

/// The text `re.search(rx, v or "")` reads; a non-str raises `TypeError`.
fn re_text(v: Option<&Json>) -> PyResult<String> {
    match v.filter(|v| v.truthy()) {
        None => Ok(String::new()),
        Some(Json::Str(s)) => Ok(s.clone()),
        Some(other) => err(
            "TypeError",
            format!(
                "expected string or bytes-like object, got '{}'",
                type_of(other)
            ),
        ),
    }
}

/// The values `for x in (v or [])` visits: list items, dict keys or str characters.
fn iter_of(v: Option<&Json>) -> PyResult<Vec<Json>> {
    match v.filter(|v| v.truthy()) {
        None => Ok(Vec::new()),
        Some(Json::Arr(a)) => Ok(a.clone()),
        Some(Json::Obj(m)) => Ok(m.iter().map(|(k, _)| Json::Str(k.clone())).collect()),
        Some(Json::Str(s)) => Ok(s.chars().map(|c| Json::Str(c.to_string())).collect()),
        Some(other) => err(
            "TypeError",
            format!("'{}' object is not iterable", type_of(other)),
        ),
    }
}

/// Python `a == b` for JSON values (`1 == 1.0 == True`).
fn py_eq(a: &Json, b: &Json) -> bool {
    let num = |v: &Json| match v {
        Json::Int(n) => Some(*n as f64),
        Json::Float(f) => Some(*f),
        Json::Bool(b) => Some(f64::from(u8::from(*b))),
        _ => None,
    };
    match (a, b) {
        (Json::Int(x), Json::Int(y)) => x == y,
        (Json::Str(x), Json::Str(y)) => x == y,
        (Json::Null, Json::Null) => true,
        (Json::Arr(x), Json::Arr(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(p, q)| py_eq(p, q))
        }
        (Json::Obj(x), Json::Obj(y)) => {
            x.len() == y.len()
                && x.iter()
                    .all(|(k, v)| y.iter().any(|(k2, v2)| k == k2 && py_eq(v, v2)))
        }
        _ => matches!((num(a), num(b)), (Some(x), Some(y)) if x == y),
    }
}

/// A list or dict used as a dict key or set element raises `TypeError` (Python 3.14 wording).
fn hashable(v: &Json, as_what: &str) -> PyResult<()> {
    match v {
        Json::Arr(_) | Json::Obj(_) => {
            let t = type_of(v);
            err(
                "TypeError",
                format!("cannot use '{t}' as a {as_what} (unhashable type: '{t}')"),
            )
        }
        _ => Ok(()),
    }
}

/// `", ".join(t["id"] for t in items)`.
fn join_ids(items: &[&Json]) -> PyResult<String> {
    let mut out = Vec::new();
    for (n, t) in items.iter().enumerate() {
        match index(t, "id")? {
            Json::Str(s) => out.push(s.clone()),
            other => {
                return err(
                    "TypeError",
                    format!(
                        "sequence item {n}: expected str instance, {} found",
                        type_of(other)
                    ),
                );
            }
        }
    }
    Ok(out.join(", "))
}

/// `open(path, encoding="utf-8", errors="replace").read(READ_MAX)`; `None` on `OSError`.
fn read_capped(path: &Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    let text = crate::writers::universal_newlines(String::from_utf8_lossy(&bytes).into_owned());
    Some(crate::lifecycle::pyos::cut(&text, READ_MAX))
}

/// `datg_store.read_log(project, 262144)`: the parsed lines of the log's last 256 KiB.
pub fn read_log(log: &Path) -> Vec<Rec> {
    splitlines(&read_tail(log, Some(LOG_TAIL)))
        .into_iter()
        .filter_map(log_rec)
        .collect()
}

/// `guard_mode(st)`: "enforce" when `config.guard_mode` says so, else "shadow".
///
/// # Errors
/// `AttributeError` when `config` is truthy and not a dict.
pub fn guard_mode(st: &Json) -> PyResult<&'static str> {
    let empty = Json::Obj(Vec::new());
    let config = dget(st, "config")?.filter(|c| c.truthy()).unwrap_or(&empty);
    Ok(match dget(config, "guard_mode")? {
        Some(Json::Str(s)) if s == "enforce" => "enforce",
        _ => "shadow",
    })
}

/// Why: a corrupt ledger must not turn an enforced dispatch check into an allow (#10800 critic).
/// What: `raw_guard_mode`: the `state.json` text (first [`READ_MAX`] characters) parsed, its
/// `config.guard_mode`; unparsable text is "enforce" when it holds `"guard_mode": "enforce"`; an
/// unreadable file, a non-dict state or a non-dict config is "shadow".
/// Test: `guards_golden_replays_against_the_port` (the `state-` cases).
pub fn raw_guard_mode(paths: &Paths) -> &'static str {
    let Some(text) = read_capped(&paths.state) else {
        return "shadow";
    };
    match crate::pyjson_load::loads(&text) {
        Err(_) => {
            if names_enforce(&text) {
                "enforce"
            } else {
                "shadow"
            }
        }
        Ok(st) => match pv_get(&st, "config") {
            Some(c @ crate::pyjson_load::PyValue::Dict(_))
                if is_str(pv_get(c, "guard_mode"), "enforce") =>
            {
                "enforce"
            }
            _ => "shadow",
        },
    }
}

/// `re.search(r'"guard_mode"\s*:\s*"enforce"', text)`.
fn names_enforce(text: &str) -> bool {
    let skip = |s: &str| s.trim_start_matches(is_space).to_owned();
    text.match_indices("\"guard_mode\"").any(|(i, m)| {
        skip(&text[i + m.len()..])
            .strip_prefix(':')
            .is_some_and(|rest| skip(rest).starts_with("\"enforce\""))
    })
}

/// Why: shadow mode leaves a record of each card check it did not enforce (DOC-87 section 10).
/// What: `record_guard`: appends `{"ts", "session", "guard", "ref", "text"}` as `json.dumps`
/// (default separators, `ensure_ascii=False`) plus `\n` to `<dir>/guards.jsonl`. `session` is
/// `$DATG_SESSION` (or `""`), `now` the clock `now_iso()` reads. An unwritable file is ignored.
/// Test: `guards_golden_replays_against_the_port` (`card-guards-file-unwritable`).
pub fn record_guard(dir: &Path, guard: &str, text: &str, reference: &str, session: &str, now: f64) {
    let rec = obj([
        ("ts", Json::from(fmt_min(now.floor() as i64))),
        ("session", Json::from(session)),
        ("guard", Json::from(guard)),
        ("ref", Json::from(reference)),
        ("text", Json::from(text)),
    ]);
    let line = format!("{}\n", rec.dump_spaced());
    if let Ok(mut f) = OpenOptions::new()
        .append(true)
        .create(true)
        .open(dir.join("guards.jsonl"))
    {
        let _ = f.write_all(line.as_bytes()); // an unwritable file never stops the caller
    }
}

/// `dispatch_card`'s decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// No goal named, or the card is an open task under it.
    Allow,
    /// Enforce mode refused the card.
    Block,
    /// Shadow mode warned and recorded.
    Warn,
}

impl Decision {
    /// The word the Python returns.
    pub fn as_str(self) -> &'static str {
        match self {
            Decision::Allow => "allow",
            Decision::Block => "block",
            Decision::Warn => "warn",
        }
    }
}

/// `st["code"]` as `re.escape` reads it.
// #12298: a non-str code is matched as its str(); the frozen script's error for it is not reproduced.
fn code_of(st: &Json) -> PyResult<String> {
    Ok(str_of(index(st, "code")?))
}

/// Why: G2, a dispatch must name a not-done task under its goal (#10800, #11101).
/// What: `card_check(st, prompt, goal)`: `""` when `prompt` names `Task: <code>-Txx` (hex
/// digits only, as the frozen copy) for an open task under `goal`; else the message.
/// Test: `guards_golden_replays_against_the_port` (the `card-` cases).
///
/// # Errors
/// What the Python raises: `KeyError: 'code'`, `AttributeError` for a non-dict task.
pub fn card_check(st: &Json, prompt: &str, goal: &str) -> PyResult<String> {
    let code = code_of(st)?;
    let add = format!("add one with `datg.py add T --goal {goal} --title ...`");
    let Some(id) = rx::tagged_id(prompt, "Task:", &code, 'T') else {
        return Ok(format!(
            "DATG: dispatch names no work card. Add 'Task: {code}-Txx', an open task under {goal}; {add}."
        ));
    };
    let mut task = None;
    for t in iter_of(dget(st, "tasks")?)? {
        if matches!(dget(&t, "id")?, Some(Json::Str(s)) if *s == id) {
            task = Some(t);
            break;
        }
    }
    let Some(task) = task.filter(|t| !matches!(t.get("status"), Some(Json::Str(s)) if s == "done"))
    else {
        return Ok(format!("DATG: card {id} is not an open task; {add}."));
    };
    if !matches!(task.get("goal"), Some(Json::Str(s)) if s == goal) {
        return Ok(format!(
            "DATG: card {id} is under {}, not {goal}.",
            str_opt(task.get("goal"))
        ));
    }
    Ok(String::new())
}

/// Why: G2, a task closed done must cite evidence in its outcome (#10800).
/// What: `evidence_gaps(closed)`: `(id, message)` for each `("task", obj)` whose outcome
/// matches no `EVIDENCE` alternative.
/// Test: `guards_golden_replays_against_the_port` (`evidence-gaps`, `evidence-null-outcome`).
///
/// # Errors
/// What the Python raises: a non-str outcome, a `null` outcome, a missing `id`.
pub fn evidence_gaps(closed: &[(String, Json)]) -> PyResult<Vec<(Json, String)>> {
    let mut out = Vec::new();
    for (kind, o) in closed {
        if kind != "task" || rx::evidence(&re_text(dget(o, "outcome")?)?) {
            continue;
        }
        let id = index(o, "id")?.clone();
        let shown = match o.get("outcome") {
            None => py_repr(""),
            Some(Json::Str(s)) => py_repr(&crate::lifecycle::pyos::cut(s, 60)),
            Some(Json::Arr(a)) if a.is_empty() => "[]".to_owned(),
            Some(Json::Obj(_)) => return err("KeyError", "slice(None, 60, None)".to_owned()),
            Some(other) => {
                return err(
                    "TypeError",
                    format!("'{}' object is not subscriptable", type_of(other)),
                );
            }
        };
        let msg = format!(
            "DATG: {} closed with no evidence in its outcome ({shown}); cite a PR or issue (#123), \
             a SHA, a URL, a file path or a run id.",
            str_of(&id)
        );
        out.push((id, msg));
    }
    Ok(out)
}

/// Why: G2 at dispatch time, after the goal check allowed it (#10800).
/// What: `dispatch_card(project, st, prompt)`: [`Decision::Allow`] when the prompt names no
/// hex `Goal: <code>-Gxx` or the card passes [`card_check`]; else [`Decision::Block`] under
/// `config.guard_mode` enforce, or [`Decision::Warn`] (message plus [`SHADOW`]) after
/// [`record_guard`] writes the `card` line under `paths.dir`.
/// Test: `guards_golden_replays_against_the_port` (the `card-` cases).
///
/// # Errors
/// What the Python raises: `KeyError: 'code'`, a non-dict `config` or task.
pub fn dispatch_card(
    paths: &Paths,
    st: &Json,
    prompt: &str,
    session: &str,
    now: f64,
) -> PyResult<(Decision, String)> {
    let code = code_of(st)?;
    let Some(goal) = rx::tagged_id(prompt, "Goal:", &code, 'G') else {
        return Ok((Decision::Allow, String::new()));
    };
    let msg = card_check(st, prompt, &goal)?;
    if msg.is_empty() {
        return Ok((Decision::Allow, String::new()));
    }
    if guard_mode(st)? == "enforce" {
        return Ok((Decision::Block, msg));
    }
    record_guard(&paths.dir, "card", &msg, &goal, session, now);
    Ok((Decision::Warn, format!("{msg}{SHADOW}")))
}

/// Why: G1 and G3 lines for the resume digest and `datg.py guards`; a guard never breaks the digest.
/// What: `guard_lines(project, st)`: policy, supersession, then delivery flags over
/// [`read_log`] of `paths.log`; any raised error is the one line
/// `  FLAG guards not checked (<Type>: <message>)`. `home` is `$HOME`, `now` the clock.
/// Test: `guards_golden_replays_against_the_port`.
pub fn guard_lines(
    project: &str,
    paths: &Paths,
    st: &Json,
    home: Option<&str>,
    now: f64,
) -> Vec<String> {
    let all = || -> PyResult<Vec<String>> {
        let mut out = policy::policy_flags(project, st, now, home)?;
        out.extend(policy::supersession_flags(st)?);
        out.extend(delivery::delivery_flags(st, &read_log(&paths.log), now)?);
        Ok(out)
    };
    all().unwrap_or_else(|e| vec![format!("  FLAG guards not checked ({e})")])
}
