//! The read-only view routes and the run cancel: each checks mode, method
//! and its query, then calls the [`super::Views`] seam.
//!
//! Why: the views are W4b; the server's part is the gate in front of them
//! (architect mode, GET only, integer `days`, numeric `since`), the caches
//! it owns, and the framing of their answer.
//! What: one function per `dashboard-serve.py` branch, plus [`cancel`], the
//! `dashboard_cancel.handle` caller: guard through the seam's write refusal,
//! `_body`, then [`crate::build::cancel_reply`]. A failed lookup or audit
//! append answers 500 and never reports the cancel as accepted (#12284).
//! Test: `api-*` cases in `tests/dashboard_serve_parity.rs`,
//! `cancel_answers_500_when_the_lookup_or_audit_fails` (src/dashboard/serve/tests.rs).

use std::sync::Arc;

use super::ctx::{Ctx, Res, RouteError};
use super::guard::origin_allowed;
use super::harness_cache::HarnessBuild;
use super::route::architect_get;
use super::seam::PaneOutcome;
use super::url::{first, py_float, py_int};
use crate::build::BuildError;
use crate::pyjson_load::PyValue;

fn loads(text: &str) -> Result<PyValue, String> {
    crate::pyjson_load::loads(text).map_err(|e| e.py_str())
}

fn harness_build(cx: &Ctx, fast: bool) -> HarnessBuild {
    let views = Arc::clone(&cx.st.views);
    Arc::new(move || {
        let text = views.harness(fast).map_err(|e| e.to_string())?;
        loads(&text)
    })
}

/// `GET /api/il`.
pub(crate) fn il(cx: &mut Ctx) -> Res {
    if !architect_get(cx)? {
        return Ok(());
    }
    let body = cx.st.views.il()?;
    cx.send_json(200, &body)
}

/// `GET /api/harness[?fast=1]`: `fast` never waits on a rebuild and carries
/// the data's age (`with_age`, ar-Tcq).
pub(crate) fn harness(cx: &mut Ctx) -> Res {
    if !architect_get(cx)? {
        return Ok(());
    }
    if first(&cx.query, "fast") == Some("1") {
        let snap = cx
            .st
            .harness_fast
            .get(harness_build(cx, true), Some(std::time::Duration::ZERO))
            .map_err(RouteError::Internal)?;
        let aged = super::harness_cache::with_age(&snap, cx.st.opts.clock.now_unix());
        let body = crate::pyval::dumps(&aged, None, true).into_bytes();
        return cx.send(
            200,
            body,
            "application/json; charset=utf-8",
            "no-store",
            None,
        );
    }
    let snap = cx
        .st
        .harness
        .get(harness_build(cx, false), None)
        .map_err(RouteError::Internal)?;
    let (body, gz) = {
        let mut memo = cx.st.hbody.lock().unwrap_or_else(|p| p.into_inner());
        match memo.as_ref() {
            Some((s, b, g)) if Arc::ptr_eq(s, &snap) => (b.clone(), g.clone()),
            _ => {
                let raw = crate::pyval::dumps(&snap, None, true).into_bytes();
                let gz = super::gzip::gzip(&raw);
                *memo = Some((Arc::clone(&snap), raw.clone(), gz.clone()));
                (raw, gz)
            }
        }
    };
    cx.send(
        200,
        body,
        "application/json; charset=utf-8",
        "no-store",
        Some(gz),
    )
}

/// `GET /api/harness/diff?id=`.
pub(crate) fn harness_diff(cx: &mut Ctx) -> Res {
    if !architect_get(cx)? {
        return Ok(());
    }
    cx.st
        .harness
        .get(harness_build(cx, false), None)
        .map_err(RouteError::Internal)?;
    let id = first(&cx.query, "id").unwrap_or("").to_owned();
    match cx.st.views.harness_diff(&id)? {
        Some(d) => cx.send_json(200, &d),
        None => cx.err(404, "not_found", "no such change"),
    }
}

/// `GET /api/pane?session=&lines=`.
pub(crate) fn pane(cx: &mut Ctx) -> Res {
    if !architect_get(cx)? {
        return Ok(());
    }
    let session = first(&cx.query, "session").unwrap_or("").to_owned();
    let lines = first(&cx.query, "lines").map(str::to_owned);
    match cx.st.views.pane(&session, lines.as_deref())? {
        PaneOutcome::NotFound => cx.err(404, "not_found", "session not running"),
        PaneOutcome::Unavailable(m) => cx.err(503, "unavailable", &m),
        PaneOutcome::Body(b) => cx.send_json(200, &b),
    }
}

/// `GET /api/fleet`, cached 4 s.
pub(crate) fn fleet(cx: &mut Ctx) -> Res {
    if !architect_get(cx)? {
        return Ok(());
    }
    let views = Arc::clone(&cx.st.views);
    let build: HarnessBuild = Arc::new(move || loads(&views.fleet().map_err(|e| e.to_string())?));
    let snap = cx.st.fleet.get(build, None).map_err(RouteError::Internal)?;
    cx.send_value(200, &snap)
}

/// `GET /api/projects`: the view gets `{session name: doc id}`.
pub(crate) fn projects(cx: &mut Ctx) -> Res {
    if !architect_get(cx)? {
        return Ok(());
    }
    let coll = PyValue::Str("sessions".into());
    let mut ids: Vec<(String, PyValue)> = Vec::new();
    for d in cx.st.store.list_docs(&coll, None, None, false, None)? {
        if let Some(PyValue::Str(name)) = crate::pyval::get(&d.data, "name")
            && !name.is_empty()
        {
            let id = PyValue::Str(d.id.clone());
            match ids.iter_mut().find(|(k, _)| k == name) {
                Some(slot) => slot.1 = id,
                None => ids.push((name.clone(), id)),
            }
        }
    }
    let text = crate::pyval::dumps(&PyValue::Dict(ids), None, true);
    let body = cx.st.views.projects(&text)?;
    cx.send_json(200, &body)
}

/// `GET /api/projects/key-names[?refresh=1]`: refresh only from the same origin.
pub(crate) fn key_names(cx: &mut Ctx) -> Res {
    if !architect_get(cx)? {
        return Ok(());
    }
    let same = cx
        .header("Sec-Fetch-Site")
        .is_some_and(|v| v.to_lowercase() == "same-origin")
        || cx.header("Origin").is_some_and(|o| {
            !o.is_empty() && origin_allowed(o, cx.st.port, &cx.st.opts.tailnet_names)
        });
    let refresh = first(&cx.query, "refresh") == Some("1") && same;
    let body = cx.st.views.key_names(refresh)?;
    cx.send_json(200, &body)
}

/// `GET /api/cli-profiles[?refresh]`.
pub(crate) fn cli_profiles(cx: &mut Ctx) -> Res {
    if !architect_get(cx)? {
        return Ok(());
    }
    let refresh = cx.query.iter().any(|(k, _)| k == "refresh");
    match cx.st.views.cli_profiles(refresh)? {
        Ok(body) => cx.send_json(200, &body),
        Err(m) => cx.err(500, "cli_profiles_unreadable", &m),
    }
}

fn int_param(cx: &mut Ctx, key: &str, default: &str) -> Result<Option<i64>, RouteError> {
    match py_int(first(&cx.query, key).unwrap_or(default)) {
        Some(n) => Ok(Some(n)),
        None => {
            cx.err(400, "bad_request", &format!("{key} must be an integer"))?;
            Ok(None)
        }
    }
}

/// `GET /api/build[?days=]`.
pub(crate) fn build(cx: &mut Ctx) -> Res {
    if !architect_get(cx)? {
        return Ok(());
    }
    let Some(days) = int_param(cx, "days", "1")? else {
        return Ok(());
    };
    let body = cx.st.views.build(days)?;
    cx.send_json(200, &body)
}

/// `GET /api/viz/tasks/stream[?since=]`.
pub(crate) fn tasks_stream(cx: &mut Ctx) -> Res {
    if !architect_get(cx)? {
        return Ok(());
    }
    let since = match first(&cx.query, "since") {
        None | Some("") => None,
        Some(raw) => match py_float(raw) {
            Some(f) => Some(f),
            None => return cx.err(400, "bad_request", "since must be a number"),
        },
    };
    let body = cx.st.views.tasks_stream(since)?;
    cx.send_json(200, &body)
}

/// `GET /api/viz/tasks[?days=]`.
pub(crate) fn tasks(cx: &mut Ctx) -> Res {
    if !architect_get(cx)? {
        return Ok(());
    }
    let Some(days) = int_param(cx, "days", "7")? else {
        return Ok(());
    };
    let body = cx.st.views.tasks(days)?;
    cx.send_json(200, &body)
}

/// `GET /api/viz[?days=]`: the server's [`super::DiskSwr`] goes to the view.
pub(crate) fn viz(cx: &mut Ctx) -> Res {
    if !architect_get(cx)? {
        return Ok(());
    }
    let Some(days) = int_param(cx, "days", "7")? else {
        return Ok(());
    };
    let body = cx.st.views.viz(&cx.st.viz, days)?;
    cx.send_json(200, &body)
}

/// `GET /api/events`: the SSE stream on the server's broker.
pub(crate) fn events(cx: &mut Ctx) -> Res {
    let head = super::http::Conn::start(200, "OK");
    let broker = cx.st.broker.clone();
    super::events::stream(cx.conn.writer(), head, &broker, super::events::HEARTBEAT);
    Ok(())
}

/// `POST /api/build/cancel`: `dashboard_cancel.handle`.
pub(crate) fn cancel(cx: &mut Ctx, rest: &[String]) -> Res {
    if !cx.st.opts.architect() || rest != ["cancel"] {
        return cx.err(404, "not_found", "no such path");
    }
    let refusal = {
        let req = &cx.conn.req;
        let header = |n: &str| req.header(n).map(str::to_owned);
        cx.st.views.write_refusal(&req.method, "list", &header)
    };
    if let Some((status, code, msg)) = refusal {
        return cx.err(status, &code, &msg);
    }
    let n = cx
        .content_length("0")
        .ok_or_else(|| RouteError::Internal("bad Content-Length".into()))?;
    let raw = cx.conn.read_body(n)?;
    let text = if raw.is_empty() {
        "{}".to_owned()
    } else {
        match String::from_utf8(raw) {
            Ok(t) => t,
            Err(_) => return cx.err(400, "bad_request", "request body is not valid JSON"),
        }
    };
    match crate::pyjson_load::loads(&text) {
        Ok(PyValue::Dict(_)) => {}
        Ok(_) => return cx.err(400, "bad_request", "request body must be a JSON object"),
        Err(_) => return cx.err(400, "bad_request", "request body is not valid JSON"),
    }
    let ts = crate::classify::alerts::iso(cx.st.opts.clock.now_unix().floor());
    let who = crate::build::cancel_who(|h| cx.header(h).map(str::to_owned));
    let views = Arc::clone(&cx.st.views);
    let reply = crate::build::cancel_reply(
        &text,
        || views.build_items(),
        |repo, id| views.cancel_run(repo, id),
        &cx.st.opts.inbox,
        &ts,
        &who,
    );
    match reply {
        Ok(r) => cx.send_json(r.status, &r.body),
        Err(BuildError::Lookup(e)) => {
            tracing::warn!("build cancel: {e}");
            cx.err(500, "build_lookup_failed", "build view lookup failed")
        }
        Err(BuildError::Audit { error, .. }) => {
            tracing::warn!("build cancel: {error}");
            cx.err(500, "cancel_audit_failed", "cancel audit row not written")
        }
        Err(e) => Err(RouteError::Internal(e.to_string())),
    }
}
