//! Session and Architect state: `map_state`, `architect_state`,
//! `session_status`, `fleet_status`, `tmux_sessions`, `factory_sessions`,
//! `session_tasks`, `collect_messages` and `resolve_target`.
//!
//! Why: every surface shows the same four session statuses and the Live
//! view's ok/slow/stop/park state; these are the rules behind both.
//! What: pure functions over the store docs, the poller's live file, the
//! inbox message tails and the live tmux session set; the tmux set comes
//! from [`tmux_sessions`] over an injected runner, so tests never run tmux.
//! Test: `harness_status_matches_python` (src/dashboard/harness/tests.rs).

use std::collections::BTreeSet;
use std::path::Path;

use super::files::{TAIL_BYTES, tail_json};
use super::text::{TEXT_MAX, iso, iso_str, one_line, strip_dash_digits};
use super::{ACTIVITY_S, WINDOW_S};
use crate::pyjson_load::{PyInt, PyValue};
use crate::pyval::{get, py_str, truthy};

const IDLE_PARK_MIN: f64 = 15.0;
const SLOW_TOKENS_1H: f64 = 20_000.0;
const POLLER: &str = "tm-architect-poll";
const GONE_KEEP_S: f64 = 24.0 * 3600.0;
const FACTORY_TASK: &str = "Monitor boards for roadmap and bug/maintenance issues and address";
const FACTORY_DONE: [&str; 4] = ["done", "closed", "parked", "archived"];

fn s(v: &str) -> PyValue {
    PyValue::Str(v.to_owned())
}

fn is_str(v: Option<&PyValue>, want: &str) -> bool {
    matches!(v, Some(PyValue::Str(x)) if x == want)
}

/// A JSON number as Python compares it (`bool` is an `int`).
pub(crate) fn num(v: &PyValue) -> Option<f64> {
    match v {
        PyValue::Int(PyInt::Small(n)) => Some(*n as f64),
        PyValue::Float(f) => Some(*f),
        PyValue::Bool(b) => Some(f64::from(u8::from(*b))),
        _ => None,
    }
}

/// `map_state(raw, idle_min, tokens_1h, blocked, agents, messaged)`.
pub(crate) fn map_state(
    raw: &PyValue,
    idle_min: &PyValue,
    tokens_1h: &PyValue,
    blocked: bool,
    agent_states: &[&str],
    messaged: bool,
) -> &'static str {
    if blocked {
        return "stop";
    }
    let live: Vec<&&str> = agent_states
        .iter()
        .filter(|a| matches!(**a, "ok" | "slow"))
        .collect();
    if !live.is_empty() {
        return if live.iter().any(|a| **a == "ok") {
            "ok"
        } else {
            "slow"
        };
    }
    if matches!(raw, PyValue::Null) {
        return if messaged { "slow" } else { "park" };
    }
    if is_str(Some(raw), "working") {
        let slow = num(tokens_1h).is_some_and(|t| t < SLOW_TOKENS_1H);
        return if slow { "slow" } else { "ok" };
    }
    let idle = if truthy(idle_min) {
        num(idle_min).unwrap_or(0.0)
    } else {
        0.0
    };
    if messaged || idle <= IDLE_PARK_MIN {
        "slow"
    } else {
        "park"
    }
}

/// `architect_state(last_write, last_msg, user_state, now)`.
pub(crate) fn architect_state(
    last_write: f64,
    last_msg: f64,
    user_state: &PyValue,
    now: f64,
) -> &'static str {
    if last_write.max(last_msg) >= now - ACTIVITY_S {
        "ok"
    } else if is_str(Some(user_state), "sleeping") {
        "park"
    } else {
        "slow"
    }
}

/// `session_status(doc_state, alive, raw, agents_running)`: one of
/// working, waiting, paused, inactive.
pub(crate) fn session_status(
    doc_state: &PyValue,
    alive: bool,
    raw: &PyValue,
    agents_running: bool,
) -> &'static str {
    if !alive || is_str(Some(raw), "exited") {
        return "inactive";
    }
    if is_str(Some(doc_state), "parked") || is_str(Some(doc_state), "refreshing") {
        return "paused";
    }
    let working = agents_running
        || is_str(Some(raw), "working")
        || (matches!(raw, PyValue::Null) && is_str(Some(doc_state), "working"));
    if working { "working" } else { "waiting" }
}

/// `tmux_sessions(run)`: the live tmux session names, `None` when tmux
/// cannot be asked (no server is an empty set). `run` gives `(exit code,
/// stdout, stderr)` of `tmux list-sessions -F #{session_name}`.
pub fn tmux_sessions(
    run: &dyn Fn() -> std::io::Result<(i32, String, String)>,
) -> Option<BTreeSet<String>> {
    let (code, out, err) = run().ok()?;
    if code != 0 {
        return err.contains("no server running").then(BTreeSet::new);
    }
    Some(
        crate::pystr::splitlines(&out)
            .into_iter()
            .map(crate::pystr::strip)
            .filter(|x| !x.is_empty())
            .map(str::to_owned)
            .collect(),
    )
}

/// The real tmux probe, bounded at 3 s (`subprocess.run(..., timeout=3)`).
pub fn tmux_live() -> std::io::Result<(i32, String, String)> {
    let mut cmd = std::process::Command::new("tmux");
    cmd.args(["list-sessions", "-F", "#{session_name}"]);
    let f = crate::process::run_bounded(cmd, std::time::Duration::from_secs(3))
        .map_err(|e| std::io::Error::other(format!("{e:?}")))?;
    Ok((
        f.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&f.stdout).into_owned(),
        String::from_utf8_lossy(&f.stderr).into_owned(),
    ))
}

/// `_iso_epoch(v)`: 0 when it does not parse.
fn iso_epoch(v: Option<&PyValue>) -> f64 {
    iso_str(&v.map_or("None".into(), py_str)).unwrap_or(0.0)
}

/// The string-keyed docs by `name`, last wins.
fn by_name(docs: &[PyValue], need_name: bool) -> Vec<(&str, &PyValue)> {
    let mut out: Vec<(&str, &PyValue)> = Vec::new();
    for d in docs {
        if !matches!(d, PyValue::Dict(_)) {
            continue;
        }
        let n = get(d, "name");
        if need_name && !n.is_some_and(truthy) {
            continue;
        }
        if let Some(PyValue::Str(n)) = n {
            match out.iter_mut().find(|(k, _)| *k == n) {
                Some(slot) => slot.1 = d,
                None => out.push((n, d)),
            }
        }
    }
    out
}

/// `fleet_status(session_docs, goal_docs, tmux, live, now)`.
pub(crate) fn fleet_status(
    sessions: &[PyValue],
    tmux: Option<&BTreeSet<String>>,
    live: &PyValue,
    now: f64,
) -> PyValue {
    let docs = by_name(sessions, true);
    let live_keys: Vec<&str> = match live {
        PyValue::Dict(p) => p.iter().map(|(k, _)| k.as_str()).collect(),
        _ => Vec::new(),
    };
    let mut names: BTreeSet<&str> = docs.iter().map(|(k, _)| *k).collect();
    names.extend(live_keys.iter().copied());
    if let Some(t) = tmux {
        names.extend(t.iter().map(String::as_str));
    }
    let empty = PyValue::Dict(Vec::new());
    let mut out = Vec::new();
    let mut inactive = 0;
    for n in names {
        if !n.starts_with("tm-") || n == POLLER {
            continue;
        }
        let alive = match tmux {
            Some(t) => t.contains(n),
            None => live_keys.contains(&n),
        };
        let doc = docs.iter().find(|(k, _)| *k == n).map(|(_, d)| *d);
        let lv = get(live, n).filter(|v| truthy(v)).unwrap_or(&empty);
        let st = session_status(
            doc.and_then(|d| get(d, "state")).unwrap_or(&PyValue::Null),
            alive,
            get(lv, "state").unwrap_or(&PyValue::Null),
            false,
        );
        let recent = doc.is_some_and(|d| now - iso_epoch(get(d, "updated")) <= GONE_KEEP_S);
        if alive || recent {
            inactive += usize::from(st == "inactive");
            out.push((
                n.to_owned(),
                PyValue::Dict(vec![
                    ("status".into(), s(st)),
                    ("alive".into(), PyValue::Bool(alive)),
                    ("managed".into(), PyValue::Bool(true)),
                ]),
            ));
        }
    }
    let count = out.len() as i64;
    PyValue::Dict(vec![
        ("sessions".into(), PyValue::Dict(out)),
        ("count".into(), PyValue::Int(PyInt::Small(count))),
        (
            "inactive".into(),
            PyValue::Int(PyInt::Small(inactive as i64)),
        ),
    ])
}

/// `factory_sessions(goal_docs)`: sessions of a live goal of kind factory.
pub(crate) fn factory_sessions(goals: &[PyValue]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for g in goals {
        if !is_str(get(g, "kind"), "factory") {
            continue;
        }
        if let Some(PyValue::Str(l)) = get(g, "lifecycle")
            && FACTORY_DONE.contains(&l.as_str())
        {
            continue;
        }
        match get(g, "sessions") {
            Some(PyValue::List(l)) => out.extend(l.iter().filter_map(|x| match x {
                PyValue::Str(x) => Some(x.clone()),
                _ => None,
            })),
            Some(PyValue::Str(x)) => out.extend(x.chars().map(String::from)),
            Some(PyValue::Dict(p)) => out.extend(p.iter().map(|(k, _)| k.clone())),
            _ => {}
        }
    }
    out
}

/// `session_tasks(name, item_docs, factory)`: the pie's task rows.
pub(crate) fn session_tasks(name: &str, items: &[PyValue], factory: &BTreeSet<String>) -> PyValue {
    let mut out = Vec::new();
    if factory.contains(name) {
        out.push(PyValue::Dict(vec![
            ("id".into(), s("factory")),
            ("title".into(), s(FACTORY_TASK)),
            ("state".into(), s("factory")),
        ]));
    }
    for i in items {
        let status = get(i, "status");
        if !is_str(get(i, "kind"), "task")
            || !is_str(get(i, "session"), name)
            || !(is_str(status, "open") || is_str(status, "done"))
        {
            continue;
        }
        let st = if is_str(status, "done") {
            "done"
        } else if get(i, "blocks_session").is_some_and(truthy) {
            "blocked"
        } else {
            "open"
        };
        out.push(PyValue::Dict(vec![
            ("id".into(), s(&super::text::str_or_empty(get(i, "id")))),
            ("title".into(), s(&one_line(get(i, "title"), 80))),
            ("state".into(), s(st)),
        ]));
    }
    PyValue::List(out)
}

/// One message: `{ts, epoch, dir, session, kind, text}` with its epoch.
pub(crate) type Message = (i64, PyValue);

/// `collect_messages(inbox, now)`: PM messages (in) and relays (out) in
/// the window, oldest first, and the two source states.
pub(crate) fn collect_messages(inbox: &Path, now: f64) -> (Vec<Message>, Vec<(String, PyValue)>) {
    let mut msgs: Vec<Message> = Vec::new();
    let mut src = Vec::new();
    for (name, fname, dir) in [
        ("messages", "pm-messages.jsonl", "in"),
        ("relays", "relays.jsonl", "out"),
    ] {
        let Some(rows) = tail_json(&inbox.join(fname), TAIL_BYTES) else {
            src.push((name.to_owned(), s("missing")));
            continue;
        };
        let mut n = 0;
        for r in &rows {
            let Some(t) = iso(get(r, "ts")) else { continue };
            if now - t > WINDOW_S || !get(r, "session").is_some_and(truthy) {
                continue;
            }
            n += 1;
            let kind = match get(r, "kind").filter(|v| truthy(v)) {
                Some(k) => py_str(k),
                None => (if dir == "out" { "relay" } else { "msg" }).to_owned(),
            };
            let epoch = t as i64;
            msgs.push((
                epoch,
                PyValue::Dict(vec![
                    ("ts".into(), get(r, "ts").cloned().unwrap_or(PyValue::Null)),
                    ("epoch".into(), PyValue::Int(PyInt::Small(epoch))),
                    ("dir".into(), s(dir)),
                    (
                        "session".into(),
                        s(&get(r, "session").map_or(String::new(), py_str)),
                    ),
                    ("kind".into(), s(&kind)),
                    ("text".into(), s(&one_line(get(r, "text"), TEXT_MAX))),
                ]),
            ));
        }
        src.push((name.to_owned(), s(if n > 0 { "ok" } else { "empty" })));
    }
    msgs.sort_by_key(|m| m.0);
    (msgs, src)
}

/// `resolve_target(to, names)`: the tmux session a SendMessage `to` names.
pub(crate) fn resolve_target(to: &str, names: &[String]) -> String {
    if names.iter().any(|n| n == to) {
        return to.to_owned();
    }
    let tm = format!("tm-{to}");
    for n in names {
        let base = strip_dash_digits(n);
        if *n == tm || base == to || base == tm {
            return n.clone();
        }
    }
    to.to_owned()
}
