//! `dashboard_viz.py`: the Visualize view (`GET /api/viz`) and the
//! computed item project (`GET /api/items`).
//!
//! Why: the dashboard shows tokens and work over time by goal; the page
//! holds items, goals and sessions but not the hourly token file or the
//! closed IL tasks, so this view reads them. Nothing is written.
//! What: [`build`] returns `{generated_at, since, tokens, projects,
//! ctx_hours, il_closed}`; [`cached`] runs it through the server's cache
//! ([`VizCache`]) with the token cursor ([`TokenState`]); [`with_projects`]
//! adds the computed `data.project` to item documents from
//! [`tm_session_projects`] or the session-name rule. Every root, the store,
//! the registry and the clock are inputs ([`VizInputs`]).
//! Test: `viz_matches_python_goldens`, `viz_token_state_matches_python_goldens`,
//! `viz_cached_matches_python_goldens`, `viz_with_projects_matches_python_goldens`
//! (tests/views_parity.rs).
// #12299: W4b slice 2.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::il::{IlInputs, LedgerMeta, discover};
pub use super::viz_attr::DocStore;
use super::viz_attr::{Body, DirRow, attribute, bodies, name_rule, session_goal};
use super::viz_dirs::DirCtx;
pub use super::viz_tokens::{TokenState, read_token_state};
use super::viz_tokens::{dirs, tokens_from_state};
use super::{ViewsError, cut, dict, dumps, get_attr, int, load_json, text, truthy_or};
use crate::lifecycle::Row;
use crate::lifecycle::pyos::{dirname, exists, join, realpath};
use crate::pyjson_load::PyValue;
use crate::pystr::strip;
use crate::pyval::{get, py_str, type_name};

/// Archives above this many bytes are skipped.
pub const MAX_ARCHIVE: u64 = 8 << 20;
/// The longest closed-task title.
pub const MAX_TITLE: usize = 140;
/// The cache schema; a change rebuilds the cached payload in full.
pub const SCHEMA: i64 = 2;
const GONE_STATES: [&str; 2] = ["deleted", "decommissioned"];

/// What the Visualize view reads; nothing has a default.
pub struct VizInputs {
    /// The dashboard store (`sessions`, `goals`).
    pub store: Arc<dyn DocStore>,
    /// `local/usage/token-hourly.jsonl`.
    pub token_file: PathBuf,
    /// The allowlist `{name: root}`, in order.
    pub projects: Vec<(String, String)>,
    /// The IL schedule file.
    pub il_schedule: String,
    /// The Architect's IL project, if any.
    pub architect_il: Option<String>,
    /// `dashboard_il.architect_session()`.
    pub architect_session: String,
    /// `dashboard_projects.registered_projects()`; an error reads as `[]`.
    pub registry: Arc<dyn Fn() -> Result<Vec<Row>, String> + Send + Sync>,
    /// The checkouts root (`<root>/<owner>/<repo>`).
    pub projects_root: String,
    /// Epoch seconds, for [`cached`].
    pub clock: Arc<dyn Fn() -> f64 + Send + Sync>,
}

/// `compute(prev_cursor) -> (payload, cursor)`, both JSON text.
pub type VizCompute =
    Box<dyn Fn(Option<String>) -> Result<(String, String), ViewsError> + Send + Sync>;

/// The server's persistent cache (`viz_cache.DiskSwr`), as the view needs it.
pub trait VizCache {
    /// `cache.get(name, schema, compute, wait)`: the payload JSON text.
    ///
    /// # Errors
    /// The cache had no value and `compute` failed.
    fn get(
        &self,
        name: &str,
        schema: i64,
        compute: VizCompute,
        wait: bool,
    ) -> Result<String, ViewsError>;
}

fn row_value(r: &DirRow) -> Vec<(&'static str, PyValue)> {
    vec![
        ("name", text(r.name.clone())),
        ("goal", text(r.goal.clone())),
        (
            "sessions",
            PyValue::List(r.sessions.iter().cloned().map(text).collect()),
        ),
        ("basis", text(r.basis.clone())),
    ]
}

/// `datetime.fromtimestamp(t, utc).strftime(fmt)`.
///
/// # Errors
/// A time outside the calendar (Python's `OverflowError`/`ValueError`).
fn utc(t: f64, fmt: &str) -> Result<String, ViewsError> {
    chrono::DateTime::from_timestamp(t.floor() as i64, 0)
        .map(|d| d.format(fmt).to_string())
        .ok_or_else(|| ViewsError::new("OverflowError", format!("timestamp {t} out of range")))
}

/// `at[:16] < since[:16]`, with Python's `TypeError` for a non-`str` `at`.
fn before(at: &PyValue, since: &str) -> Result<bool, ViewsError> {
    match at {
        PyValue::Str(s) => Ok(cut(s, 16) < cut(since, 16)),
        PyValue::List(_) => Err(ViewsError::new(
            "TypeError",
            "'<' not supported between instances of 'list' and 'str'",
        )),
        PyValue::Dict(_) => Err(ViewsError::new("KeyError", "slice(None, 16, None)")),
        other => Err(ViewsError::new(
            "TypeError",
            format!("'{}' object is not subscriptable", type_name(other)),
        )),
    }
}

/// Why: `il_closed(metas, since_iso, sessions, goals)`: IL tasks closed in
/// the window, from each ledger's `archive.jsonl`.
/// What: an archive that is missing, a directory, unopenable or over
/// [`MAX_ARCHIVE`] is skipped; a line that is not JSON or has no `item` is
/// skipped; rows are sorted by `at`.
/// Test: `viz_matches_python_goldens`.
///
/// # Errors
/// An archive that is not UTF-8 or fails mid-read, or a task row whose
/// `at` is not a string (Python's uncaught exceptions).
fn il_closed(
    metas: &[LedgerMeta],
    since: &str,
    sessions: &[Body],
    goals: &[Body],
) -> Result<Vec<PyValue>, ViewsError> {
    let mut out: Vec<(String, PyValue)> = Vec::new();
    for m in metas {
        let path = join(&dirname(&m.state_path), "archive.jsonl");
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        if meta.len() > MAX_ARCHIVE || meta.is_dir() {
            continue;
        }
        let Ok(mut f) = std::fs::File::open(&path) else {
            continue;
        };
        let goal = session_goal(&m.session, sessions, goals)?;
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(&mut f, &mut bytes).map_err(|e| {
            ViewsError::new(
                crate::writers::os_class(&e),
                crate::writers::errno_text(&e, &path),
            )
        })?;
        let body = std::str::from_utf8(&bytes).map_err(|e| {
            ViewsError::new(
                "UnicodeDecodeError",
                crate::pyjson_file::decode_error(&bytes, &e),
            )
        })?;
        let body = crate::writers::universal_newlines(body.to_owned());
        for line in body.split_inclusive('\n') {
            let Ok(r) = crate::pyjson_load::loads(line) else {
                continue;
            };
            let Some(it) = get(&r, "item").filter(|_| matches!(r, PyValue::Dict(_))) else {
                continue;
            };
            let at = truthy_or(get(&r, "closed_at"))
                .or_else(|| truthy_or(get(&r, "archived_at")))
                .cloned()
                .unwrap_or_else(|| text(""));
            let kind = matches!(get(&r, "kind"), Some(PyValue::Str(k)) if k == "task");
            if !kind || !matches!(it, PyValue::Dict(_)) || before(&at, since)? {
                continue;
            }
            let s = |k: &str| truthy_or(get(it, k)).map(py_str).unwrap_or_default();
            let PyValue::Str(at_s) = &at else { continue };
            out.push((
                at_s.clone(),
                dict(vec![
                    ("at", at.clone()),
                    ("session", text(m.session.clone())),
                    ("id", text(s("id"))),
                    ("title", text(cut(&s("title"), MAX_TITLE))),
                    ("goal", text(goal.clone())),
                ]),
            ));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out.into_iter().map(|(_, v)| v).collect())
}

/// Why: `build(...)`: the whole Visualize payload.
/// What: `days` is clamped to 1..14; the allowlist rows come first, then
/// every other token directory named by `resolve_dir` (in first-seen
/// order; Python's set order is unspecified); `projects` keeps the rows
/// with tokens, most first. `state` is a token state already read (the
/// cached path), else the file is scanned in full.
/// Test: `viz_matches_python_goldens`.
///
/// # Errors
/// An exception Python lets escape (see [`read_token_state`], `il_closed`,
/// and the goal attribution).
pub fn build(
    inp: &VizInputs,
    now: f64,
    days: i64,
    state: Option<TokenState>,
) -> Result<String, ViewsError> {
    let registry = (inp.registry)().unwrap_or_default();
    let days = days.clamp(1, 14);
    let (sessions, goals) = (
        bodies(inp.store.as_ref(), "sessions"),
        bodies(inp.store.as_ref(), "goals"),
    );
    let start = now - (days * 86400) as f64;
    let mut attr = attribute(&inp.projects, &sessions, &goals, &inp.architect_session)?;
    let state = match state {
        Some(s) => s,
        None => read_token_state(&inp.token_file, None)?,
    };
    let ctx = DirCtx {
        registry: &registry,
        sessions: &sessions,
        goals: &goals,
        projects_root: &inp.projects_root,
    };
    for d in dirs(&state) {
        if !attr.iter().any(|(k, _)| *k == d) {
            let row = ctx.resolve(&d, true)?;
            attr.push((d, row));
        }
    }
    let goal = |d: &str| {
        attr.iter()
            .find(|(k, _)| k == d)
            .map(|(_, r)| r.goal.clone())
            .unwrap_or_default()
    };
    let agg = tokens_from_state(&state, &goal, &utc(start, "%Y-%m-%dT%H")?)?;
    let mut plist: Vec<(i64, PyValue)> = attr
        .iter()
        .map(|(d, r)| {
            let out = agg.totals.get(d).copied().unwrap_or(0);
            let mut row = row_value(r);
            row.push(("dir", text(d.clone())));
            row.push(("out", int(out)));
            (out, dict(row))
        })
        .collect();
    plist.sort_by_key(|(out, _)| std::cmp::Reverse(*out));
    let il = IlInputs {
        projects: inp.projects.iter().cloned().collect(),
        schedule: inp.il_schedule.clone(),
        architect_il: inp.architect_il.clone(),
        architect_session: inp.architect_session.clone(),
    };
    let closed = il_closed(
        &discover(&il),
        &utc(start, "%Y-%m-%dT%H:%M")?,
        &sessions,
        &goals,
    )?;
    Ok(dumps(&dict(vec![
        ("generated_at", text(utc(now, "%Y-%m-%dT%H:%M:%SZ")?)),
        ("since", text(utc(start, "%Y-%m-%dT%H:%M:%SZ")?)),
        ("tokens", agg.rows),
        (
            "projects",
            PyValue::List(
                plist
                    .into_iter()
                    .filter(|(o, _)| *o != 0)
                    .map(|(_, p)| p)
                    .collect(),
            ),
        ),
        ("ctx_hours", agg.ctx_hours),
        ("il_closed", PyValue::List(closed)),
    ])))
}

/// Why: `cached(cache, ...)`: [`build`] through the server's cache.
/// What: the key is `viz-<days>` (days clamped to 1..14) at [`SCHEMA`];
/// `compute` reads the token rows appended since the cached cursor and
/// rebuilds the payload at the injected clock's time.
/// Test: `viz_cached_matches_python_goldens`.
///
/// # Errors
/// The cache's own failure (it had no value and `compute` failed).
pub fn cached(
    cache: &dyn VizCache,
    inp: Arc<VizInputs>,
    days: i64,
    wait: bool,
) -> Result<String, ViewsError> {
    let days = days.clamp(1, 14);
    let compute: VizCompute = Box::new(move |prev: Option<String>| {
        let prev = prev.as_deref().and_then(TokenState::from_json);
        let st = read_token_state(&inp.token_file, prev.as_ref())?;
        let payload = build(&inp, (inp.clock)(), days, Some(st.clone()))?;
        Ok((payload, st.to_json()))
    });
    cache.get(&format!("viz-{days}"), SCHEMA, compute, wait)
}

/// `_trim(path)`: no empty or `.` segments.
fn trim(p: &str) -> String {
    let segs: Vec<&str> = p
        .split('/')
        .filter(|x| !x.is_empty() && *x != ".")
        .collect();
    format!(
        "{}{}",
        if p.starts_with('/') { "/" } else { "" },
        segs.join("/")
    )
}

/// `_same_path(a, b)`.
fn same_path(a: &str, b: &str) -> bool {
    trim(a) == trim(b) || (exists(a) && exists(b) && realpath(a) == realpath(b))
}

/// The files [`tm_session_projects`] reads under `root` (#13585: the view
/// memo keys on their stat).
pub fn tm_session_project_inputs(root: &Path) -> Vec<PathBuf> {
    vec![
        root.join("session-manager/sessions.json"),
        root.join("project-paths.json"),
    ]
}

/// Why: `tm_session_projects(root)`: `{tmux session: project}` from tm's
/// session list (`<root>/session-manager/sessions.json`).
/// What: a record's project is the `project-paths.json` alias whose path is
/// its workspace (else cwd), else the repo of its `owner/repo` source id;
/// live records win over deleted or decommissioned ones; any read or shape
/// failure gives `{}`. Departure: Python memoises on the files' stat; this
/// reads both small files on every call.
/// Test: `viz_with_projects_matches_python_goldens`.
pub fn tm_session_projects(root: &Path) -> BTreeMap<String, String> {
    // #13585: keep in step with [`tm_session_project_inputs`].
    let r = root.to_string_lossy();
    let mut out = BTreeMap::new();
    let Ok(doc) = load_json(&join(&r, "session-manager/sessions.json")) else {
        return out;
    };
    let PyValue::Dict(_) = doc else { return out };
    let aliases: Vec<(String, String)> = match load_json(&join(&r, "project-paths.json")) {
        Ok(PyValue::List(rows)) => rows
            .iter()
            .filter_map(|a| match (get(a, "alias"), get(a, "path")) {
                (Some(PyValue::Str(x)), Some(PyValue::Str(p))) => Some((x.clone(), p.clone())),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    };
    let recs: Vec<&PyValue> = match truthy_or(get(&doc, "sessions")) {
        Some(PyValue::Dict(d)) => d.iter().map(|(_, v)| v).collect(),
        Some(PyValue::List(l)) => l.iter().collect(),
        _ => Vec::new(),
    };
    let mut recs: Vec<&PyValue> = recs
        .into_iter()
        .filter(|r| matches!(r, PyValue::Dict(_)))
        .collect();
    let gone = |r: &PyValue| matches!(get(r, "state"), Some(PyValue::Str(s)) if GONE_STATES.contains(&s.as_str()));
    recs.sort_by_key(|r| gone(r));
    for rec in recs {
        let Some(PyValue::Str(name)) = get(rec, "tmux_name") else {
            continue;
        };
        if name.is_empty() || out.contains_key(name) {
            continue;
        }
        let ws = truthy_or(get(rec, "workspace_path")).or_else(|| get(rec, "cwd"));
        let hit = match ws {
            Some(PyValue::Str(w)) => aliases
                .iter()
                .find(|(_, p)| same_path(p, w))
                .map(|(a, _)| a.clone()),
            _ => None,
        };
        let repo = match get(rec, "source_id") {
            Some(PyValue::Str(s)) if s.contains('/') => {
                strip(s.rsplit('/').next().unwrap_or_default()).to_owned()
            }
            _ => String::new(),
        };
        let pick = hit.filter(|h| !h.is_empty()).unwrap_or(repo);
        if !pick.is_empty() {
            out.insert(name.clone(), pick);
        }
    }
    out
}

/// `item_project(session, listed)`: tm's list first, else the name rule.
fn item_project(session: Option<&PyValue>, listed: &BTreeMap<String, String>) -> Option<String> {
    let s = match session {
        Some(PyValue::Str(s)) => strip(s),
        _ => "",
    };
    if s.is_empty() {
        return None;
    }
    listed
        .get(s)
        .filter(|p| !p.is_empty())
        .cloned()
        .or_else(|| Some(name_rule(s)).filter(|p| !p.is_empty()))
}

/// Why: `with_projects(docs, listed)`: the item documents with the
/// computed `data.project` (never stored).
/// What: `docs` is the dumped `[{id, version, data}]`; a document whose
/// session yields no project is unchanged; `project` replaces an existing
/// key in place, else is appended.
/// Test: `viz_with_projects_matches_python_goldens`.
///
/// # Errors
/// `docs` is not a JSON list, or a document (or its truthy `data`) is not
/// an object (Python's `AttributeError`).
pub fn with_projects(docs: &str, listed: &BTreeMap<String, String>) -> Result<String, ViewsError> {
    let parsed = crate::pyjson_load::loads(docs)
        .map_err(|e| ViewsError::new("JSONDecodeError", e.py_str()))?;
    let PyValue::List(items) = parsed else {
        return Err(ViewsError::new("TypeError", "docs is not a list"));
    };
    let mut out = Vec::with_capacity(items.len());
    for d in items {
        let data = truthy_or(get_attr(&d, "data")?).cloned();
        let session = match &data {
            Some(x) => get_attr(x, "session")?.cloned(),
            None => None,
        };
        let (Some(p), Some(PyValue::Dict(mut fields)), PyValue::Dict(mut top)) =
            (item_project(session.as_ref(), listed), data, d.clone())
        else {
            out.push(d);
            continue;
        };
        match fields.iter_mut().find(|(k, _)| k == "project") {
            Some(slot) => slot.1 = text(p),
            None => fields.push(("project".into(), text(p))),
        }
        if let Some(slot) = top.iter_mut().find(|(k, _)| k == "data") {
            slot.1 = PyValue::Dict(fields);
        }
        out.push(PyValue::Dict(top));
    }
    Ok(dumps(&PyValue::List(out)))
}
