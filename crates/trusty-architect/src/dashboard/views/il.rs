//! `dashboard_il.py`: every Intent Ledger in one read-only view (#12299).
//!
//! Why: the dashboard shows all ledgers together, the Architect's first, and
//! a bad ledger must show as a row with an error, never hide or fail the page.
//! What: [`discover`] lists the ledgers (the Architect, then the
//! `il-schedule.json` sessions, then the project roots; one row per real
//! state path); [`load_one`] reads one `state.json` and never fails;
//! [`aggregate`] is `GET /api/il`; [`session_views`] (in `il_cards`) is the
//! fleet cards of `GET /api/fleet`. [`il`] and [`fleet_il`] return the JSON
//! text. Files are only opened for reading.
//! Test: `il_matches_python_goldens` (`tests/views_parity.rs`).

use std::collections::{BTreeMap, HashSet};

use super::{ViewsError, cut, dict, dumps, int, is_int_like, load_json, text};
use crate::lifecycle::pyos::{join_all, realpath};
use crate::pyjson_load::{PyInt, PyValue};
use crate::pyval::{get, py_str};

/// A ledger not written for a day is stale.
pub const STALE_S: i64 = 24 * 3600;
/// A `state.json` past 2 MB is an error row.
pub const MAX_STATE: u64 = 2 << 20;
/// The Architect's session name when `ARCHITECT_SESSION` is unset.
pub const DEFAULT_ARCHITECT_SESSION: &str = "tm-architect";
const ANSWER_MAX: usize = 300;

/// `architect_session()`: `ARCHITECT_SESSION` when non-empty, else
/// `tm-architect`. `env` is the caller's environment lookup.
pub fn architect_session(env: &dyn Fn(&str) -> Option<String>) -> String {
    env("ARCHITECT_SESSION")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_ARCHITECT_SESSION.to_owned())
}

/// The inputs of the IL view (`server.projects()`, `server.il_schedule`,
/// `server.architect_il`, and `architect_session()` read once by the caller).
#[derive(Debug, Clone, Default)]
pub struct IlInputs {
    /// `{name: project root}`.
    pub projects: BTreeMap<String, String>,
    /// `local/il-schedule.json`.
    pub schedule: String,
    /// The Architect's IL project, when there is one.
    pub architect_il: Option<String>,
    /// The Architect's session name.
    pub architect_session: String,
}

/// One discovered ledger.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LedgerMeta {
    /// The session name.
    pub session: String,
    /// The ledger code from the schedule ("" when none).
    pub code: String,
    /// The Architect's own ledger.
    pub architect: bool,
    /// The project root.
    pub project: String,
    /// The `state.json` path (may not exist).
    pub state_path: String,
}

struct SchedEntry {
    name: String,
    project: String,
    code: String,
}

fn nonempty_str<'a>(v: &'a PyValue, key: &str) -> Option<&'a str> {
    match get(v, key) {
        Some(PyValue::Str(s)) if !s.is_empty() => Some(s),
        _ => None,
    }
}

/// `_read_schedule`: the usable `sessions` entries; any read failure gives none.
fn read_schedule(path: &str) -> Vec<SchedEntry> {
    let Ok(data) = load_json(path) else {
        return Vec::new();
    };
    let Some(PyValue::List(rows)) = get(&data, "sessions") else {
        return Vec::new();
    };
    rows.iter()
        .filter_map(|e| {
            let (name, project) = (nonempty_str(e, "name")?, nonempty_str(e, "project")?);
            let code = match get(e, "code") {
                Some(PyValue::Str(c)) => c.clone(),
                _ => String::new(),
            };
            Some(SchedEntry {
                name: name.to_owned(),
                project: project.to_owned(),
                code,
            })
        })
        .collect()
}

/// `_state_files`: the legacy `state.json`, then each per-PM directory's.
fn state_files(project: &str) -> Vec<(Option<String>, String)> {
    let base = join_all(project, &[".trusty-mpm", "datg"]);
    let mut found = Vec::new();
    let legacy = join_all(&base, &["state.json"]);
    if std::fs::metadata(&legacy).is_ok() {
        found.push((None, legacy));
    }
    let Ok(rd) = std::fs::read_dir(&base) else {
        return found;
    };
    let mut subs: Vec<String> = rd
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    subs.sort();
    for s in subs {
        let p = join_all(&base, &[&s, "state.json"]);
        if crate::il::store::session_ok(&s) && std::path::Path::new(&p).is_file() {
            found.push((Some(s), p));
        }
    }
    found
}

/// `discover`: the ledgers in precedence order, one per real state path.
pub fn discover(inp: &IlInputs) -> Vec<LedgerMeta> {
    let sched = read_schedule(&inp.schedule);
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut add = |session: &str, code: &str, project: &str, path: String, architect: bool| {
        if seen.insert(realpath(&path)) {
            out.push(LedgerMeta {
                session: session.to_owned(),
                code: code.to_owned(),
                architect,
                project: project.to_owned(),
                state_path: path,
            });
        }
    };
    let arch = inp.architect_il.as_deref().filter(|a| !a.is_empty());
    let arch_real = arch.map(realpath).unwrap_or_default();
    let arch_name = sched
        .iter()
        .find(|e| realpath(&e.project) == arch_real)
        .map_or(inp.architect_session.as_str(), |e| e.name.as_str())
        .to_owned();
    let legacy = |p: &str| join_all(p, &[".trusty-mpm", "datg", "state.json"]);
    if let Some(a) = arch {
        let files = state_files(a);
        if files.is_empty() {
            add(&arch_name, "", a, legacy(a), true);
        }
        for (sub, p) in files {
            add(sub.as_deref().unwrap_or(&arch_name), "", a, p, true);
        }
    }
    for e in &sched {
        if realpath(&e.project) == arch_real {
            continue;
        }
        let files = state_files(&e.project);
        if files.is_empty() {
            add(&e.name, &e.code, &e.project, legacy(&e.project), false);
        }
        for (sub, p) in files {
            add(
                sub.as_deref().unwrap_or(&e.name),
                &e.code,
                &e.project,
                p,
                false,
            );
        }
    }
    for (name, root) in &inp.projects {
        for (sub, p) in state_files(root) {
            add(sub.as_deref().unwrap_or(name), "", root, p, false);
        }
    }
    out
}

/// `_s(v, n)`: a `str` as is, `None` as `""`, anything else `str(v)`; cut to `n`.
fn s_of(v: Option<&PyValue>, n: Option<usize>) -> String {
    let s = match v {
        None | Some(PyValue::Null) => String::new(),
        Some(x) => py_str(x),
    };
    match n {
        Some(n) => cut(&s, n),
        None => s,
    }
}

fn s_val(v: &PyValue, key: &str) -> PyValue {
    text(s_of(get(v, key), None))
}

/// `_iso_to_epoch`: `%Y-%m-%dT%H:%MZ` as epoch seconds.
fn iso_to_epoch(s: &str) -> Option<i64> {
    crate::pystrptime::strptime(s, "%Y-%m-%dT%H:%MZ").map(|(us, _)| us.div_euclid(1_000_000))
}

fn counts(g: i64, io: i64, ia: i64, to: i64, tr: i64) -> PyValue {
    dict(vec![
        ("goals", int(g)),
        ("items_open", int(io)),
        ("items_answered", int(ia)),
        ("tasks_open", int(to)),
        ("tasks_running", int(tr)),
    ])
}

/// One ledger row's fields, filled in by [`load_one`].
struct Row {
    error: Option<String>,
    code: String,
    v: PyValue,
    written_at: String,
    written_epoch: Option<PyValue>,
    age_s: Option<i64>,
    stale: bool,
    task: String,
    next: String,
    goals: Vec<PyValue>,
    items: Vec<PyValue>,
    tasks: Vec<PyValue>,
}

impl Row {
    fn empty(meta: &LedgerMeta, error: Option<&str>) -> Self {
        Self {
            error: error.map(str::to_owned),
            code: meta.code.clone(),
            v: PyValue::Null,
            written_at: String::new(),
            written_epoch: None,
            age_s: None,
            stale: false,
            task: String::new(),
            next: String::new(),
            goals: Vec::new(),
            items: Vec::new(),
            tasks: Vec::new(),
        }
    }

    fn into_py(self, meta: &LedgerMeta) -> PyValue {
        let status = |v: &PyValue, want: &str| matches!(get(v, "status"), Some(PyValue::Str(s)) if s == want);
        let n =
            |list: &[PyValue], want: &str| list.iter().filter(|x| status(x, want)).count() as i64;
        let c = counts(
            self.goals.len() as i64,
            n(&self.items, "open"),
            n(&self.items, "answered"),
            n(&self.tasks, "open"),
            n(&self.tasks, "running"),
        );
        dict(vec![
            ("session", text(&meta.session)),
            ("code", text(self.code)),
            ("architect", PyValue::Bool(meta.architect)),
            ("project", text(&meta.project)),
            ("state_path", text(&meta.state_path)),
            ("error", self.error.map_or(PyValue::Null, text)),
            ("v", self.v),
            ("written_at", text(self.written_at)),
            ("written_epoch", self.written_epoch.unwrap_or(PyValue::Null)),
            ("age_s", self.age_s.map_or(PyValue::Null, int)),
            ("stale", PyValue::Bool(self.stale)),
            ("task", text(self.task)),
            ("next", text(self.next)),
            ("goals", PyValue::List(self.goals)),
            ("items", PyValue::List(self.items)),
            ("tasks", PyValue::List(self.tasks)),
            ("counts", c),
        ])
    }
}

/// `_options`: datg `opts` `[{l, rec}]` as `[{label, desc, recommended}]`.
fn options(raw: Option<&PyValue>) -> PyValue {
    let Some(PyValue::List(list)) = raw else {
        return PyValue::List(Vec::new());
    };
    PyValue::List(
        list.iter()
            .filter(|o| matches!(o, PyValue::Dict(_)) && !s_of(get(o, "l"), None).is_empty())
            .map(|o| {
                dict(vec![
                    ("label", text(s_of(get(o, "l"), Some(160)))),
                    ("desc", text("")),
                    (
                        "recommended",
                        PyValue::Bool(get(o, "rec") == Some(&PyValue::Bool(true))),
                    ),
                ])
            })
            .collect(),
    )
}

fn status_in<'a>(v: &'a PyValue, set: [&str; 2]) -> Option<&'a str> {
    match get(v, "status") {
        Some(PyValue::Str(s)) if set.contains(&s.as_str()) => Some(s),
        _ => None,
    }
}

fn goal_key(g: &PyValue) -> (bool, f64, String) {
    let rank = get(g, "rank").filter(|r| !matches!(r, PyValue::Null));
    let n = rank.and_then(super::as_f64).unwrap_or(0.0);
    (rank.is_none(), n, s_of(get(g, "id"), None))
}

/// `load_one(meta, now)`: one ledger row; a bad `state.json` sets `error`.
fn load_one(meta: &LedgerMeta, now: f64) -> PyValue {
    match read_row(meta, now) {
        Ok(row) | Err(row) => row.into_py(meta),
    }
}

fn read_row(meta: &LedgerMeta, now: f64) -> Result<Row, Row> {
    let path = &meta.state_path;
    let bad = |e: &str| Row::empty(meta, Some(e));
    match std::fs::metadata(path) {
        Ok(m) if m.len() > MAX_STATE => return Err(bad("state.json too large")),
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(bad("state.json missing"));
        }
        Err(e) => {
            let class = crate::writers::os_class(&e);
            return Err(bad(&format!("state.json unreadable: {class}")));
        }
    }
    let st = match load_json(path) {
        Ok(st) => st,
        Err(f) if f.class == "FileNotFoundError" => return Err(bad("state.json missing")),
        Err(f) => return Err(bad(&format!("state.json unreadable: {}", f.class))),
    };
    let lists = ["goals", "items", "tasks"].map(|k| match get(&st, k) {
        Some(PyValue::List(l)) => Some(l.as_slice()),
        _ => None,
    });
    let [Some(goals), Some(items), Some(tasks)] = lists else {
        return Err(bad("state.json has a bad shape"));
    };
    let empty = PyValue::Dict(Vec::new());
    let sess = match get(&st, "session") {
        Some(s @ PyValue::Dict(_)) => s,
        _ => &empty,
    };
    let name = text(&meta.session);
    let mut row = Row::empty(meta, None);
    let code = s_of(get(&st, "code"), None);
    if !code.is_empty() {
        row.code = code;
    }
    row.v = get(&st, "v")
        .filter(|v| is_int_like(v))
        .cloned()
        .unwrap_or(PyValue::Null);
    row.written_at = s_of(get(sess, "written_at"), None);
    let ep = match get(sess, "written_epoch") {
        Some(v @ PyValue::Int(_)) => Some(v.clone()),
        _ => iso_to_epoch(&row.written_at).map(int),
    };
    if let Some(e) = ep.as_ref().and_then(super::as_f64) {
        let age = ((now - e).trunc() as i64).max(0);
        row.age_s = Some(age);
        row.stale = age > STALE_S;
    }
    row.written_epoch = ep;
    row.task = s_of(get(sess, "task"), None);
    row.next = s_of(get(sess, "next"), None);
    for g in goals.iter().filter(|g| matches!(g, PyValue::Dict(_))) {
        let rank = get(g, "rank").filter(|r| is_int_like(r)).cloned();
        row.goals.push(dict(vec![
            ("id", s_val(g, "id")),
            ("rank", rank.unwrap_or(PyValue::Null)),
            ("title", s_val(g, "title")),
            ("finish", s_val(g, "finish")),
            ("status", s_val(g, "status")),
            ("session", name.clone()),
        ]));
    }
    row.goals.sort_by(|a, b| {
        let (ka, kb) = (goal_key(a), goal_key(b));
        ka.0.cmp(&kb.0)
            .then(ka.1.partial_cmp(&kb.1).unwrap_or(std::cmp::Ordering::Equal))
            .then(ka.2.cmp(&kb.2))
    });
    for it in items {
        let Some(status) = status_in(it, ["open", "answered"]) else {
            continue;
        };
        let esc = get(it, "esc").filter(|e| crate::pyval::truthy(e)).cloned();
        row.items.push(dict(vec![
            ("id", s_val(it, "id")),
            ("kind", s_val(it, "kind")),
            ("status", text(status)),
            ("goal", s_val(it, "goal")),
            ("title", s_val(it, "title")),
            ("answer", text(s_of(get(it, "answer"), Some(ANSWER_MAX)))),
            ("esc", esc.unwrap_or(PyValue::Null)),
            ("session", name.clone()),
            ("options", options(get(it, "opts"))),
            ("detail", text(s_of(get(it, "detail"), Some(600)))),
        ]));
    }
    for t in tasks {
        let Some(status) = status_in(t, ["open", "running"]) else {
            continue;
        };
        row.tasks.push(dict(vec![
            ("id", s_val(t, "id")),
            ("goal", s_val(t, "goal")),
            ("title", s_val(t, "title")),
            ("status", text(status)),
            ("to", s_val(t, "to")),
            ("session", name.clone()),
        ]));
    }
    Ok(row)
}

/// `generated_at`: `now` as `%Y-%m-%dT%H:%M:%SZ` (UTC).
fn stamp(now: f64) -> String {
    let secs = ((now * 1e6).round() / 1e6).floor() as i64;
    chrono::DateTime::from_timestamp(secs, 0)
        .map(|t| t.format("%Y-%m-%dT%H:%M:%SZ").to_string())
        .unwrap_or_default()
}

/// `aggregate(...)`: the consolidated view, the Architect first, then by
/// session name (case-insensitive). `now` is epoch seconds.
pub(crate) fn aggregate(inp: &IlInputs, now: f64) -> PyValue {
    let metas = discover(inp);
    let mut rows: Vec<(bool, String, PyValue)> = metas
        .iter()
        .map(|m| (!m.architect, m.session.to_lowercase(), load_one(m, now)))
        .collect();
    rows.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
    let rows: Vec<PyValue> = rows.into_iter().map(|r| r.2).collect();
    let errors = rows
        .iter()
        .filter(|r| crate::pyval::truthy(get(r, "error").unwrap_or(&PyValue::Null)))
        .count();
    let keys = [
        "items_open",
        "items_answered",
        "tasks_open",
        "tasks_running",
    ];
    let mut totals = vec![
        ("sessions", int(rows.len() as i64)),
        ("errors", int(errors as i64)),
    ];
    for k in keys {
        let sum = rows
            .iter()
            .filter_map(|r| get(r, "counts").and_then(|c| get(c, k)))
            .filter_map(|v| match v {
                PyValue::Int(PyInt::Small(n)) => Some(*n),
                _ => None,
            })
            .sum();
        totals.push((k, int(sum)));
    }
    dict(vec![
        ("generated_at", text(stamp(now))),
        ("totals", dict(totals)),
        ("sessions", PyValue::List(rows)),
    ])
}

/// `json.dumps(aggregate(...))`: the `GET /api/il` body.
pub fn il(inp: &IlInputs, now: f64) -> String {
    dumps(&aggregate(inp, now))
}

/// `json.dumps(session_views(aggregate(...), names))` for `GET /api/fleet`;
/// `sessions` is the dumped fleet status map, whose keys are the card names.
///
/// # Errors
/// `sessions` is not a JSON object (the Python iterates a dict's keys).
pub fn fleet_il(inp: &IlInputs, now: f64, sessions: &str) -> Result<String, ViewsError> {
    let names = match crate::pyjson_load::loads(sessions) {
        Ok(PyValue::Dict(pairs)) => pairs.into_iter().map(|(k, _)| k).collect::<Vec<_>>(),
        Ok(other) => {
            return Err(ViewsError::new(
                "TypeError",
                format!(
                    "sessions is a {}, not a dict",
                    crate::pyval::type_name(&other)
                ),
            ));
        }
        Err(e) => return Err(ViewsError::new("JSONDecodeError", e.py_str())),
    };
    Ok(dumps(&super::il_cards::session_views(
        &aggregate(inp, now),
        &names,
    )))
}
