//! `Handler._dispatch` and `_dispatch_inner`: the route table, in the
//! Python's order.
//!
//! Why: the first matching branch wins, so the order of the checks decides
//! which status a path gets (only a POST reaches the cancel: a GET of
//! `/api/build/cancel` falls through to the store API and answers 404
//! `build/cancel not found`, as the Python does, pinned by the golden
//! `api-build-sub-get`; `/api/projects/key-names` beats the lifecycle verbs).
//! What: the Origin guard on writes (every write needs an allowed
//! `Origin`, #14001), the chat mount, then one branch per
//! path family; architect-only paths answer 404 in session mode and a write
//! to a read-only path 405. A write invalidates the media cache before and
//! after it runs. [`super::ctx::RouteError`] maps to the Python
//! except-clauses. The Python Host check is not here: no socket is bound, and
//! the console's listener guard checks `Host` before a request arrives (#12302).
//! Test: every case in `tests/dashboard_serve_parity.rs`.

use super::State;
use super::ctx::{Ctx, Res, RouteError};
use super::guard::origin_allowed;
use super::http::Conn;
use super::seam::OwnRoute;
use super::{api, docs, reader, url, views};

/// Serves one parsed request; the returned connection holds the response.
pub(crate) fn dispatch(st: &State, conn: Conn) -> Conn {
    let write = !matches!(conn.req.method.as_str(), "GET" | "HEAD");
    if write {
        st.media.invalidate();
        // #13585: a live-view write (add, attach, media archive) goes through
        // another `PyStore`; drop the memo `GET /api/<coll>` reads.
        st.store.invalidate();
        st.view_memo.invalidate();
    }
    let (path, query) = url::split_target(&conn.req.target);
    let (path, raw_query) = (path.to_owned(), query.to_owned());
    let query = url::parse_qs(&raw_query);
    let mut cx = Ctx {
        st,
        query,
        path,
        conn,
        csp: None,
        extra: Vec::new(),
    };
    let res = inner(&mut cx);
    let res = match res {
        Err(RouteError::Store(status, code, msg)) => cx.err(status, &code, &msg),
        Err(RouteError::Missing(p)) => {
            cx.err(404, "not_found", &format!("missing file: {}", p.display()))
        }
        Err(RouteError::Internal(m)) => {
            tracing::warn!(
                "internal error on {} {}: {m}",
                cx.conn.req.method,
                cx.conn.req.target
            );
            cx.err(500, "internal", "internal error")
        }
        other => other,
    };
    if let Err(e) = res {
        tracing::debug!("client left: {e:?}");
    }
    if write {
        st.media.invalidate();
        // #13585: after the write and before the buffered response leaves.
        st.store.invalidate();
        st.view_memo.invalidate();
    }
    cx.conn
}

/// Why: a write changes the store, a document or a checkout, so it must come
/// from this dashboard's own page; a client that sends no `Origin` proves
/// nothing (#14001).
/// What: `GET`/`HEAD` pass. Any other method needs an `Origin` that
/// [`origin_allowed`] admits: none or an empty one is 403 `same-origin Origin
/// required`, a foreign one 403 `cross-origin write refused`. Departure: the
/// Python `_guard` checks `Origin` only when the header is present.
/// Test: `no_origin_store_add_is_refused` (one per route),
/// `an_empty_origin_is_refused_as_a_missing_one`,
/// `every_write_route_refuses_a_foreign_origin`,
/// `every_write_route_admits_its_own_origin` (`tests/dashboard_origin_required.rs`).
fn guard(cx: &mut Ctx) -> Result<bool, RouteError> {
    if matches!(cx.method(), "GET" | "HEAD") {
        return Ok(true);
    }
    let st = cx.st;
    let (port, names) = (st.opts.port, &st.opts.tailnet_names);
    // #14001: a write with no Origin was admitted; every write now needs one.
    let refused = match cx.header("Origin").filter(|o| !o.is_empty()) {
        None => "same-origin Origin required",
        Some(o) if origin_allowed(o, port, names) => return Ok(true),
        Some(_) => "cross-origin write refused",
    };
    cx.err(403, "permission_denied", refused)?;
    Ok(false)
}

/// `GET`/`HEAD` only, else 405 `GET only`; `true` when the route may go on.
pub(crate) fn get_only(cx: &mut Ctx) -> Result<bool, RouteError> {
    if matches!(cx.method(), "GET" | "HEAD") {
        return Ok(true);
    }
    cx.err(405, "method_not_allowed", "GET only")?;
    Ok(false)
}

/// Architect mode and `GET`/`HEAD`: the gate of the read-only views.
pub(crate) fn architect_get(cx: &mut Ctx) -> Result<bool, RouteError> {
    if !cx.st.opts.architect() {
        cx.err(404, "not_found", "no such path")?;
        return Ok(false);
    }
    get_only(cx)
}

fn inner(cx: &mut Ctx) -> Res {
    if !guard(cx)? {
        return Ok(());
    }
    let st = cx.st;
    if let Some(chat) = st.views.chat() {
        let path = cx.path.clone();
        if chat.handle(cx, &path)? {
            return Ok(());
        }
    }
    let parts: Vec<String> = cx
        .path
        .split('/')
        .filter(|p| !p.is_empty())
        .map(str::to_owned)
        .collect();
    let p: Vec<&str> = parts.iter().map(String::as_str).collect();
    match p.as_slice() {
        [] | ["index.html"] => return docs::page(cx),
        ["config.json"] => return docs::config(cx),
        ["api", "il"] => return views::il(cx),
        ["live"] | ["live", "kiosk"] => return docs::live(cx),
        ["api", "harness"] => return views::harness(cx),
        ["api", "pane"] => return views::pane(cx),
        ["api", "fleet"] => return super::live::fleet(cx),
        ["api", "harness", "diff"] => return super::live::harness_diff(cx),
        ["api", "projects"] => return views::projects(cx),
        ["api", "projects", "key-names"] => return views::key_names(cx),
        ["api", "cli-profiles"] => return views::cli_profiles(cx),
        ["api", "build"] => return views::build(cx),
        ["api", "viz", "tasks", "stream"] => return views::tasks_stream(cx),
        ["api", "viz", "tasks"] => return views::tasks(cx),
        ["api", "viz"] => return views::viz(cx),
        _ => {}
    }
    let head = p[0];
    let two = (p.first().copied(), p.get(1).copied());
    let m = cx.method().to_owned();
    match head {
        "files" => {
            return if get_only(cx)? {
                docs::files(cx)
            } else {
                Ok(())
            };
        }
        "usage" => {
            return if get_only(cx)? {
                docs::usage(cx, &parts[1..])
            } else {
                Ok(())
            };
        }
        "media" | "media-file" => {
            if !get_only(cx)? {
                return Ok(());
            }
            if head == "media-file" {
                return reader::media_file(cx);
            }
            return if p.len() == 1 {
                docs::media_list(cx)
            } else {
                cx.err(404, "not_found", "no such path")
            };
        }
        "doc" if m == "PUT" => return reader::doc_put(cx),
        "doc" | "vendor" | "doc-sync" | "briefs" | "static" => {
            if !get_only(cx)? {
                return Ok(());
            }
            return match head {
                "static" => docs::static_file(cx, &parts[1..]),
                "briefs" if p.len() == 1 => docs::briefs(cx),
                "briefs" => cx.err(404, "not_found", "no such path"),
                "doc-sync" => reader::doc_sync(cx),
                "doc" => reader::doc_get(cx),
                _ => docs::vendor(cx, &parts[1..]),
            };
        }
        _ => {}
    }
    let rest = parts.get(2..).unwrap_or(&[]).to_vec();
    match two {
        (Some("api"), Some("attach")) => return api::attach(cx, &rest),
        (Some("api"), Some("secrets")) => return own(cx, OwnRoute::Secrets, &rest),
        (Some("api"), Some("projects")) if p.len() == 3 => {
            return own(cx, OwnRoute::Lifecycle, &rest);
        }
        (Some("api"), Some("build")) if m == "POST" => return views::cancel(cx, &rest),
        (Some("api"), Some("add")) if m == "POST" => return own(cx, OwnRoute::Add, &rest),
        (Some("api"), Some("remind")) if m == "POST" => return own(cx, OwnRoute::Remind, &rest),
        (Some("api"), Some("alerts")) => return own(cx, OwnRoute::Alerts, &rest),
        (Some("api"), Some("share")) => return own(cx, OwnRoute::Share, &rest),
        _ => {}
    }
    // #12302: the SSE stream is not served in-process; it answers the route
    // table's own unknown-path 404 rather than falling into the store API.
    if p == ["api", "events"] {
        return cx.err(404, "not_found", "no such path");
    }
    if head != "api" {
        return cx.err(404, "not_found", "no such path");
    }
    api::api(cx, &parts[1..])
}

fn own(cx: &mut Ctx, route: OwnRoute, rest: &[String]) -> Res {
    let st = cx.st;
    st.views.handle(route, rest, cx)?;
    Ok(())
}
