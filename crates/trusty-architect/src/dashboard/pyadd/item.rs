//! The dashboard task item a new ledger task gets: `il_dashboard_sync.new_item` and what it calls (#12029 P2i).
//!
//! Why: the add form writes the item the five-minute sync would have made,
//! so the sync sees its `il` and skips it; the two must build the same
//! document. Ruling Q1 ports only `new_item`, `derived_instruction` and
//! `park_body` from the sync script, plus their callees in `datg.py`
//! (`dash_goal`, `task_priority`) and `il_remind.py` (`dashboard_field`).
//! What: pure functions over the ledger's state as JSON values. An
//! exception the script would raise is `Err("<Class>: <message>")`.
//! `dash_goal`'s warning line is appended to `warn` (the script prints it to
//! stderr). [`task_priority`] mirrors `crate::il::wip::task_priority` on
//! Python values (a missing key or an unorderable rank raises).
//! Test: `dashboard_add_recordings_replay_clean_against_the_port` (`cases-item`),
//! `new_item_parks_an_overflow_task_with_the_park_form`.

use crate::dashboard::pydb::{dict, s, set};
use crate::pyjson_load::{PyInt, PyValue};
use crate::pystr::strip;
use crate::pyval::{get, repr, truthy, type_name};

/// An exception the script raises: `<Class>: <message>`.
pub(crate) type Raised = String;

/// `v[k]`: `KeyError: 'k'` when absent, a `TypeError` on a non-dict.
pub(crate) fn key<'a>(v: &'a PyValue, k: &str) -> Result<&'a PyValue, Raised> {
    match v {
        PyValue::Dict(_) => {
            get(v, k).ok_or_else(|| format!("KeyError: {}", crate::pystr::py_repr(k)))
        }
        PyValue::List(_) => {
            Err("TypeError: list indices must be integers or slices, not str".into())
        }
        PyValue::Str(_) => Err("TypeError: string indices must be integers, not 'str'".into()),
        other => Err(format!(
            "TypeError: '{}' object is not subscriptable",
            type_name(other)
        )),
    }
}

/// `(v or "")` as text: a falsy value is `""`, a string itself; any other
/// value raises when the script calls `method` on it.
pub(crate) fn text_or_empty(v: Option<&PyValue>, method: &str) -> Result<String, Raised> {
    match v.filter(|v| truthy(v)) {
        None => Ok(String::new()),
        Some(PyValue::Str(t)) => Ok(t.clone()),
        Some(other) => Err(attr(other, method)),
    }
}

fn attr(v: &PyValue, method: &str) -> Raised {
    format!(
        "AttributeError: '{}' object has no attribute '{method}'",
        type_name(v)
    )
}

/// `iter(v)` for a list the script loops over.
pub(crate) fn items(v: &PyValue) -> Result<Vec<&PyValue>, Raised> {
    match v {
        PyValue::List(l) => Ok(l.iter().collect()),
        PyValue::Str(_) => Err("TypeError: string indices must be integers, not 'str'".into()),
        PyValue::Dict(_) => Err("TypeError: string indices must be integers, not 'str'".into()),
        other => Err(format!(
            "TypeError: '{}' object is not iterable",
            type_name(other)
        )),
    }
}

/// `park_body(note, now)`: status stays open, `parked` carries the park.
pub(crate) fn park_body(note: PyValue, now: PyValue) -> PyValue {
    let parked = dict(vec![
        ("until", PyValue::Null),
        ("choice", s("indefinite")),
        ("reason", note),
        ("at", now),
        ("by", s("architect")),
    ]);
    dict(vec![
        ("status", s("open")),
        ("parked", parked),
        ("parked_until", PyValue::Null),
    ])
}

/// `derived_instruction(title, done_when)`: `<title>.` plus ` Done when: <done_when>.`.
pub(crate) fn derived_instruction(
    title: Option<&PyValue>,
    done_when: Option<&PyValue>,
) -> Result<String, Raised> {
    let t = text_or_empty(title, "strip")?;
    let t = strip(&t).trim_end_matches('.');
    let dw = text_or_empty(done_when, "strip")?;
    let dw = strip(&dw);
    Ok(if dw.is_empty() {
        format!("{t}.")
    } else {
        format!("{t}. Done when: {}.", dw.trim_end_matches('.'))
    })
}

/// `re.sub(r"^[a-z][a-z0-9]*-", "", gid)`.
fn strip_code(gid: &str) -> &str {
    let b = gid.as_bytes();
    if !b.first().is_some_and(u8::is_ascii_lowercase) {
        return gid;
    }
    let end = b
        .iter()
        .position(|c| !(c.is_ascii_lowercase() || c.is_ascii_digit()))
        .unwrap_or(b.len());
    if b.get(end) == Some(&b'-') {
        &gid[end + 1..]
    } else {
        gid
    }
}

/// Why: a task's dashboard goal is the mapped dashboard id, never the IL id suffix (when mapped).
/// What: `datg.dash_goal(st, goal_id, task)`: the task's own `maps`, else
/// the goal's `maps` (both stripped), else the id suffix with one warning.
/// Test: `dashboard_add_recordings_replay_clean_against_the_port` (`cases-item`).
pub(crate) fn dash_goal(
    st: &PyValue,
    goal_id: Option<&PyValue>,
    task: &PyValue,
    warn: &mut String,
) -> Result<String, Raised> {
    if truthy(task) {
        let maps = text_or_empty(get(task, "maps"), "strip")?;
        if !strip(&maps).is_empty() {
            return Ok(strip(&maps).to_owned());
        }
    }
    let goal = text_or_empty(goal_id, "split")?;
    let gid = strip(goal.split(',').next().unwrap_or("")).to_owned();
    let goals = match get(st, "goals") {
        Some(g) => items(g)?,
        None => Vec::new(),
    };
    for g in goals {
        if matches!(key(g, "id")?, PyValue::Str(id) if *id == gid) {
            let maps = text_or_empty(get(g, "maps"), "strip")?;
            if !strip(&maps).is_empty() {
                return Ok(strip(&maps).to_owned());
            }
            break;
        }
    }
    let shown = if gid.is_empty() {
        goal_id.map_or_else(|| "None".to_owned(), repr)
    } else {
        crate::pystr::py_repr(&gid)
    };
    warn.push_str(&format!(
        "warning: IL goal {shown} has no dashboard goal mapping; using the id suffix \
         (fix: datg.py update {gid} --maps <dashboard goal id>)\n"
    ));
    Ok(strip_code(&gid).to_owned())
}

/// A rank as a number for `rank <= n`.
fn rank_value(v: &PyValue) -> Result<f64, Raised> {
    match v {
        PyValue::Int(PyInt::Small(n)) => Ok(*n as f64),
        PyValue::Int(PyInt::Big(t)) => Ok(if t.starts_with('-') {
            f64::MIN
        } else {
            f64::MAX
        }),
        PyValue::Bool(b) => Ok(f64::from(u8::from(*b))),
        PyValue::Float(f) => Ok(*f),
        other => Err(format!(
            "TypeError: '<=' not supported between instances of '{}' and 'int'",
            type_name(other)
        )),
    }
}

/// Why: the item carries the ledger's effective priority.
/// What: `datg.task_priority(st, t)`: an explicit 1-5 wins; else from the
/// goal's rank (1 → 2, 2-3 → 3, 4-6 → 4, else 5), the ad-hoc goal 4, no goal 5.
/// Test: `dashboard_add_recordings_replay_clean_against_the_port` (`cases-item`).
pub(crate) fn task_priority(st: &PyValue, t: &PyValue) -> Result<i64, Raised> {
    if let Some(PyValue::Int(PyInt::Small(p))) = get(t, "priority")
        && (1..=5).contains(p)
    {
        return Ok(*p);
    }
    let want = get(t, "goal");
    let mut found = None;
    for g in items(key(st, "goals")?)? {
        if crate::dashboard::pyderive::py_eq(Some(key(g, "id")?), want) {
            found = Some(g);
            break;
        }
    }
    let Some(g) = found else { return Ok(5) };
    match key(g, "title")? {
        PyValue::Str(title) if title.starts_with("Handle ad-hoc tasks") => return Ok(4),
        PyValue::Str(_) => {}
        other => return Err(attr(other, "startswith")),
    }
    let rank = rank_value(key(g, "rank")?)?;
    Ok(if rank <= 1.0 {
        2
    } else if rank <= 3.0 {
        3
    } else if rank <= 6.0 {
        4
    } else {
        5
    })
}

/// `min(rs, key=lambda r: r["at"])`: the first of the earliest `at` strings.
fn earliest<'a>(rs: &[&'a PyValue]) -> Result<Option<&'a PyValue>, Raised> {
    let mut best: Option<(&'a PyValue, &'a str)> = None;
    for r in rs {
        let at = key(r, "at")?;
        let Some((_, b)) = best else {
            best = Some((r, if let PyValue::Str(a) = at { a } else { "" }));
            continue;
        };
        let PyValue::Str(a) = at else {
            return Err(format!(
                "TypeError: '<' not supported between instances of '{}' and 'str'",
                type_name(at)
            ));
        };
        if a.as_str() < b {
            best = Some((r, a));
        }
    }
    Ok(best.map(|(r, _)| r))
}

/// Why: the item row shows the task's next reminder.
/// What: `il_remind.dashboard_field(task)`: a fired reminder first, else
/// the earliest pending one, as `{at, note, state, n, every?}`; `None` when neither.
/// Test: `dashboard_add_recordings_replay_clean_against_the_port` (`cases-item`).
pub(crate) fn dashboard_field(task: &PyValue) -> Result<Option<PyValue>, Raised> {
    let rs = match get(task, "reminders").filter(|v| truthy(v)) {
        None => Vec::new(),
        Some(v) => items(v)?,
    };
    let mut fired = Vec::new();
    let mut pend = Vec::new();
    for r in &rs {
        if matches!(key(r, "state")?, PyValue::Str(x) if x == "fired") {
            fired.push(*r);
        }
    }
    for r in &rs {
        if matches!(key(r, "state")?, PyValue::Str(x) if x == "pending") {
            pend.push(*r);
        }
    }
    let r = if fired.is_empty() {
        earliest(&pend)?
    } else {
        earliest(&fired)?
    };
    let Some(r) = r else { return Ok(None) };
    let mut out = dict(vec![
        ("at", key(r, "at")?.clone()),
        ("note", key(r, "note")?.clone()),
        ("state", key(r, "state")?.clone()),
        ("n", key(r, "n")?.clone()),
    ]);
    if let Some(every) = get(r, "every").filter(|v| truthy(v)) {
        out = set(&out, "every", every.clone());
    }
    Ok(Some(out))
}

/// `int(v)` for the task's `pct`.
fn py_int(v: &PyValue) -> Result<PyValue, Raised> {
    match v {
        PyValue::Int(_) => Ok(v.clone()),
        PyValue::Bool(b) => Ok(PyValue::Int(PyInt::Small(i64::from(*b)))),
        PyValue::Float(f) if f.is_finite() => Ok(PyValue::Int(PyInt::Small(f.trunc() as i64))),
        PyValue::Float(_) => Err("OverflowError: cannot convert float infinity to integer".into()),
        PyValue::Str(t) => {
            let clean: String = strip(t).chars().filter(|c| *c != '_').collect();
            clean
                .parse::<i64>()
                .map(|n| PyValue::Int(PyInt::Small(n)))
                .map_err(|_| {
                    format!(
                        "ValueError: invalid literal for int() with base 10: {}",
                        crate::pystr::py_repr(t)
                    )
                })
        }
        other => Err(format!(
            "TypeError: int() argument must be a string, a bytes-like object or a real number, not '{}'",
            type_name(other)
        )),
    }
}

/// Why: one constructor for the item a ledger task gets on the dashboard.
/// What: `new_item(t, goal_prefix, il)`: kind task, `il`/`task` the ledger
/// id, the title (else the id), the goal without `goal_prefix`, projects
/// `["architect"]`, session `tm-architect`, status open, `progress.pct`,
/// `done_when` when non-blank, the derived instruction; with the state the
/// mapped goal and the effective priority; the next reminder; a parked
/// task gets [`park_body`] (reason `overflow` when flagged) stamped `now`.
/// Test: `dashboard_add_recordings_replay_clean_against_the_port`,
/// `new_item_parks_an_overflow_task_with_the_park_form`.
///
/// # Errors
/// The script's exception for a value it cannot handle.
pub(crate) fn new_item(
    t: &PyValue,
    goal_prefix: &str,
    il: Option<&PyValue>,
    now: &str,
    warn: &mut String,
) -> Result<PyValue, Raised> {
    let id = key(t, "id")?.clone();
    let goal = match get(t, "goal") {
        None => String::new(),
        Some(PyValue::Str(g)) => g.clone(),
        Some(other) => return Err(attr(other, "startswith")),
    };
    let title = match get(t, "title").filter(|v| truthy(v)) {
        Some(v) => v.clone(),
        None => id.clone(),
    };
    let pct = py_int(
        get(t, "pct")
            .filter(|v| truthy(v))
            .unwrap_or(&PyValue::Int(PyInt::Small(0))),
    )?;
    let mut doc = dict(vec![
        ("kind", s("task")),
        ("il", id.clone()),
        ("task", id),
        ("title", title.clone()),
        ("goal", s(goal.strip_prefix(goal_prefix).unwrap_or(&goal))),
        ("projects", PyValue::List(vec![s("architect")])),
        ("session", s("tm-architect")),
        ("status", s("open")),
        ("progress", dict(vec![("pct", pct)])),
    ]);
    let dw = text_or_empty(get(t, "done_when"), "strip")?;
    let dw = strip(&dw).to_owned();
    if !dw.is_empty() {
        doc = set(&doc, "done_when", s(&dw));
    }
    let instruction = derived_instruction(Some(&title), Some(&s(&dw)))?;
    doc = set(&doc, "instruction", s(&instruction));
    if let Some(st) = il {
        let g = dash_goal(st, get(t, "goal"), t, warn)?;
        doc = set(&doc, "goal", s(&g));
        let p = task_priority(st, t)?;
        doc = set(&doc, "priority", PyValue::Int(PyInt::Small(p)));
    }
    if let Some(rem) = dashboard_field(t)? {
        doc = set(&doc, "reminder", rem);
    }
    if crate::pyval::is_str(get(t, "status"), "parked") {
        let reason = if get(t, "overflow").is_some_and(truthy) {
            "overflow"
        } else {
            ""
        };
        if let PyValue::Dict(pairs) = park_body(s(reason), s(now)) {
            for (k, v) in pairs {
                doc = set(&doc, &k, v);
            }
        }
    }
    Ok(doc)
}
