//! The read side of `dashboard_tasks.py` that `task_ingest.py` resolves
//! with: the open IL columns, the dashboard T-item routes, the goal maps,
//! and `map_to_architect`.
//!
//! Why: every LLM message is credited to one open Architect task, a goal's
//! `unassigned` bucket, or nothing, by one function shared by the write-time
//! ingest and the view (local/briefs/2026-11-16-task-counter-plan.md).
//! What: [`il_open_times`], [`columns_for`] (each column also carries the
//! title, `to`, pct and factory the Tasks view shows, #12299), [`goal_maps`], [`Ctx::new`]
//! (`make_ctx`; the timeline is an input, since `repo_datg_dirs` is not
//! ported), [`Ctx::map_to_architect`], [`tm_for`] and [`tm_workspaces`].
//! The dashboard documents are inputs (`{id, data}` per document, in store
//! order); nothing here writes.
//! Test: `resolver_matches_python` (tests/tasks_track_part2.rs).
// #12292: W3d1 part 2.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde_json::Value;

use super::item_fields::py_str_value;
use crate::pystr::is_word;
use crate::pystrptime::strptime;
use crate::tasks::timeline::Timeline;

/// The label of a message no task claims.
pub const NO_TASK: &str = "(no task id)";

/// `iso_epoch(s)`: the three dashboard formats, as UTC.
pub fn iso_epoch(s: &str) -> Option<f64> {
    [
        "%Y-%m-%dT%H:%M:%S.%fZ",
        "%Y-%m-%dT%H:%M:%SZ",
        "%Y-%m-%dT%H:%MZ",
    ]
    .iter()
    .find_map(|f| strptime(s, f))
    .map(|(us, _)| us as f64 / 1e6)
}

/// `[0-9a-km-np-z]`.
fn b34(c: char) -> bool {
    c.is_ascii_digit() || (c.is_ascii_lowercase() && c != 'l' && c != 'o')
}

/// `GOAL_ID.match(s)` (`^(?:[a-z]{2}-)?(G[0-9a-km-np-z]{2})\b`): group 1 or `""`.
pub fn goal_id(s: &str) -> String {
    let c: Vec<char> = s.chars().collect();
    let at = |i: usize| {
        (c.get(i) == Some(&'G')
            && c.get(i + 1).is_some_and(|x| b34(*x))
            && c.get(i + 2).is_some_and(|x| b34(*x))
            && c.get(i + 3).is_none_or(|x| !is_word(*x)))
        .then(|| c[i..i + 3].iter().collect::<String>())
    };
    let pre = c.len() > 3 && c[0].is_ascii_lowercase() && c[1].is_ascii_lowercase() && c[2] == '-';
    pre.then(|| at(3))
        .flatten()
        .or_else(|| at(0))
        .unwrap_or_default()
}

/// `SESSION_NAME.findall(text)` (`\btm-[a-z0-9]+(?:-[a-z0-9]+)*`).
fn session_names(text: &str) -> Vec<String> {
    let c: Vec<char> = text.chars().collect();
    let alnum = |x: &char| x.is_ascii_lowercase() || x.is_ascii_digit();
    let (mut out, mut i) = (Vec::new(), 0);
    while i < c.len() {
        let head = c[i..].starts_with(&['t', 'm', '-']) && (i == 0 || !is_word(c[i - 1]));
        let first = c
            .get(i + 3..)
            .map_or(0, |r| r.iter().take_while(|x| alnum(x)).count());
        if !head || first == 0 {
            i += 1;
            continue;
        }
        let mut e = i + 3 + first;
        while c.get(e) == Some(&'-') {
            let n = c[e + 1..].iter().take_while(|x| alnum(x)).count();
            if n == 0 {
                break;
            }
            e += 1 + n;
        }
        out.push(c[i..e].iter().collect());
        i = e;
    }
    out
}

/// `IL_ID.findall(text)` (`\b([a-z]{2}-T[0-9a-km-np-z]{2})\b`).
fn il_mentions(text: &str) -> Vec<String> {
    let c: Vec<char> = text.chars().collect();
    let (mut out, mut i) = (Vec::new(), 0);
    while i + 6 <= c.len() {
        let ok = (i == 0 || !is_word(c[i - 1]))
            && c[i].is_ascii_lowercase()
            && c[i + 1].is_ascii_lowercase()
            && c[i + 2] == '-'
            && c[i + 3] == 'T'
            && b34(c[i + 4])
            && b34(c[i + 5])
            && c.get(i + 6).is_none_or(|x| !is_word(*x));
        if ok {
            out.push(c[i..i + 6].iter().collect());
            i += 6;
        } else {
            i += 1;
        }
    }
    out
}

/// `"%s" % v` of an optional value with an `or ""` default.
fn s_or(v: Option<&Value>) -> String {
    v.filter(|x| super::events::is_truthy(x))
        .map(py_str_value)
        .unwrap_or_default()
}

/// The JSON lines of every file matching `glob`'s sorted `datg/log-*.jsonl`.
fn log_files(datg: &Path, prefix: &str) -> Vec<std::path::PathBuf> {
    let mut v: Vec<_> = std::fs::read_dir(datg)
        .map(|rd| rd.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    v.retain(|p: &std::path::PathBuf| {
        p.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .is_some_and(|n| n.starts_with(prefix) && n.ends_with(".jsonl"))
    });
    v.sort();
    v
}

/// `il_open_times(il_dir)`: `{IL id: newest open epoch}`.
pub fn il_open_times(il_dir: &Path) -> BTreeMap<String, f64> {
    let mut out = BTreeMap::new();
    for p in log_files(&il_dir.join(".trusty-mpm").join("datg"), "log-") {
        let Ok(bytes) = std::fs::read(&p) else {
            continue;
        };
        for line in String::from_utf8_lossy(&bytes).lines() {
            if !line.contains("\"open\"") {
                continue;
            }
            let Ok(d) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            let id = d
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty());
            let t = d
                .get("t")
                .and_then(Value::as_str)
                .and_then(iso_epoch)
                .filter(|t| *t != 0.0);
            if let (Some("open"), Some(id), Some(t)) = (d.get("ev").and_then(Value::as_str), id, t)
            {
                out.insert(id.to_owned(), t);
            }
        }
    }
    out
}

/// One open Architect IL task column (the fields resolution reads).
#[derive(Debug, Clone, PartialEq)]
pub struct Column {
    /// The IL id, or `<goal>:unassigned` for a bucket.
    pub id: String,
    /// Newest `open` epoch, 0 when unknown.
    pub created: f64,
    /// The ids that route here: its own, then naming T items.
    pub keys: Vec<String>,
    /// The goal id, or `""`.
    pub goal: String,
    /// The tmux sessions its title, note or `to` names.
    pub sessions: Vec<String>,
    // #12299: the Tasks view's column fields.
    /// `(title or "")[:90]`.
    pub title: String,
    /// `to or ""`: the session the task is addressed to.
    pub to: String,
    /// The first naming T item's `progress.pct` (a number), if any.
    pub pct: Option<Value>,
    /// The first naming T item's `factory` object, if any.
    pub factory: Option<Value>,
}

/// `_pct(item)`: `progress.pct` when it is a number and not a `bool`.
fn pct_of(x: &Value) -> Option<Value> {
    x.get("progress")
        .and_then(|p| p.get("pct"))
        .filter(|p| p.is_number())
        .cloned()
}

/// A dashboard T item's route: `(target column index, session, goal)`.
#[derive(Debug, Clone, PartialEq)]
pub struct TItem {
    /// The column its title or summary names.
    pub target: Option<usize>,
    /// `data.session`.
    pub session: String,
    /// `data.goal`'s goal id.
    pub goal: String,
}

/// The documents of `coll` whose id starts with `prefix`.
fn with_prefix(docs: &[Value], prefix: char) -> impl Iterator<Item = &Value> {
    docs.iter().filter(move |d| {
        d.get("id")
            .map(py_str_value)
            .is_some_and(|i| i.starts_with(prefix))
    })
}

fn id_of(d: &Value) -> String {
    d.get("id").map(py_str_value).unwrap_or_default()
}

/// `columns_for(store, il_dir)`: the open IL columns and the T-item routes.
pub fn columns_for(items: &[Value], il_dir: &Path) -> (Vec<Column>, BTreeMap<String, TItem>) {
    let opened = il_open_times(il_dir);
    let state = std::fs::read(il_dir.join(".trusty-mpm").join("datg").join("state.json"))
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok());
    let tasks = state
        .as_ref()
        .and_then(|s| s.get("tasks"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut cols: Vec<Column> = Vec::new();
    for t in tasks.iter().filter(|t| t.is_object()) {
        let status = t.get("status").and_then(Value::as_str);
        let id = s_or(t.get("id"));
        if !matches!(status, Some("open" | "running")) || id.is_empty() {
            continue;
        }
        let note = t
            .get("note")
            .filter(|v| super::events::is_truthy(v))
            .or_else(|| t.get("notes"));
        let mut sessions = session_names(&format!("{} {}", s_or(t.get("title")), s_or(note)));
        if let Some(to) = t.get("to").filter(|v| super::events::is_truthy(v)) {
            sessions.push(py_str_value(to));
        }
        let mut seen = BTreeSet::new();
        sessions.retain(|s| seen.insert(s.clone()));
        cols.push(Column {
            created: opened.get(&id).copied().unwrap_or(0.0),
            keys: vec![id.clone()],
            goal: goal_id(&s_or(t.get("goal"))),
            id,
            sessions,
            title: s_or(t.get("title")).chars().take(90).collect(),
            to: s_or(t.get("to")),
            pct: None,
            factory: None,
        });
    }
    let created = |d: &Value| {
        d.get("data")
            .and_then(|x| x.get("created"))
            .and_then(Value::as_str)
            .and_then(iso_epoch)
            .unwrap_or(0.0)
    };
    let mut docs: Vec<&Value> = with_prefix(items, 'T').collect();
    docs.sort_by(|a, b| created(a).total_cmp(&created(b)));
    let mut titems = BTreeMap::new();
    for d in docs {
        let x = d.get("data").unwrap_or(&Value::Null);
        let kind = x
            .get("kind")
            .map_or_else(|| "task".to_owned(), py_str_value);
        if kind != "task" || x.get("status").and_then(Value::as_str) != Some("open") {
            continue;
        }
        let text = format!("{} {}", s_or(x.get("title")), s_or(x.get("summary")));
        let target = il_mentions(&text)
            .iter()
            .find_map(|m| cols.iter().position(|c| &c.id == m));
        if let Some(i) = target {
            let c = &mut cols[i];
            c.keys.push(id_of(d));
            // #12299: the first naming T item lends its pct and factory.
            if c.pct.is_none() {
                c.pct = pct_of(x);
            }
            if c.factory.is_none() {
                c.factory = x.get("factory").filter(|f| f.is_object()).cloned();
            }
        }
        titems.insert(
            id_of(d),
            TItem {
                target,
                session: s_or(x.get("session")),
                goal: goal_id(&s_or(x.get("goal"))),
            },
        );
    }
    // Sort the columns, then re-point the T items at the new positions.
    let mut order: Vec<usize> = (0..cols.len()).collect();
    order.sort_by(|a, b| {
        let (x, y) = (&cols[*a], &cols[*b]);
        (x.created == 0.0, x.created, &x.id)
            .partial_cmp(&(y.created == 0.0, y.created, &y.id))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let pos: BTreeMap<usize, usize> = order
        .iter()
        .enumerate()
        .map(|(new, old)| (*old, new))
        .collect();
    let sorted = order.iter().map(|i| cols[*i].clone()).collect();
    for ti in titems.values_mut() {
        ti.target = ti.target.and_then(|t| pos.get(&t).copied());
    }
    (sorted, titems)
}

/// `goal_maps(store)`: `({tmux session: goal id}, {goal id: title})`.
pub fn goal_maps(
    goals: &[Value],
    sessions: &[Value],
) -> (BTreeMap<String, String>, BTreeMap<String, String>) {
    let (mut of, mut titles) = (BTreeMap::new(), BTreeMap::new());
    for g in with_prefix(goals, 'G') {
        let x = g.get("data").unwrap_or(&Value::Null);
        titles.insert(id_of(g), s_or(x.get("title")).chars().take(60).collect());
        for n in x
            .get("sessions")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            of.entry(py_str_value(n)).or_insert_with(|| id_of(g));
        }
    }
    for s in with_prefix(sessions, 'S') {
        let x = s.get("data").unwrap_or(&Value::Null);
        let g = goal_id(&s_or(x.get("goal")));
        let name = s_or(x.get("name"));
        if !name.is_empty() && !g.is_empty() {
            of.insert(name, g);
        }
    }
    (of, titles)
}

/// The dashboard documents `make_ctx` reads.
#[derive(Debug, Clone, Default)]
pub struct DashDocs {
    /// The `items` collection, in store order.
    pub items: Vec<Value>,
    /// The `goals` collection.
    pub goals: Vec<Value>,
    /// The `sessions` collection.
    pub sessions: Vec<Value>,
}

/// `make_ctx(store, il_dir, bucket)`: the mapping context.
#[derive(Debug, Clone)]
pub struct Ctx {
    /// The open IL columns, sorted.
    pub cols: Vec<Column>,
    /// `{key: column index}`.
    pub index: BTreeMap<String, usize>,
    /// The T-item routes.
    pub titems: BTreeMap<String, TItem>,
    /// `{tmux session: [column index]}`, best first.
    pub by_session: BTreeMap<String, Vec<usize>>,
    /// `{tmux session: goal id}`.
    pub goal_of: BTreeMap<String, String>,
    /// The project timelines.
    pub tl: Timeline,
    /// The ids the timeline knows (`tl.newest`).
    pub tl_ids: BTreeSet<String>,
}

/// `map_to_architect`'s answer: `(column id, PM-level label, src)`.
pub type Mapped = (Option<String>, String, &'static str);

impl Ctx {
    /// `make_ctx(...)` with the timeline already loaded.
    pub fn new(docs: &DashDocs, il_dir: &Path, tl: Timeline) -> Self {
        let (cols, titems) = columns_for(&docs.items, il_dir);
        let index = cols
            .iter()
            .enumerate()
            .flat_map(|(i, c)| c.keys.iter().map(move |k| (k.clone(), i)))
            .collect();
        let mut ranked: BTreeMap<String, Vec<(u8, f64, String, usize)>> = BTreeMap::new();
        for (i, c) in cols.iter().enumerate() {
            for n in &c.sessions {
                ranked
                    .entry(n.clone())
                    .or_default()
                    .push((1, -c.created, c.id.clone(), i));
            }
        }
        for ti in titems.values() {
            if let (Some(t), false) = (ti.target, ti.session.is_empty()) {
                ranked.entry(ti.session.clone()).or_default().push((
                    0,
                    -cols[t].created,
                    cols[t].id.clone(),
                    t,
                ));
            }
        }
        let by_session = ranked
            .into_iter()
            .map(|(n, mut v)| {
                v.sort_by(|a, b| {
                    (a.0, a.1, &a.2)
                        .partial_cmp(&(b.0, b.1, &b.2))
                        .unwrap_or(std::cmp::Ordering::Equal)
                });
                (n, v.into_iter().map(|x| x.3).collect())
            })
            .collect();
        let (mut goal_of, _) = goal_maps(&docs.goals, &docs.sessions);
        for ti in titems.values() {
            if !ti.session.is_empty() && !ti.goal.is_empty() {
                goal_of
                    .entry(ti.session.clone())
                    .or_insert_with(|| ti.goal.clone());
            }
        }
        let tl_ids = tl.newest().map(|(id, _)| id.to_owned()).collect();
        Self {
            cols,
            index,
            titems,
            by_session,
            goal_of,
            tl,
            tl_ids,
        }
    }

    /// `map_to_architect(ctx, project, tm, task, ts)`; a goal bucket's
    /// column id is `<goal>:unassigned`.
    pub fn map_to_architect(&self, project: &str, tm: &str, task: Option<&str>, ts: f64) -> Mapped {
        let task = task.filter(|t| !t.is_empty());
        let col = |i: usize| Some(self.cols[i].id.clone());
        if let Some(t) = task
            && let Some(i) = self.index.get(t)
        {
            return (col(*i), t.to_owned(), "task");
        }
        if let Some(t) = task
            && let Some(ti) = self.titems.get(t)
            && !ti.goal.is_empty()
            && self.by_session.get(&ti.session).is_none_or(Vec::is_empty)
        {
            return (
                Some(format!("{}:unassigned", ti.goal)),
                t.to_owned(),
                "task",
            );
        }
        let known = task.is_some_and(|t| self.tl_ids.contains(t));
        let label = match (known, task) {
            (true, Some(t)) => t.to_owned(),
            _ => self
                .tl
                .at(project, ts)
                .map(|(id, _)| id.to_owned())
                .unwrap_or_else(|| task.unwrap_or(NO_TASK).to_owned()),
        };
        if let Some(i) = self.index.get(&label) {
            return (col(*i), label, "ledger");
        }
        if let Some(i) = self.by_session.get(tm).and_then(|v| v.first()) {
            return (col(*i), label, "session");
        }
        if let Some(g) = self.goal_of.get(tm) {
            return (Some(format!("{g}:unassigned")), label, "goal");
        }
        (None, label, "none")
    }
}

/// Why: Claude Code's project directory name for a checkout, the `project`
/// key every `tasks.db` row carries (the transcript's directory name).
/// What: the real path (as given when it cannot be resolved) with every
/// character outside `[A-Za-z0-9]` as `-`, `_` included.
/// Test: `enc_turns_every_non_alphanumeric_into_a_dash`,
/// `tasks_architect_chat_row_holds_under_a_root_with_an_underscore`.
// #12910: `[/.]` kept `_`, so a checkout holding `_` never matched its rows.
pub fn enc(p: &str) -> String {
    let real = std::fs::canonicalize(p)
        .map_or_else(|_| p.to_owned(), |r| r.to_string_lossy().into_owned());
    real.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// `tm_for(project, ws)`: the exact workspace, else the longest prefix.
pub fn tm_for(project: &str, ws: &BTreeMap<String, String>) -> String {
    if let Some(n) = ws.get(project) {
        return n.clone();
    }
    ws.iter()
        .filter(|(w, _)| project.starts_with(&format!("{w}-")))
        .max_by_key(|(w, _)| w.len())
        .map(|(_, n)| n.clone())
        .unwrap_or_default()
}

/// `tm_workspaces()`: `{enc(workspace): newest tm session}` from
/// `<root>/session-manager/sessions.json` (`root` is `$TRUSTY_MPM_ROOT`).
pub fn tm_workspaces(root: &Path) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let Some(doc) = std::fs::read(root.join("session-manager").join("sessions.json"))
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
    else {
        return out;
    };
    let mut recs: Vec<&Value> = match doc.get("sessions") {
        Some(Value::Object(m)) => m.values().collect(),
        Some(Value::Array(a)) => a.iter().collect(),
        _ => Vec::new(),
    };
    recs.retain(|r| r.is_object());
    let at = |r: &Value| s_or(r.get("last_activity_at"));
    recs.sort_by_key(|r| at(r));
    for r in recs {
        let ws = r
            .get("workspace_path")
            .filter(|v| super::events::is_truthy(v))
            .or_else(|| r.get("cwd"));
        if let (Some(Value::String(ws)), Some(Value::String(name))) = (ws, r.get("tmux_name")) {
            out.insert(enc(ws), name.clone());
        }
    }
    out
}
