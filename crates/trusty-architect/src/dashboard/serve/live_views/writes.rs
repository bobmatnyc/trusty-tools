//! The guarded ledger writes: `POST /api/add`, `POST /api/remind` and
//! `POST /api/projects/<verb>` (#12717 PR3b).
//!
//! Why: the page's Add task / Add goal forms, the reminder toast's Done and
//! Snooze, and the Projects view's Archive, Decommission and Restore buttons
//! answered 404 until the write guard was ported. The ports exist
//! (`dashboard::pyadd`, `dashboard::pyremind`, `lifecycle::dashboard`); this
//! module wires them behind [`super::csrf::Csrf::refusal`].
//! What: each route is the Python handler: architect mode and no extra path
//! segment (else 404), the guard, `_body` (400 for a body that is not a
//! JSON object), then the port's answer. `datg` runs from the `PATH` the
//! sources' environment names, in the Architect checkout; `dashboard-db`
//! runs in process on the server's store. An answer the Python handler did
//! not catch (`Reply::Uncaught`: a `by` over 80 characters, a `datg` timeout
//! on a reminder) is the route table's 500 `internal error` with a JSON body,
//! never a success. `POST /api/projects/session` returns the per-launch token.
//! Lifecycle: one run at a time per server. Two servers (the Python
//! dashboard and the console) each keep their own job table, so a run on one
//! does not hold off a run on the other; two-server lifecycle runs are
//! UNSUPPORTED until PR3d, and no lockfile is added here.
//! Departure: a 200 lifecycle body is re-dumped from `serde_json`, so its
//! keys are in code-point order, where the Python kept insertion order.
//! Test: `add_reproduces_the_status_table`, `remind_reproduces_the_status_table`,
//! `a_failed_snooze_batch_leaves_no_half_change`, `an_uncaught_add_is_a_500_with_a_json_body`,
//! `lifecycle_run_updates_state_and_ledger` (tests/dashboard_writes_pr3b.rs).
// #12717: PR3b, the local ledger writes.

use std::cell::RefCell;
use std::io;
use std::sync::Arc;

use super::LiveViews;
use super::csrf::{Refusal, content_length};
use crate::dashboard::pyadd::ledger::{InProcessDb, PathDatg};
use crate::dashboard::pyadd::{self, Add, Reply};
use crate::dashboard::serve::seam::Exchange;
use crate::lifecycle::dashboard as lifecycle;
use crate::pyjson_load::PyValue;

/// The guard over `ex`'s method and headers for a verb of kind `kind`.
// #12717: PR3c-1, shared with the share route.
pub(super) fn refusal(v: &LiveViews, ex: &dyn Exchange, kind: &str) -> Option<Refusal> {
    let header = |n: &str| ex.header(n).map(str::to_owned);
    v.csrf
        .refusal(ex.method(), kind, &header, ex.port(), ex.tailnet_names())
}

/// The mode check and the guard every add and remind runs first; `false`
/// once it has answered.
fn admitted(v: &LiveViews, parts: &[String], ex: &mut dyn Exchange) -> io::Result<bool> {
    if !v.architect || !parts.is_empty() {
        ex.err(404, "not_found", "no such path")?;
        return Ok(false);
    }
    if let Some((status, code, msg)) = refusal(v, &*ex, "list") {
        ex.err(status, &code, &msg)?;
        return Ok(false);
    }
    Ok(true)
}

/// `_body(handler)`: the request JSON object, or the 400 message.
fn body(ex: &mut dyn Exchange) -> io::Result<Result<PyValue, &'static str>> {
    let n = {
        let header = |h: &str| ex.header(h).map(str::to_owned);
        content_length(&header)
    };
    let Some(n) = n else {
        // The guard admitted only a valid length; a second read agrees.
        return Ok(Err("request body is not valid JSON"));
    };
    let raw = ex.read_body(n)?;
    let text = if raw.is_empty() {
        "{}".to_owned()
    } else {
        match String::from_utf8(raw) {
            Ok(t) => t,
            Err(_) => return Ok(Err("request body is not valid JSON")),
        }
    };
    Ok(match crate::pyjson_load::loads(&text) {
        Ok(v @ PyValue::Dict(_)) => Ok(v),
        Ok(_) => Err("request body must be a JSON object"),
        Err(_) => Err("request body is not valid JSON"),
    })
}

/// `datg` on the `PATH` the sources' environment names, in the checkout.
fn datg(v: &LiveViews) -> PathDatg {
    PathDatg {
        path: (v.src.env)("PATH"),
        cwd: v.src.architect_root.clone(),
    }
}

/// A port's answer: sent as is, or the last-resort 500 for an uncaught one.
fn send(ex: &mut dyn Exchange, route: &str, reply: Reply) -> io::Result<()> {
    match reply {
        Reply::Sent(status, v) => ex.send_json(status, &crate::pyval::dumps(&v, None, true)),
        Reply::Err(status, code, msg) => ex.err(status, code, &msg),
        Reply::Uncaught(m) => {
            tracing::warn!("internal error on POST {route}: {m}");
            ex.err(500, "internal", "internal error")
        }
    }
}

/// Why: `dashboard_add.handle`: the Add task and Add goal forms.
/// What: [`admitted`], [`body`], then `pyadd::post` over the server's store,
/// the IL, `datg` and the in-process `dashboard-db`. The caller's dispatch
/// invalidates the media cache and the server store's list memo after the
/// write, a failed one too (the Python's `finally: store.invalidate()`, #13585).
/// Test: `add_reproduces_the_status_table`, `an_uncaught_add_is_a_500_with_a_json_body`.
///
/// # Errors
/// The response write failed.
pub(super) fn add(v: &LiveViews, parts: &[String], ex: &mut dyn Exchange) -> io::Result<()> {
    if !admitted(v, parts, ex)? {
        return Ok(());
    }
    let body = match body(ex)? {
        Ok(b) => b,
        Err(m) => return ex.err(400, "bad_request", m),
    };
    let il = v.src.architect_il.to_string_lossy().into_owned();
    let ledger = datg(v);
    let db = InProcessDb {
        checkout: v.src.architect_root.clone(),
        cwd: v.src.architect_root.clone(),
        env: &*v.src.env,
        clock: Arc::clone(&v.src.clock),
    };
    let a = Add {
        store: &v.items,
        il: &il,
        ledger: &ledger,
        db: &db,
        clock: &*v.src.clock,
        stderr: RefCell::new(String::new()),
    };
    let reply = pyadd::post(&a, &body);
    let warned = a.stderr.take();
    if !warned.is_empty() {
        tracing::warn!("POST /api/add: {}", warned.trim_end());
    }
    send(ex, "/api/add", reply)
}

/// Why: `dashboard_remind.handle`: the reminder toast's Done and Snooze.
/// What: [`admitted`], [`body`], then `pyremind::post` on the Architect's
/// IL: one `datg show`, one `datg batch` (all or nothing).
/// Test: `remind_reproduces_the_status_table`, `a_failed_snooze_batch_leaves_no_half_change`.
///
/// # Errors
/// The response write failed.
pub(super) fn remind(v: &LiveViews, parts: &[String], ex: &mut dyn Exchange) -> io::Result<()> {
    if !admitted(v, parts, ex)? {
        return Ok(());
    }
    let body = match body(ex)? {
        Ok(b) => b,
        Err(m) => return ex.err(400, "bad_request", m),
    };
    let il = v.src.architect_il.to_string_lossy().into_owned();
    let reply = crate::dashboard::pyremind::post(&datg(v), &il, &body, v.now());
    send(ex, "/api/remind", reply)
}

/// Why: `dashboard_lifecycle.handle`: the session token and the project
/// lifecycle verbs.
/// What: `lifecycle::dashboard::admit` runs the mode check and the guard
/// ([`refusal`]); only an admitted request has its body read, then
/// `lifecycle::dashboard::answer` runs the verb. The token passed is reached
/// only for `session`, which the guard refuses when no token was made.
/// Test: `session_token_is_stable_per_instance`, `lifecycle_run_updates_state_and_ledger`,
/// `lifecycle_second_run_is_409`, `a_refused_lifecycle_write_reads_no_body`.
///
/// # Errors
/// The response write failed.
pub(super) fn projects(v: &LiveViews, parts: &[String], ex: &mut dyn Exchange) -> io::Result<()> {
    let parts: Vec<&str> = parts.iter().map(String::as_str).collect();
    let mode = if v.architect { "architect" } else { "session" };
    // #14001: the guard runs before the body is read.
    let admitted = {
        let view: &dyn Exchange = &*ex;
        lifecycle::admit(mode, &parts, |kind: &str| refusal(v, view, kind))
    };
    let reply = match admitted {
        Err(reply) => reply,
        Ok(verb) => {
            let n = {
                let header = |h: &str| ex.header(h).map(str::to_owned);
                content_length(&header)
            };
            let raw = match n {
                Some(n) => ex.read_body(n)?,
                None => Vec::new(),
            };
            let token = v.csrf.token().unwrap_or_default();
            lifecycle::answer(verb, &raw, token, &v.lifecycle)
        }
    };
    if let Some(line) = &reply.log {
        tracing::warn!("{}", line.trim_end());
    }
    if reply.status != 200 {
        let field = |k: &str| reply.body.get(k).and_then(|f| f.as_str()).unwrap_or("");
        return ex.err(reply.status, field("code"), field("error"));
    }
    match serde_json::to_string(&reply.body)
        .ok()
        .and_then(|t| crate::pyjson_load::loads(&t).ok())
    {
        Some(v) => ex.send_json(200, &crate::pyval::dumps(&v, None, true)),
        None => {
            tracing::warn!("internal error on POST /api/projects: the answer is not JSON");
            ex.err(500, "internal", "internal error")
        }
    }
}
