//! `datg.py check-dispatch`: the goal and task check on a subagent prompt
//! (`dispatch_mode`, `task_mode`, `task_problem`, `check_dispatch`).
//!
//! Why: AC1 of #12298 has `hook`, `check-dispatch` and `stamp` replay the
//! frozen Python byte for byte before the Stop and SessionStart hooks switch;
//! this is the `check-dispatch` part, and `hook` (slice 3) calls it on every
//! `Agent`/`Task` tool use.
//! What: pure functions over a loaded `state.json` ([`Json`]), a prompt and a
//! clock in microseconds. Each returns what the Python returns, or a
//! [`PyErr`] naming the exception the Python raises on a state entry of the
//! wrong shape (the hook fails open on it: no output, exit 0). The ambient
//! task mode (`task_tag.mode()`: `$TASK_TAG_MODE`, then `local/task-mode`) is a
//! parameter, so the caller owns where it comes from (#12897 moved it to
//! `[pm] task_ref_mode`). Source: Architect `scripts/datg.py` 1489-1552 at
//! freeze 78fc1e2888 (#12298: re-frozen from 2b2096bf06; these lines did not change). Unwired: `trusty-architect-il check-dispatch` still
//! refuses (Architect ruling (c)).
//! Test: `dispatch_golden_replays_against_the_port`,
//! `dispatch_golden_records_its_source` (`tests/dispatch_parity.rs`).
// #12298: S3 slice 1, ported unwired.

use super::guards::{PyErr, PyResult};
use super::json::Json;
use crate::pystr::{is_digit, is_space, is_word, py_repr};
use crate::pystrptime::strptime;
use crate::pyval::{from_json, py_str as pv_str, type_name};
use crate::tasks::track::tag::{b34, find_task_specs};

/// `datg.DEFAULT_BLOCK_AFTER`.
pub const DEFAULT_BLOCK_AFTER: &str = "2026-10-12T13:30Z";
/// [`DEFAULT_BLOCK_AFTER`] in microseconds since the epoch.
const DEFAULT_BLOCK_AFTER_US: i64 = 1_791_811_800_000_000;
/// `datg.ACTIVE`: the task states that count as open work.
const ACTIVE: [&str; 2] = ["open", "running"];
/// `task_tag.MODES`.
const TASK_MODES: [&str; 2] = ["warn", "refuse"];

fn err<T>(kind: &'static str, msg: String) -> PyResult<T> {
    Err(PyErr { kind, msg })
}

// #12298: `type_of`, `str_of`, `index`, `items` and `top_goal` are crate-visible
// so `il::hook`'s `summary` raises where the Python does.

/// `type(v).__name__`.
pub(crate) fn type_of(v: &Json) -> &'static str {
    type_name(&from_json(v))
}

/// `str(v)` (and `f"{v}"`).
pub(crate) fn str_of(v: &Json) -> String {
    pv_str(&from_json(v))
}

/// `v[key]`: `KeyError` on a dict without it, `TypeError` on a non-dict.
pub(crate) fn index<'a>(v: &'a Json, key: &str) -> PyResult<&'a Json> {
    match v {
        Json::Obj(_) => v.get(key).map_or_else(|| err("KeyError", py_repr(key)), Ok),
        Json::Str(_) => err(
            "TypeError",
            "string indices must be integers, not 'str'".to_owned(),
        ),
        Json::Arr(_) => err(
            "TypeError",
            "list indices must be integers or slices, not str".to_owned(),
        ),
        other => err(
            "TypeError",
            format!("'{}' object is not subscriptable", type_of(other)),
        ),
    }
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

/// The items `for x in st[key]` visits; a non-list is out of `load_state`'s shape.
pub(crate) fn items<'a>(st: &'a Json, key: &str) -> PyResult<&'a [Json]> {
    match index(st, key)? {
        Json::Arr(a) => Ok(a),
        other => err(
            "TypeError",
            format!("{key} is a '{}', not a list", type_of(other)),
        ),
    }
}

/// `st.get("config") or {}`: the config object, or `None` for an empty one.
fn config(st: &Json) -> PyResult<Option<&Json>> {
    match dget(st, "config")?.filter(|c| c.truthy()) {
        None => Ok(None),
        Some(c @ Json::Obj(_)) => Ok(Some(c)),
        Some(other) => err(
            "AttributeError",
            format!("'{}' object has no attribute 'get'", type_of(other)),
        ),
    }
}

/// `cfg.get(key)` on [`config`].
fn cfg_get<'a>(st: &'a Json, key: &str) -> PyResult<Option<&'a Json>> {
    Ok(config(st)?.and_then(|c| c.get(key)))
}

/// `v == s` for a JSON value and a Python `str`.
fn is(v: Option<&Json>, s: &str) -> bool {
    matches!(v, Some(Json::Str(x)) if x == s)
}

/// Why: the goal check's decision before and after the block date (`datg.dispatch_mode`).
/// What: `config.mode` when it is `warn` or `block`; else `block` once `now_us`
/// reaches `config.block_after` (or [`DEFAULT_BLOCK_AFTER`] when that is empty or
/// does not parse as `%Y-%m-%dT%H:%MZ`), and `warn` before. A non-string
/// `block_after` raises `TypeError`, as `strptime` does.
/// Test: `dispatch_golden_replays_against_the_port`.
pub fn dispatch_mode(st: &Json, now_us: i64) -> PyResult<&'static str> {
    match cfg_get(st, "mode")? {
        Some(Json::Str(m)) if m == "warn" => return Ok("warn"),
        Some(Json::Str(m)) if m == "block" => return Ok("block"),
        _ => {}
    }
    let after = match cfg_get(st, "block_after")?.filter(|v| v.truthy()) {
        None => DEFAULT_BLOCK_AFTER_US,
        Some(Json::Str(s)) => {
            strptime(s, "%Y-%m-%dT%H:%MZ").map_or(DEFAULT_BLOCK_AFTER_US, |p| p.0)
        }
        Some(other) => {
            return err(
                "TypeError",
                format!("strptime() argument 1 must be str, not {}", type_of(other)),
            );
        }
    };
    Ok(if now_us >= after { "block" } else { "warn" })
}

/// Why: the task check refuses only when the task mode says so (`datg.task_mode`).
/// What: `config.task_mode` when it is `warn` or `refuse`, else `ambient`, the
/// caller's `task_tag.mode()` (`refuse` when nothing sets it, #13308).
/// Test: `dispatch_golden_replays_against_the_port`.
pub fn task_mode(st: &Json, ambient: &str) -> PyResult<String> {
    match cfg_get(st, "task_mode")? {
        Some(Json::Str(m)) if TASK_MODES.contains(&m.as_str()) => Ok(m.clone()),
        _ => Ok(ambient.to_owned()),
    }
}

/// `datg.task_mmdd`: the `MMDD` of a task's `created`, or `None`.
fn task_mmdd(task: &Json) -> PyResult<Option<String>> {
    let c: Vec<char> = match dget(task, "created")?.filter(|v| v.truthy()) {
        Some(v) => str_of(v).chars().collect(),
        None => return Ok(None),
    };
    let digits = |r: std::ops::Range<usize>| {
        r.into_iter()
            .all(|i| c.get(i).is_some_and(|ch| is_digit(*ch)))
    };
    let ok = digits(0..4)
        && c.get(4) == Some(&'-')
        && digits(5..7)
        && c.get(7) == Some(&'-')
        && digits(8..10);
    Ok(ok.then(|| c[5..7].iter().chain(&c[8..10]).collect()))
}

/// Why: a dispatch must name a live task of this ledger (`datg.task_problem`).
/// What: `None` when the prompt's `Task:` tokens are usable; else why not. No
/// token: "names no task id", with the first open or running task as an
/// example. An own-ledger IL id must exist, not be done, and match its
/// `created` `@MMDD` stamp; a foreign or dashboard id passes on format alone.
/// Test: `dispatch_golden_replays_against_the_port`.
pub fn task_problem(st: &Json, prompt: &str) -> PyResult<Option<String>> {
    let specs = find_task_specs(prompt);
    if specs.is_empty() {
        let mut ex = None;
        // `next(...)` stops at the first open task: later entries are never read.
        for t in items(st, "tasks")? {
            let status = index(t, "status")?;
            if ACTIVE.iter().any(|a| is(Some(status), a)) {
                ex = Some(t);
                break;
            }
        }
        let eg = match ex {
            None => String::new(),
            Some(t) => match task_mmdd(t)? {
                Some(mm) => format!(" (e.g. {}@{mm})", str_of(index(t, "id")?)),
                None => format!(" (e.g. {})", str_of(index(t, "id")?)),
            },
        };
        return Ok(Some(format!(
            "names no task id. Add 'Task: <id>' for an open task{eg}, "
        )));
    }
    for sp in specs {
        if !sp.il {
            continue;
        }
        let code = match index(st, "code")? {
            Json::Str(c) => c,
            other => {
                return err(
                    "TypeError",
                    format!(
                        "unsupported operand type(s) for +: '{}' and 'str'",
                        type_of(other)
                    ),
                );
            }
        };
        if !sp.id.starts_with(&format!("{code}-")) {
            continue;
        }
        let mut found = None;
        for x in items(st, "tasks")? {
            if is(Some(index(x, "id")?), &sp.id) {
                found = Some(x);
                break;
            }
        }
        let Some(t) = found.filter(|t| !is(t.get("status"), "done")) else {
            return Ok(Some(format!("names unknown or closed task {}", sp.id)));
        };
        if let (Some(stamp), Some(mmdd)) = (sp.stamp.as_ref(), task_mmdd(t)?)
            && !stamp.is_empty()
            && *stamp != mmdd
        {
            return Ok(Some(format!(
                "names {}@{stamp} but that id was created @{mmdd} (a reused id?)",
                sp.id
            )));
        }
    }
    Ok(None)
}

/// `re.search(rf"Goal:\s*({re.escape(code)}-G[0-9a-km-np-z]{{2}})\b", prompt)`: group 1.
fn goal_in(prompt: &str, code: &str) -> Option<String> {
    let t: Vec<char> = prompt.chars().collect();
    let c: Vec<char> = code.chars().collect();
    let head = ['G', 'o', 'a', 'l', ':'];
    (0..t.len())
        .filter(|&i| t[i..].starts_with(&head))
        .find_map(|i| {
            let j = i + 5;
            let ws = t[j..].iter().take_while(|ch| is_space(**ch)).count();
            // `\s*` is greedy: the longest run first, then shorter ones.
            (0..=ws).rev().find_map(|k| {
                let s = j + k;
                let e = s + c.len() + 4;
                let hit = t[s..].starts_with(&c)
                    && t.get(s + c.len()) == Some(&'-')
                    && t.get(s + c.len() + 1) == Some(&'G')
                    && t.get(s + c.len() + 2).is_some_and(|ch| b34(*ch))
                    && t.get(s + c.len() + 3).is_some_and(|ch| b34(*ch))
                    && t.get(e).is_none_or(|ch| !is_word(*ch));
                hit.then(|| t[s..e].iter().collect())
            })
        })
}

/// Python `a < b` for the JSON values a goal `rank` holds.
// #12298: crate-visible for `il::hook_remind`'s reminder sort.
pub(crate) fn py_lt(a: &Json, b: &Json) -> PyResult<bool> {
    let num = |v: &Json| match v {
        Json::Int(n) => Some(*n as f64),
        Json::Float(f) => Some(*f),
        Json::Bool(b) => Some(f64::from(u8::from(*b))),
        _ => None,
    };
    match (a, b) {
        (Json::Int(x), Json::Int(y)) => Ok(x < y),
        (Json::Str(x), Json::Str(y)) => Ok(x < y),
        (Json::Arr(x), Json::Arr(y)) => match x.iter().zip(y).position(|(p, q)| p != q) {
            Some(i) => py_lt(&x[i], &y[i]),
            None => Ok(x.len() < y.len()),
        },
        _ => match (num(a), num(b)) {
            (Some(x), Some(y)) => Ok(x < y),
            _ => err(
                "TypeError",
                format!(
                    "'<' not supported between instances of '{}' and '{}'",
                    type_of(a),
                    type_of(b)
                ),
            ),
        },
    }
}

/// `sorted(active goals, key=rank)[0]`: the first lowest-ranked active goal.
pub(crate) fn top_goal(goals: &[Json]) -> PyResult<&Json> {
    let mut ranked: Vec<(&Json, &Json)> = Vec::new();
    for g in goals {
        if is(Some(index(g, "status")?), "active") {
            ranked.push((g, index(g, "rank")?));
        }
    }
    // A stable insertion sort: each goal goes after every rank not above its own.
    let mut sorted: Vec<(&Json, &Json)> = Vec::with_capacity(ranked.len());
    for (g, r) in ranked {
        let mut at = sorted.len();
        while at > 0 && py_lt(r, sorted[at - 1].1)? {
            at -= 1;
        }
        sorted.insert(at, (g, r));
    }
    sorted.first().map_or_else(
        || err("IndexError", "list index out of range".to_owned()),
        |(g, _)| Ok(*g),
    )
}

/// Why: the PreToolUse gate on an `Agent`/`Task` prompt (`datg.check_dispatch`).
/// What: `("allow", "")` when the ledger has no active goal. Otherwise a
/// `Goal:` line naming a non-active goal, or a prompt with neither a goal nor a
/// `Task:` token, adds a goal finding at [`dispatch_mode`]; a [`task_problem`]
/// adds a task finding, at [`dispatch_mode`] when [`task_mode`] is `refuse`,
/// else `warn`. Any finding gives `block` (if one is `block`) or `warn`, with
/// `DATG: ` and the findings joined by spaces.
/// Test: `dispatch_golden_replays_against_the_port`,
/// `check_dispatch_fails_open_on_a_malformed_goal`.
pub fn check_dispatch(
    st: &Json,
    prompt: &str,
    now_us: i64,
    ambient: &str,
) -> PyResult<(&'static str, String)> {
    let goals = items(st, "goals")?;
    let mut active: Vec<&Json> = Vec::new();
    for g in goals {
        if is(Some(index(g, "status")?), "active") {
            let id = index(g, "id")?;
            if matches!(id, Json::Arr(_) | Json::Obj(_)) {
                let t = type_of(id);
                return err(
                    "TypeError",
                    format!("cannot use '{t}' as a set element (unhashable type: '{t}')"),
                );
            }
            active.push(id);
        }
    }
    if active.is_empty() {
        return Ok(("allow", String::new()));
    }
    let code = match index(st, "code")? {
        Json::Str(c) => c,
        other => return err("TypeError", format!("re.escape got a '{}'", type_of(other))),
    };
    let m = goal_in(prompt, code);
    let (mut parts, mut decs) = (Vec::new(), Vec::new());
    let off = match &m {
        Some(g) => !active.iter().any(|a| is(Some(a), g)),
        None => find_task_specs(prompt).is_empty(),
    };
    if off {
        let top = str_of(index(top_goal(goals)?, "id")?);
        let why = m.map_or_else(
            || "names no goal id".to_owned(),
            |g| format!("names non-active goal {g}"),
        );
        parts.push(format!(
            "dispatch {why}. Start it with 'Task: <id>@MMDD' (primary), or name an active goal (e.g. {top})."
        ));
        decs.push(dispatch_mode(st, now_us)?);
    }
    if let Some(tp) = task_problem(st, prompt)? {
        parts.push(format!("dispatch {tp}."));
        decs.push(if task_mode(st, ambient)? == "refuse" {
            dispatch_mode(st, now_us)?
        } else {
            "warn"
        });
    }
    if parts.is_empty() {
        return Ok(("allow", String::new()));
    }
    let dec = if decs.contains(&"block") {
        "block"
    } else {
        "warn"
    };
    Ok((dec, format!("DATG: {}", parts.join(" "))))
}

/// Why: `datg.py check-dispatch` prints the decision and exits 2 on `block`.
/// What: `dec + (": " + msg if msg else "")` without its newline, and the exit code.
/// Test: `dispatch_golden_replays_against_the_port`.
pub fn verb_line(dec: &str, msg: &str) -> (String, i32) {
    let line = if msg.is_empty() {
        dec.to_owned()
    } else {
        format!("{dec}: {msg}")
    };
    (line, if dec == "block" { 2 } else { 0 })
}
