//! `dashboard_tasks.py`: the Tasks view (`GET /api/viz/tasks`) and its
//! event stream (`GET /api/viz/tasks/stream`).
//!
//! Why: the dashboard shows LLM activity against each open Architect task:
//! one brick per response message, grouped into one column per open IL
//! task. The view reads the ingested `tasks.db` (read-only SQL), the IL
//! ledger, the dashboard store and the inbox; it writes nothing.
//! What: [`build`] returns `{generated_at, days, columns, unattributed,
//! files, gap}`; [`stream`] returns `{cursor, now, events}` for the messages
//! ingested after a cursor. Columns come from `dash_ctx::columns_for` (the
//! resolver the ingest shares); a factory column's bar is
//! `run_window::window_pct`. Departure: the unused `claude_projects` argument
//! is dropped. Every root, the store and the clock value are inputs.
//! Test: `tasks_matches_python_goldens`, `tasks_stream_matches_python_goldens`
//! (tests/views_parity.rs).
// #12299: W4b slice 2.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use serde_json::Value;

use super::tasks_db::{int_col, lit, query, rc_urls, real, text_col};
use super::tasks_rows::{Files, Tot, float_or_null, newest_titles, read_rows, v_at};
use super::viz_attr::DocStore;
use super::{ViewsError, dict, dumps, int, load_json, text};
use crate::il::Json;
use crate::pyjson_load::PyValue;
use crate::pyval::{get, truthy, type_name};
use crate::tasks::timeline::{Timeline, repo_datg_dirs};
use crate::tasks::track::dash_ctx::{Column, columns_for, goal_maps};

pub use super::tasks_rows::{MAX_BRICKS, MAX_UNATTR};
/// Events per stream call.
pub const STREAM_LIMIT: i64 = 400;
/// Messages older than this are not replayed by the stream.
pub const STREAM_MAX_AGE_S: f64 = 900.0;
const UNASSIGNED: &str = "unassigned";
const NOTE: &str = "One column per open Architect IL task (dashboard T items route into them); the PM-level work serving it is its drill-down. A message goes to the Architect task named by its Task: line or its project's ledger when that is an open column; else to the task its tm session serves (a dashboard T item of the session that names an IL id, else an IL task naming the session); else to its goal's unassigned column; else it is unattributed. Resolved when the message was ingested (task_ingest.py); chat links go to the session's latest conversation.";

/// What the Tasks view reads; nothing has a default.
pub struct TasksInputs {
    /// The dashboard store (`items`, `goals`, `sessions`).
    pub store: Arc<dyn DocStore>,
    /// The Architect IL project (`<il_dir>/.trusty-mpm/datg`).
    pub il_dir: PathBuf,
    /// The supervisor inbox (`relaunch.log`).
    pub inbox: PathBuf,
    /// `tasks.db`.
    pub db: PathBuf,
    /// The watched checkouts root (`REPOS_ROOT`).
    pub repos_root: PathBuf,
    /// The Architect checkout; its encoded path is the Architect's own
    /// transcript directory.
    pub architect_root: String,
}

/// `_TITLES`: the stream's column titles, refreshed after 20 s.
#[derive(Debug, Clone, Default)]
pub struct TitleCache {
    at: f64,
    map: BTreeMap<String, String>,
}

fn docs(store: &dyn DocStore, coll: &str) -> Vec<Value> {
    store.list_docs(coll).unwrap_or_default()
}

/// `columns_for(store, il_dir)`: the open IL columns, with the exceptions
/// Python raises on a `state.json` of the wrong shape.
fn il_columns(inp: &TasksInputs, items: &[Value]) -> Result<Vec<Column>, ViewsError> {
    let state = inp.il_dir.join(".trusty-mpm/datg/state.json");
    if let Ok(st) = load_json(&state.to_string_lossy()) {
        let PyValue::Dict(_) = st else {
            let msg = format!("'{}' object has no attribute 'get'", type_name(&st));
            return Err(ViewsError::new("AttributeError", msg));
        };
        if let Some(t) = get(&st, "tasks").filter(|t| truthy(t))
            && matches!(t, PyValue::Int(_) | PyValue::Float(_) | PyValue::Bool(_))
        {
            let msg = format!("'{}' object is not iterable", type_name(t));
            return Err(ViewsError::new("TypeError", msg));
        }
    }
    Ok(columns_for(items, &inp.il_dir).0)
}

/// A serde number as the Python value it was.
fn number(v: &Value) -> PyValue {
    match v.as_i64() {
        Some(n) => int(n),
        None => v.as_f64().map_or(PyValue::Null, PyValue::Float),
    }
}

/// `bar_pct(c, now)` for an IL column.
///
/// # Errors
/// A factory object the ledger JSON reader refuses (never expected: it
/// came from a parsed document).
fn bar_pct(c: &Column, now: f64) -> Result<PyValue, ViewsError> {
    match &c.factory {
        Some(f) => {
            let j = Json::parse(&f.to_string()).map_err(|e| ViewsError::new("ValueError", e))?;
            Ok(int(crate::tasks::run_window::window_pct(&j, now)))
        }
        None => Ok(c.pct.as_ref().map_or(PyValue::Null, number)),
    }
}

/// One output column before its counts: `(id, created, fields)`.
struct Col {
    id: String,
    created: f64,
    unassigned: bool,
    head: Vec<(&'static str, PyValue)>,
}

fn col_head(
    id: &str,
    title: String,
    source: &str,
    session: &str,
    created: f64,
    pct: PyValue,
    goal: &str,
) -> Col {
    let created_v = if created == 0.0 {
        int(0)
    } else {
        PyValue::Float(created)
    };
    Col {
        id: id.to_owned(),
        created,
        unassigned: source == UNASSIGNED,
        head: vec![
            ("id", text(id)),
            ("title", text(title)),
            ("source", text(source)),
            ("session", text(session)),
            ("created", created_v),
            ("pct", pct),
            ("closed", PyValue::Null),
            ("goal", text(goal)),
        ],
    }
}

/// The output columns: the IL columns, then a bucket per bucketed goal.
fn columns(
    il: &[Column],
    tot: &BTreeMap<Option<String>, Tot>,
    goal_title: &BTreeMap<String, String>,
    now: f64,
) -> Result<Vec<Col>, ViewsError> {
    let mut cols: Vec<Col> = il
        .iter()
        .map(|c| {
            Ok(col_head(
                &c.id,
                c.title.clone(),
                "il",
                &c.to,
                c.created,
                bar_pct(c, now)?,
                &c.goal,
            ))
        })
        .collect::<Result<_, ViewsError>>()?;
    let mut goals: Vec<&str> = tot
        .keys()
        .flatten()
        .filter_map(|c| c.strip_suffix(":unassigned"))
        .collect();
    goals.sort_unstable();
    goals.dedup();
    for g in goals {
        let title = format!(
            "{g} unassigned: {}",
            goal_title.get(g).map_or("", String::as_str)
        );
        cols.push(col_head(
            &format!("{g}:unassigned"),
            title,
            UNASSIGNED,
            "",
            0.0,
            PyValue::Null,
            g,
        ));
    }
    cols.sort_by(|a, b| {
        (a.created == 0.0)
            .cmp(&(b.created == 0.0))
            .then(a.created.total_cmp(&b.created))
            .then_with(|| a.id.cmp(&b.id))
    });
    Ok(cols)
}

/// Why: `build(store, il_dir, claude_projects, inbox, now, days)`.
/// What: `days` is clamped to 1..60; the columns are the open IL tasks
/// plus one `<goal>:unassigned` bucket per goal with bucketed work, sorted
/// by creation then id; counts, agents, children (titled from the ledger
/// timeline) and the newest bricks come from `tasks.db` (none when it is
/// absent); `files` lists only the transcripts a shown brick points at.
/// Test: `tasks_matches_python_goldens`,
/// `tasks_architect_chat_row_holds_under_a_root_with_an_underscore`.
///
/// # Errors
/// A `state.json` of the wrong shape, a timeline that cannot load, or any
/// SQL failure (an empty or corrupt `tasks.db`), as Python raises them.
pub fn build(inp: &TasksInputs, now: f64, days: i64) -> Result<String, ViewsError> {
    let days = days.clamp(1, 60);
    let since = now - (days * 86400) as f64;
    let store = inp.store.as_ref();
    let il = il_columns(inp, &docs(store, "items"))?;
    let goal_title = goal_maps(&docs(store, "goals"), &docs(store, "sessions")).1;
    // #12910: the `[/.]` key `cli_ingest` stores in `project`, so `fref` and the
    // timeline match it; `viz_dirs::enc` also turns `_` into `-`.
    let arch = crate::tasks::track::dash_ctx::enc(&inp.architect_root);
    let datg = inp.il_dir.join(".trusty-mpm").join("datg");
    // Departure: the port's timeline reports only the exception class.
    let tl = Timeline::load(&repo_datg_dirs(&inp.repos_root, &arch, &datg))
        .map_err(|class| ViewsError::new(&class, ""))?;
    let have_db = inp.db.exists();
    let q = |sql: String| {
        if have_db {
            query(&inp.db, &sql)
        } else {
            Ok(Vec::new())
        }
    };
    let mut files = Files {
        rows: Vec::new(),
        index: BTreeMap::new(),
        arch: &arch,
        urls: rc_urls(&inp.inbox),
    };
    let mut rows = read_rows(&q, &lit(since), &newest_titles(&tl), &mut files)?;
    let cols = columns(&il, &rows.tot, &goal_title, now)?;
    let mut used = std::collections::BTreeSet::new();
    let (mut out_cols, mut live) = (Vec::new(), Vec::new());
    let (mut attributed, mut in_unassigned) = (0, 0);
    for c in cols {
        let (n, tok, last) = rows
            .tot
            .get(&Some(c.id.clone()))
            .copied()
            .unwrap_or((0, 0, None));
        attributed += n;
        if c.unassigned {
            in_unassigned += n;
        }
        let mut kids = rows.kids.remove(&c.id).unwrap_or_default();
        kids.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        let bricks = rows.bricks.remove(&c.id).unwrap_or_default();
        used.extend(bricks.iter().map(|b| b.f));
        let mut head = c.head;
        head.extend([
            ("count", int(n)),
            ("tokens", int(tok)),
            ("last", float_or_null(last)),
        ]);
        let agents = PyValue::Dict(rows.agents.remove(&c.id).unwrap_or_default());
        let children = PyValue::List(kids.into_iter().map(|k| k.2).collect());
        live.push(c.id);
        out_cols.push((head, bricks, agents, children));
    }
    used.extend(
        rows.unattr
            .iter()
            .flat_map(|u| u.bricks.iter().map(|b| b.f)),
    );
    let remap: BTreeMap<usize, usize> = used.iter().enumerate().map(|(i, o)| (*o, i)).collect();
    let n_all: i64 = rows.tot.values().map(|v| v.0).sum();
    let closed: i64 = rows
        .tot
        .iter()
        .filter(|(k, _)| {
            k.as_deref()
                .is_some_and(|k| !k.is_empty() && !live.iter().any(|l| l == k))
        })
        .map(|(_, v)| v.0)
        .sum();
    let columns = out_cols
        .into_iter()
        .map(|(mut head, bricks, agents, children)| {
            head.push((
                "bricks",
                PyValue::List(bricks.iter().map(|b| b.value(&remap)).collect()),
            ));
            head.push(("agents", agents));
            head.push(("children", children));
            dict(head)
        })
        .collect();
    let unattributed = rows
        .unattr
        .into_iter()
        .map(|u| {
            let mut head = u.head;
            head.push((
                "bricks",
                PyValue::List(u.bricks.iter().map(|b| b.value(&remap)).collect()),
            ));
            dict(head)
        })
        .collect();
    let shipped = used
        .iter()
        .filter_map(|o| files.rows.get(*o).cloned())
        .collect();
    Ok(dumps(&dict(vec![
        ("generated_at", PyValue::Float(now)),
        ("days", int(days)),
        ("columns", PyValue::List(columns)),
        ("unattributed", PyValue::List(unattributed)),
        ("files", PyValue::List(shipped)),
        (
            "gap",
            dict(vec![
                ("messages", int(n_all)),
                ("attributed", int(attributed)),
                ("unattributed", int(n_all - attributed - closed)),
                ("closed_task", int(closed)),
                ("capped_per_column", int(MAX_BRICKS)),
                ("in_unassigned", int(in_unassigned)),
                ("note", text(NOTE)),
            ]),
        ),
    ])))
}

/// `_titles(store, il_dir, now)`: column titles, re-read after 20 s; a
/// failed read keeps the old map.
fn titles<'a>(
    inp: &TasksInputs,
    cache: &'a mut TitleCache,
    now: f64,
) -> &'a BTreeMap<String, String> {
    if now - cache.at > 20.0 || cache.map.is_empty() {
        if let Ok(cols) = il_columns(inp, &docs(inp.store.as_ref(), "items")) {
            cache.map = cols.into_iter().map(|c| (c.id, c.title)).collect();
        }
        cache.at = now;
    }
    &cache.map
}

/// Why: the script's `execute` swallows a missing column or table and a
/// lock, but its `connect` raises; the sqlite3 CLI reports both the same
/// way, and its open-failure text embeds the db path (`.../blocked/...`).
/// What: true only for an `OperationalError` whose parsed sqlite message is
/// a missing column or table or a database, table or schema lock.
/// Test: `stream_swallows_a_lock_but_not_a_path_naming_locked`,
/// `tasks_stream_unopenable_database_under_blocked_dir_is_an_error`
// See #12299
fn stream_swallows(e: &ViewsError) -> bool {
    let m = e.message.as_str();
    e.class == "OperationalError"
        && (m.starts_with("no such column:")
            || m.starts_with("no such table:")
            || m == "database is locked"
            || m.starts_with("database table is locked")
            || m.starts_with("database schema is locked"))
}

/// Why: `stream(store, il_dir, since, now)`: the Tasks page's live feed.
/// What: no `since` gives no events and the cursor `now`; with no
/// database the cursor stays `since`; else each message ingested after
/// `since` (and no older than [`STREAM_MAX_AGE_S`]) gives an `in` event
/// (input plus cache tokens) and an `out` event, zero-token ones skipped,
/// at most [`STREAM_LIMIT`] rows; every unassigned bucket and every
/// unattributed message share the id `unassigned`. A database without the
/// `ing` column (or without `msgs`), or a locked one, streams nothing.
/// Test: `tasks_stream_matches_python_goldens`,
/// `tasks_stream_unopenable_database_is_an_error`,
/// `tasks_stream_unopenable_database_under_blocked_dir_is_an_error`.
///
/// # Errors
/// A corrupt `tasks.db` (`DatabaseError`), as Python raises it; any other
/// `sqlite3` failure (an unopenable file, a failed or timed-out run).
pub fn stream(
    inp: &TasksInputs,
    cache: &mut TitleCache,
    since: Option<f64>,
    now: f64,
) -> Result<String, ViewsError> {
    let answer = |cursor: f64, events: Vec<PyValue>| {
        dumps(&dict(vec![
            ("cursor", PyValue::Float(cursor)),
            ("now", PyValue::Float(now)),
            ("events", PyValue::List(events)),
        ]))
    };
    let Some(since) = since else {
        return Ok(answer(now, Vec::new()));
    };
    if !inp.db.exists() {
        return Ok(answer(since, Vec::new()));
    }
    let titles = titles(inp, cache, now).clone();
    let sql = format!(
        "SELECT msg_id AS c0, quote(ing) AS c1, quote(ts) AS c2, col AS c3, out_tokens AS c4, in_tokens + cache_read + cache_write AS c5 FROM msgs WHERE ing > {} AND ts >= {} ORDER BY ing, msg_id LIMIT {STREAM_LIMIT}",
        lit(since),
        lit(now - STREAM_MAX_AGE_S)
    );
    let rows = match query(&inp.db, &sql) {
        Ok(r) => r,
        Err(e) if stream_swallows(&e) => Vec::new(),
        Err(e) => return Err(e),
    };
    let (mut events, mut cursor) = (Vec::new(), since);
    for r in rows {
        if let Some(ing) = real(v_at(&r, 1))
            && ing > cursor
        {
            cursor = ing;
        }
        let mut tid = text_col(v_at(&r, 3))
            .filter(|c| !c.is_empty())
            .unwrap_or_else(|| UNASSIGNED.to_owned());
        if tid.ends_with(":unassigned") {
            tid = UNASSIGNED.to_owned();
        }
        let title = if tid == UNASSIGNED {
            "no task".to_owned()
        } else {
            titles.get(&tid).cloned().unwrap_or_default()
        };
        let at = float_or_null(real(v_at(&r, 2)));
        for (dir, n) in [("in", int_col(v_at(&r, 5))), ("out", int_col(v_at(&r, 4)))] {
            if n > 0 {
                events.push(dict(vec![
                    ("at", at.clone()),
                    ("task_id", text(tid.clone())),
                    ("title", text(title.clone())),
                    ("dir", text(dir)),
                    ("tokens", int(n)),
                ]));
            }
        }
    }
    Ok(answer(cursor, events))
}

#[cfg(test)]
mod tests {
    use super::super::tasks_db::sql_error;
    use super::stream_swallows;

    #[test]
    fn stream_swallows_a_lock_but_not_a_path_naming_locked() {
        for stderr in [
            "Error: in prepare, database is locked (5)",
            "Error: in prepare, no such column: ing",
            "Error: in prepare, no such table: msgs",
            "Error: stepping, database table is locked: msgs (6)",
        ] {
            assert!(stream_swallows(&sql_error(stderr)), "{stderr}");
        }
        let open = "Error: unable to open database \"/tmp/x/blocked/tasks.db\": unable to open database file";
        assert!(!stream_swallows(&sql_error(open)), "{open}");
    }
}
