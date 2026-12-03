//! `dashboard_feed.py`, the read side: agent and token usage per session.
//!
//! Why: the dashboard's session rows show each session's active and parked
//! subagents, its output tokens over 1 h and 24 h, its cost units and its
//! context size; the fleet row sums them. The poller runs the script every
//! cycle; this is its port (#12299 W4b slice 5).
//! What: [`build_feed`] reads the token watcher's state and hourly rollup
//! (`token_watch.report`, `load_state`), counts unfinished subagent
//! transcripts under each transcript root (active within `PARK_AFTER`
//! seconds, parked up to `PARK_MAX`), maps session ids to tmux names and
//! adds the poller's live pane state. It answers `{"sessions", "fleet"}` with
//! Python's value types (an `int` sum stays an `int`). Every path, the clock
//! and the name map are parameters; nothing here reads the environment.
//! Errors the script lets escape are [`ViewsError`]s with its class and text.
//! Test: `feed_matches_python_goldens` (tests/views_parity.rs).
// #12299: W4b slice 5, dashboard_feed.py.

use std::collections::HashMap;

// #12299: crate-internal; no test crate reads them, and nothing reads
// `agent_finished` or the `PARK_*` constants through this path.
pub(crate) use super::feed_agents::{AgentCounts, count_agents};

use super::feed_num::{Num, add_to, num_operand, py_round, sum_list};
use super::{ViewsError, dict, load_json, text};
use crate::pyjson_load::PyValue;
use crate::pyval::{dumps_compact, get, truthy, type_name};

/// The usage keys of `zero`, in its order.
const ZERO_KEYS: [&str; 6] = [
    "agents_active",
    "agents_parked",
    "out_tokens_1h",
    "out_tokens_24h",
    "units_24h",
    "ctx_k",
];

/// What [`build_feed`] reads.
#[derive(Debug, Clone, Default)]
pub struct FeedInputs {
    /// `now` (Unix seconds).
    pub now: f64,
    /// The transcript roots, in order (repeats are scanned once).
    pub bases: Vec<String>,
    /// `{session id: tmux name}` in the registry's order.
    pub names: Vec<(String, String)>,
    /// The token watcher's state file.
    pub state_path: String,
    /// The token watcher's hourly rollup.
    pub hourly_path: String,
    /// The `--live` document as JSON text, when one was read.
    pub live: Option<String>,
}

fn err(class: &str, msg: impl Into<String>) -> ViewsError {
    ViewsError::new(class, msg)
}

fn key_error(key: &str) -> ViewsError {
    err("KeyError", crate::pystr::py_repr(key))
}

/// `d[key]` of a dict, with Python's errors.
pub(crate) fn item<'a>(d: &'a PyValue, key: &str) -> Result<&'a PyValue, ViewsError> {
    match d {
        PyValue::Dict(_) => get(d, key).ok_or_else(|| key_error(key)),
        PyValue::List(_) => Err(err(
            "TypeError",
            "list indices must be integers or slices, not str",
        )),
        PyValue::Str(_) => Err(err(
            "TypeError",
            "string indices must be integers, not 'str'",
        )),
        other => Err(err(
            "TypeError",
            format!("'{}' object is not subscriptable", type_name(other)),
        )),
    }
}

/// `v.get(key)` with `AttributeError` for a non-dict.
fn dget<'a>(v: &'a PyValue, key: &str) -> Result<Option<&'a PyValue>, ViewsError> {
    super::get_attr(v, key)
}

/// `token_watch.load_state(path)`: a missing or unparsable file is a fresh
/// state; the state's keys are added when absent.
///
/// # Errors
/// `AttributeError` when the file holds JSON that is not an object.
pub(crate) fn load_state(path: &str) -> Result<PyValue, ViewsError> {
    let fresh = || -> Vec<(String, PyValue)> {
        let empty = || PyValue::Dict(Vec::new());
        let zero = || super::int(0);
        vec![
            ("files".into(), empty()),
            ("seen".into(), PyValue::List(Vec::new())),
            ("open".into(), empty()),
            ("fleet".into(), empty()),
            ("fired".into(), empty()),
            ("starts".into(), empty()),
            ("miss_count".into(), empty()),
            ("parse_errors".into(), zero()),
            ("lines".into(), zero()),
        ]
    };
    match load_json(path) {
        Err(_) => Ok(PyValue::Dict(fresh())),
        Ok(PyValue::Dict(mut pairs)) => {
            for (k, v) in fresh() {
                if !pairs.iter().any(|(x, _)| *x == k) {
                    pairs.push((k, v));
                }
            }
            Ok(PyValue::Dict(pairs))
        }
        Ok(other) => Err(err(
            "AttributeError",
            format!(
                "'{}' object has no attribute 'setdefault'",
                type_name(&other)
            ),
        )),
    }
}

/// `.items()` / `.values()` of a value the script expects to be a dict.
fn dict_items<'a>(v: &'a PyValue, what: &str) -> Result<&'a [(String, PyValue)], ViewsError> {
    match v {
        PyValue::Dict(p) => Ok(p),
        other => Err(err(
            "AttributeError",
            format!("'{}' object has no attribute '{what}'", type_name(other)),
        )),
    }
}

/// `main_ctx(state)`: `{session id: context tokens}` of each session's
/// newest main transcript (the sum of its last `recent` row).
///
/// # Errors
/// The script's errors for a wrong-shape state.
fn main_ctx(state: &PyValue) -> Result<Vec<(PyValue, Num)>, ViewsError> {
    let files = get(state, "files")
        .cloned()
        .unwrap_or(PyValue::Dict(Vec::new()));
    let mut best: Vec<(PyValue, PyValue, Num)> = Vec::new();
    for (_, f) in dict_items(&files, "values")? {
        let kind = dget(f, "kind")?;
        let recent = dget(f, "recent")?;
        let last_ts = dget(f, "last_ts")?;
        if !crate::pyval::is_str(kind, "main")
            || !recent.is_some_and(truthy)
            || last_ts.is_none_or(|t| *t == PyValue::Null)
        {
            continue;
        }
        let session = item(f, "session")?;
        hashable(session)?;
        let ts = item(f, "last_ts")?;
        let at = best.iter().position(|(s, _, _)| s == session);
        let newer = match at {
            None => true,
            Some(i) => super::py_cmp(ts, &best[i].1)? == std::cmp::Ordering::Greater,
        };
        if newer {
            let rows = item(f, "recent")?;
            let last = match rows {
                PyValue::List(l) => l.last().cloned().unwrap_or(PyValue::Null),
                _ => return Err(err("KeyError", "-1")),
            };
            let total = sum_list(&last)?;
            match at {
                Some(i) => best[i] = (session.clone(), ts.clone(), total),
                None => best.push((session.clone(), ts.clone(), total)),
            }
        }
    }
    Ok(best.into_iter().map(|(s, _, c)| (s, c)).collect())
}

/// `TypeError: unhashable type` for a list or dict used as a key.
fn hashable(v: &PyValue) -> Result<(), ViewsError> {
    match v {
        PyValue::List(_) | PyValue::Dict(_) => Err(err(
            "TypeError",
            format!("unhashable type: '{}'", type_name(v)),
        )),
        _ => Ok(()),
    }
}

/// One row of `token_watch.report`: only the keys the feed reads.
type ReportRow = PyValue;

/// `token_watch.report(since_s, hourly_path, state_path, now)`: hourly rows
/// at or after `hour_of(now - since_s)`, then the open hours' rollup rows.
///
/// # Errors
/// The script's errors for a wrong-shape row or open hour.
pub(crate) fn report(
    since_s: f64,
    hourly: &str,
    state_path: &str,
    now: f64,
) -> Result<Vec<ReportRow>, ViewsError> {
    let cut: String = crate::classify::alerts::iso((now - since_s).floor())
        .chars()
        .take(13)
        .collect();
    let mut rows = Vec::new();
    if let Ok(bytes) = std::fs::read(hourly) {
        let t = std::str::from_utf8(&bytes).map_err(|e| {
            err(
                "UnicodeDecodeError",
                crate::pyjson_file::decode_error(&bytes, &e),
            )
        })?;
        let t = crate::writers::universal_newlines(t.to_owned());
        for line in t.split_inclusive('\n') {
            let Ok(r) = crate::pyjson_load::loads(line) else {
                continue;
            };
            let hour = dget(&r, "hour")?.cloned().unwrap_or_else(|| text(""));
            let PyValue::Str(h) = &hour else {
                return Err(err(
                    "TypeError",
                    format!(
                        "'>=' not supported between instances of '{}' and 'str'",
                        type_name(&hour)
                    ),
                ));
            };
            if *h >= cut {
                rows.push(r);
            }
        }
    }
    let st = load_state(state_path)?;
    let open = item(&st, "open")?.clone();
    for (k, o) in dict_items(&open, "items")? {
        if k.split('|').next().unwrap_or_default() >= cut.as_str() {
            rows.push(rollup_row(k, o)?);
        }
    }
    Ok(rows)
}

/// `rollup_row(key, o)`, reduced to `session`, `out_tokens` and `units`,
/// with the script's errors in its evaluation order.
fn rollup_row(key: &str, o: &PyValue) -> Result<PyValue, ViewsError> {
    let parts: Vec<&str> = key.splitn(6, '|').collect();
    if parts.len() < 5 {
        return Err(err(
            "ValueError",
            format!(
                "not enough values to unpack (expected 6, got {})",
                parts.len() + 1
            ),
        ));
    }
    // `o["rd"] + o["cc"] + o["in"]`, evaluated left to right.
    let rd = item(o, "rd")?;
    let cc = item(o, "cc")?;
    let tot = add_to(num_operand(rd, cc)?, cc, "+")?;
    add_to(tot, item(o, "in")?, "+")?;
    for k in ["turns", "ctx", "out"] {
        item(o, k)?;
    }
    for k in ["rw_exp", "rw_unexp", "polls"] {
        item(o, k)?;
    }
    let units = item(o, "units")?;
    let rounded = match Num::of(units) {
        Some(n) => py_round(n, 3),
        None => {
            return Err(err(
                "TypeError",
                format!("type {} doesn't define __round__ method", type_name(units)),
            ));
        }
    };
    Ok(dict(vec![
        ("session", text(parts[2])),
        ("out_tokens", item(o, "out")?.clone()),
        ("units", rounded.value()),
    ]))
}

/// One session's usage, keyed in `zero`'s order.
#[derive(Debug, Clone, Copy)]
struct Usage([Num; 6]);

impl Usage {
    fn zero() -> Self {
        let i = Num::I(0);
        Self([i, i, i, i, Num::F(0.0), Num::F(0.0)])
    }
}

/// `by_sid`: usage per session id in first-touch order.
#[derive(Default)]
struct BySid {
    rows: Vec<(PyValue, Usage)>,
    at: HashMap<String, usize>,
}

impl BySid {
    fn slot(&mut self, sid: &PyValue) -> Result<&mut Usage, ViewsError> {
        hashable(sid)?;
        let k = dumps_compact(sid);
        let i = match self.at.get(&k) {
            Some(i) => *i,
            None => {
                self.rows.push((sid.clone(), Usage::zero()));
                self.at.insert(k, self.rows.len() - 1);
                self.rows.len() - 1
            }
        };
        Ok(&mut self.rows[i].1)
    }
}

/// The `--live` mapping as `(name, entry)` pairs (`live or {}`).
fn live_pairs(live: Option<&PyValue>) -> Result<Vec<(String, PyValue)>, ViewsError> {
    match live {
        None => Ok(Vec::new()),
        Some(v) if !truthy(v) => Ok(Vec::new()),
        Some(PyValue::Dict(p)) => Ok(p.clone()),
        Some(v @ (PyValue::Int(_) | PyValue::Float(_) | PyValue::Bool(_))) => Err(err(
            "TypeError",
            format!("'{}' object is not iterable", type_name(v)),
        )),
        Some(PyValue::List(items)) => {
            for x in items {
                hashable(x)?;
            }
            Err(err(
                "AttributeError",
                "'list' object has no attribute 'get'",
            ))
        }
        Some(_) => Err(err("AttributeError", "'str' object has no attribute 'get'")),
    }
}

/// `(live.get(name) or {})` as an optional dict body.
fn live_entry(live: &[(String, PyValue)], name: &str) -> Result<Option<PyValue>, ViewsError> {
    match live.iter().find(|(k, _)| k == name).map(|(_, v)| v) {
        Some(v) if truthy(v) => match v {
            PyValue::Dict(_) => Ok(Some(v.clone())),
            other => Err(err(
                "AttributeError",
                format!("'{}' object has no attribute 'get'", type_name(other)),
            )),
        },
        _ => Ok(None),
    }
}

/// `build_feed(now, names, state_path, hourly_path, live, bases)`.
///
/// Why: the dashboard's per-session usage row and the fleet row.
/// What: see the module doc; rows are keyed by tmux name, several session
/// ids under one name sum (context: the largest wins).
/// Test: `feed_matches_python_goldens`.
///
/// # Errors
/// The errors the script lets escape on a wrong-shape state, rollup row or
/// live document.
pub(crate) fn build_feed(inp: &FeedInputs) -> Result<PyValue, ViewsError> {
    let now = inp.now;
    let state = load_state(&inp.state_path)?;
    let r1 = report(3600.0, &inp.hourly_path, &inp.state_path, now)?;
    let r24 = report(86_400.0, &inp.hourly_path, &inp.state_path, now)?;
    let ctx = main_ctx(&state)?;
    let mut agents = AgentCounts::new();
    let mut seen: Vec<&String> = Vec::new();
    for b in &inp.bases {
        if !seen.contains(&b) {
            seen.push(b);
            count_agents(b, now, &mut agents)?;
        }
    }
    let mut by = BySid::default();
    for (sid, _) in &inp.names {
        by.slot(&text(sid.as_str()))?;
    }
    for (sid, [act, park]) in &agents {
        let u = by.slot(&text(sid.as_str()))?;
        (u.0[0], u.0[1]) = (Num::I(*act), Num::I(*park));
    }
    for (rows, at) in [(&r1, 2), (&r24, 3)] {
        for r in rows {
            let sid = item(r, "session")?.clone();
            let u = by.slot(&sid)?;
            u.0[at] = add_to(u.0[at], item(r, "out_tokens")?, "+=")?;
        }
    }
    for r in &r24 {
        let sid = item(r, "session")?.clone();
        let u = by.slot(&sid)?;
        u.0[4] = add_to(u.0[4], item(r, "units")?, "+=")?;
    }
    for (sid, c) in &ctx {
        by.slot(sid)?.0[5] = py_round(Num::F(c.as_f64() / 1000.0), 1);
    }
    assemble(inp, &by)
}

/// Why: the parity tests compare the feed as the script's `json.dumps` text.
/// What: [`build_feed`], dumped.
/// Test: `feed_matches_python_goldens`.
///
/// # Errors
/// [`build_feed`]'s.
pub fn build_feed_json(inp: &FeedInputs) -> Result<String, ViewsError> {
    build_feed(inp).map(|f| super::dumps(&f))
}

/// The second half of `build_feed`: rows by name, then the fleet row.
fn assemble(inp: &FeedInputs, by: &BySid) -> Result<PyValue, ViewsError> {
    let live = match &inp.live {
        Some(t) => Some(crate::pyjson_load::loads(t).map_err(|e| err("ValueError", e.py_str()))?),
        None => None,
    };
    let live = live_pairs(live.as_ref())?;
    let stamp = crate::classify::alerts::iso(inp.now.floor());
    let mut fleet = [Num::I(0); 5];
    let mut sessions: Vec<(String, Usage)> = Vec::new();
    for (sid, u) in &by.rows {
        for (k, f) in fleet.iter_mut().enumerate() {
            *f = f.add(u.0[k]);
        }
        let name = match sid {
            PyValue::Str(s) => inp.names.iter().find(|(k, _)| k == s).map(|(_, n)| n),
            _ => None,
        };
        let Some(name) = name.filter(|n| !n.is_empty()) else {
            continue;
        };
        let i = match sessions.iter().position(|(n, _)| n == name) {
            Some(i) => i,
            None => {
                sessions.push((name.clone(), Usage::zero()));
                sessions.len() - 1
            }
        };
        let cur = &mut sessions[i].1;
        for k in 0..6 {
            cur.0[k] = if k == 5 {
                if u.0[k].gt(cur.0[k]) {
                    u.0[k]
                } else {
                    cur.0[k]
                }
            } else {
                cur.0[k].add(u.0[k])
            };
        }
    }
    for (name, _) in &live {
        if !sessions.iter().any(|(n, _)| n == name) {
            sessions.push((name.clone(), Usage::zero()));
        }
    }
    let mut rows = Vec::new();
    for (name, u) in &sessions {
        let entry = live_entry(&live, name)?;
        let pick =
            |k: &str, d: PyValue| entry.as_ref().and_then(|e| get(e, k).cloned()).unwrap_or(d);
        let mut pairs: Vec<(String, PyValue)> = ZERO_KEYS
            .iter()
            .zip(u.0)
            .map(|(k, n)| {
                let n = if *k == "units_24h" { py_round(n, 2) } else { n };
                ((*k).to_owned(), n.value())
            })
            .collect();
        pairs.push(("live_state".into(), pick("state", text("unknown"))));
        pairs.push(("idle_min".into(), pick("idle_min", super::int(0))));
        pairs.push(("measured_at".into(), text(stamp.as_str())));
        rows.push((name.clone(), PyValue::Dict(pairs)));
    }
    let mut mains = Vec::new();
    for (name, _) in &live {
        let st = live_entry(&live, name)?.and_then(|e| get(&e, "state").cloned());
        if !crate::pyval::is_str(st.as_ref(), "exited") {
            mains.push(st);
        }
    }
    let working = mains
        .iter()
        .filter(|s| crate::pyval::is_str(s.as_ref(), "working"))
        .count();
    let sub = fleet[0].add(fleet[1]);
    let n_main = Num::I(i64::try_from(mains.len()).unwrap_or(i64::MAX));
    let n_work = Num::I(i64::try_from(working).unwrap_or(i64::MAX));
    let n_idle = Num::I(i64::try_from(mains.len() - working).unwrap_or(i64::MAX));
    let fleet_row = dict(vec![
        ("agents_active", fleet[0].add(n_work).value()),
        ("agents_parked", fleet[1].add(n_idle).value()),
        ("out_tokens_1h", fleet[2].value()),
        ("out_tokens_24h", fleet[3].value()),
        ("units_24h", py_round(fleet[4], 2).value()),
        ("agents_sub", sub.value()),
        ("agents_main", n_main.value()),
        ("agents_total", n_main.add(sub).value()),
        ("measured_at", text(stamp)),
    ]);
    Ok(dict(vec![
        ("sessions", PyValue::Dict(rows)),
        ("fleet", fleet_row),
    ]))
}
