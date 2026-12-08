//! The Live routes: `GET /api/harness`, `GET /api/harness/diff` and
//! `GET /api/fleet`, over the harness port (`crate::dashboard::harness`).
//!
//! Why: `Handler._harness` and `Handler._fleet` read the store, the project
//! roots, the tmux session set and the clock, then call
//! `dashboard_harness`; the server owns the harness's read state
//! ([`crate::dashboard::harness::HarnessState`]) and its three caches.
//! What: each builder captures `Arc`s of what it reads, so a cache refresh
//! on its own thread needs no borrow of the request. Only
//! `dashboard_archctx.architect_ctx` and `dashboard_il.session_views` go
//! through the [`super::Views`] seam (W4b).
//! Test: `api-harness*` and `api-fleet` cases in
//! `tests/dashboard_serve_parity.rs`.

use std::path::Path;
use std::sync::Arc;

use super::ctx::{Ctx, Res, RouteError};
use super::harness_cache::HarnessBuild;
use super::route::architect_get;
use super::url::first;
use super::{ServeOptions, Views};
use crate::dashboard::harness::HarnessState;
use crate::dashboard::harness::build::{Input, build_timed};
use crate::dashboard::harness::files::read_json;
use crate::dashboard::harness::status::fleet_status;
use crate::dashboard::harness::timing::{Stage, StageTimer};
use crate::dashboard::store::py::PyStore;
use crate::pyjson_load::PyValue;
use crate::pyval::{get, truthy};

fn s(v: &str) -> PyValue {
    PyValue::Str(v.to_owned())
}

fn loads(text: &str) -> Result<PyValue, String> {
    crate::pyjson_load::loads(text).map_err(|e| e.py_str())
}

/// `[d["data"] for d in store.list_docs(coll)]`.
fn data_of(store: &PyStore, coll: &str) -> Result<Vec<PyValue>, String> {
    Ok(store
        .list_docs(&s(coll), None, None, false, None)
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(|d| d.data)
        .collect())
}

/// `d` cut to the `keys` the harness build reads.
fn pick(d: PyValue, keys: &[&str]) -> PyValue {
    match d {
        PyValue::Dict(p) => PyValue::Dict(
            p.into_iter()
                .filter(|(k, _)| keys.contains(&k.as_str()))
                .collect(),
        ),
        other => other,
    }
}

fn is(v: &PyValue, key: &str, want: &str) -> bool {
    matches!(get(v, key), Some(PyValue::Str(x)) if x == want)
}

/// Why: #12718 — the build holds every row of three collections for its
/// whole run, though it reads a few fields of a few rows.
/// What: the `items` rows the build reads — tasks open or done
/// (`session_tasks`) and open session blockers (`blocked_by`) — cut to the
/// fields those read. A non-empty collection with no such row keeps one
/// empty row, so the `items` source still reads `ok`.
/// Test: `harness_items_keep_only_what_the_build_reads`.
pub(crate) fn harness_items(rows: Vec<PyValue>) -> Vec<PyValue> {
    let any = !rows.is_empty();
    let mut out: Vec<PyValue> = rows
        .into_iter()
        .filter(|i| {
            let task =
                is(i, "kind", "task") && (is(i, "status", "open") || is(i, "status", "done"));
            let blocker = is(i, "status", "open") && get(i, "blocks_session").is_some_and(truthy);
            task || blocker
        })
        .map(|i| {
            pick(
                i,
                &["kind", "status", "blocks_session", "session", "id", "title"],
            )
        })
        .collect();
    if any && out.is_empty() {
        out.push(PyValue::Dict(Vec::new()));
    }
    out
}

/// `Handler._harness(fast)`. #12718: a completed build logs one
/// `kind=harness` or `kind=harness_fast` timing line
/// ([`crate::dashboard::harness::timing`]); a failed one logs none.
fn snapshot(
    store: &PyStore,
    opts: &ServeOptions,
    views: &dyn Views,
    state: &HarnessState,
    fast: bool,
) -> Result<PyValue, String> {
    let mut t = StageTimer::wall();
    // #12718: keep only the rows and fields the build reads.
    let sessions: Vec<PyValue> = t
        .time(Stage::Store, || data_of(store, "sessions"))?
        .into_iter()
        .map(|d| pick(d, &["name", "project", "goal", "summary", "state"]))
        .collect();
    let items = harness_items(t.time(Stage::Store, || data_of(store, "items"))?);
    let goals: Vec<PyValue> = t
        .time(Stage::Store, || data_of(store, "goals"))?
        .into_iter()
        .filter(|g| is(g, "kind", "factory"))
        .map(|g| pick(g, &["kind", "lifecycle", "sessions"]))
        .collect();
    let roots: Vec<(String, String)> = (opts.projects)()
        .into_iter()
        .map(|(k, v)| (k, v.to_string_lossy().into_owned()))
        .collect();
    let mut cwds: Vec<(String, String)> = Vec::new();
    for x in &sessions {
        if let (Some(PyValue::Str(n)), Some(PyValue::Str(p))) = (get(x, "name"), get(x, "project"))
            && !n.is_empty()
            && let Some((_, r)) = roots.iter().find(|(k, _)| k == p)
        {
            match cwds.iter_mut().find(|(k, _)| k == n) {
                Some(slot) => slot.1 = r.clone(),
                None => cwds.push((n.clone(), r.clone())),
            }
        }
    }
    let user_state = t
        .time(Stage::Store, || store.get(&s("meta"), &s("settings")))
        .ok()
        .and_then(|d| get(&d.data, "user_state").cloned())
        .unwrap_or(PyValue::Null);
    let tmux = t.time(Stage::Tmux, || (opts.tmux)());
    let arch = |pd: &Path, root: Option<&str>| {
        let text = views.architect_ctx(pd, root).map_err(|e| e.to_string())?;
        loads(&text)
    };
    let inp = Input {
        inbox: &opts.inbox,
        projects_dir: &opts.claude_projects,
        sessions: &sessions,
        items: &items,
        goals: &goals,
        project_cwds: &cwds,
        roots: &roots,
        user_state: &user_state,
        tmux: tmux.as_ref(),
        fast,
        now: opts.harness_clock.now_unix(),
        architect_ctx: &arch,
    };
    let out = build_timed(state, &inp, &mut t)?;
    t.finish(if fast { "harness_fast" } else { "harness" })
        .log();
    Ok(out)
}

/// The harness builder a [`super::HarnessCache`] runs.
pub(crate) fn harness_build(cx: &Ctx, fast: bool) -> HarnessBuild {
    let store = Arc::clone(&cx.st.store);
    let opts = cx.st.opts.clone();
    let views = Arc::clone(&cx.st.views);
    let state = Arc::clone(&cx.st.harness_state);
    Arc::new(move || snapshot(&store, &opts, &*views, &state, fast))
}

/// `GET /api/harness/diff?id=`: the latest change behind a Docs row.
pub(crate) fn harness_diff(cx: &mut Ctx) -> Res {
    if !architect_get(cx)? {
        return Ok(());
    }
    cx.st
        .harness
        .get(harness_build(cx, false), None)
        .map_err(RouteError::Internal)?;
    let id = first(&cx.query, "id").unwrap_or("").to_owned();
    match cx.st.harness_state.doc_diff(&id) {
        Some(d) => cx.send_json(200, &d),
        None => cx.err(404, "not_found", "no such change"),
    }
}

/// `Handler._fleet()`: the four statuses, plus each card's IL view.
/// #12718: a completed build logs one `kind=fleet` timing line.
fn fleet_value(store: &PyStore, opts: &ServeOptions, views: &dyn Views) -> Result<PyValue, String> {
    let mut t = StageTimer::wall();
    let live = t
        .time(Stage::Inbox, || {
            read_json(&opts.inbox.join("dashboard-live.json"))
        })
        .unwrap_or(PyValue::Null);
    let sessions = t.time(Stage::Store, || data_of(store, "sessions"))?;
    let tmux = t.time(Stage::Tmux, || (opts.tmux)());
    let out = fleet_status(
        &sessions,
        tmux.as_ref(),
        &live,
        opts.harness_clock.now_unix(),
    );
    let PyValue::Dict(mut out) = out else {
        return Err("fleet_status is not a dict".into());
    };
    let names = out
        .iter()
        .find(|(k, _)| k == "sessions")
        .map(|(_, v)| v.clone());
    let text = crate::pyval::dumps(&names.unwrap_or(PyValue::Null), None, true);
    let il = match t.time(Stage::Il, || {
        views
            .fleet_il(&text)
            .map_err(|e| e.to_string())
            .and_then(|x| loads(&x))
    }) {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!("fleet: IL view unavailable: {e}");
            PyValue::Dict(Vec::new())
        }
    };
    out.push(("il".into(), il));
    t.finish("fleet").log();
    Ok(PyValue::Dict(out))
}

/// `GET /api/fleet`, cached 4 s.
pub(crate) fn fleet(cx: &mut Ctx) -> Res {
    if !architect_get(cx)? {
        return Ok(());
    }
    let store = Arc::clone(&cx.st.store);
    let opts = cx.st.opts.clone();
    let views = Arc::clone(&cx.st.views);
    let build: HarnessBuild = Arc::new(move || fleet_value(&store, &opts, &*views));
    let snap = cx.st.fleet.get(build, None).map_err(RouteError::Internal)?;
    cx.send_value(200, &snap)
}
