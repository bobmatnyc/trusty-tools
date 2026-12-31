//! The Architect dashboard's routes, served from the in-process
//! `trusty_architect::dashboard::serve::Dashboard` (#12302).
//!
//! Why: ADR-0032 makes the console the only TCP surface, so the Rust port of
//! `dashboard-serve.py` binds nothing and the console serves its routes. The
//! mount is shadow-only: [`router`] exists behind the `architect-dashboard`
//! feature and `build_router` does not call it yet.
//! What: [`router`] serves `/api/architect/{*path}` as the dashboard's
//! `/api/{path}`, and `/tools/architect/` plus `/tools/architect/{*path}` as
//! its `/` and `/{path}` (the page, `/config.json`, `/static`, `/doc`, ...).
//! Every route refuses a request no gated listener admitted, and every write
//! (any method but `GET`/`HEAD`) needs a same-origin `Origin`. The handler
//! adapts the axum request to a [`DashRequest`], runs [`Dashboard::handle`]
//! on a blocking thread, and turns the [`DashResponse`] back into a response.
//! The SSE stream `GET /api/architect/events` takes the same path: its answer
//! carries an open stream, which [`events`] sends as the body (#13508). A
//! dashboard that failed to build answers every route `503` with the build
//! error, behind the same guards.
//! Test: `tests/architect_dashboard_mount.rs`,
//! `tests/architect_dashboard_console_mount.rs`,
//! `tests/architect_dashboard_events.rs`.

use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::extract::{Request, State};
use axum::http::header::{CONTENT_LENGTH, HeaderName, HeaderValue, ORIGIN};
use axum::http::{Method, StatusCode};
use axum::middleware::{Next, from_fn, from_fn_with_state};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use axum::{Extension, Json, Router};
use serde_json::json;
use tracing::warn;
use trusty_architect::dashboard::serve::{DashRequest, DashResponse, Dashboard};

use crate::routes::origin_guard::WriteOrigins;
use crate::server::AppState;
use crate::tailnet_peer::AdmittedBy;

#[path = "architect_events.rs"]
pub mod events; // #13508: the SSE body and its shutdown
#[path = "architect_mount.rs"]
pub mod mount;

/// The console prefix of the dashboard's `/api/...` routes.
pub const API_PREFIX: &str = "/api/architect";
/// The console prefix of the dashboard page and its non-API paths.
pub const UI_PREFIX: &str = "/tools/architect";

/// Response headers the console's own server writes, dropped from the
/// dashboard's framing so they are not sent twice.
const HOP_HEADERS: [&str; 3] = ["Server", "Date", "Connection"];

/// The dashboard routes over `dash`.
///
/// Why: one mount point, so the console wiring and the tests serve the same
/// routes with the same guards.
/// What: the API and UI wildcards behind [`require_gated_listener`]
/// (outermost) and [`require_same_origin_write`], with `dash` as an
/// extension. `self_origins` is the console's write-origin set.
/// Test: `ungated_listener_is_refused`, `write_without_same_origin_is_refused`,
/// `read_path_serves_the_golden_body` (`tests/architect_dashboard_mount.rs`).
pub fn router(dash: Arc<Dashboard>, self_origins: WriteOrigins) -> Router<AppState> {
    let routes = Router::new()
        .route(&format!("{API_PREFIX}/{{*path}}"), any(api_handler))
        .route(&format!("{UI_PREFIX}/"), any(ui_handler))
        .route(&format!("{UI_PREFIX}/{{*path}}"), any(ui_handler));
    guarded(routes, self_origins).layer(Extension(dash))
}

/// The routes `build_router` mounts for `mount` (#12717 PR2).
///
/// What: [`router`] over a built dashboard; for a failed build the same
/// paths and guards, each answering `503` with the build error.
/// Test: `mounted_console_serves_the_repo_page_and_the_store_decisions`,
/// `failed_build_is_a_503_with_a_body`.
pub fn mounted(m: &mount::Mount, self_origins: WriteOrigins) -> Router<AppState> {
    match m {
        mount::Mount::Ready(dash) => router(Arc::clone(dash), self_origins),
        mount::Mount::Unavailable(reason) => {
            let routes = Router::new()
                .route(&format!("{API_PREFIX}/{{*path}}"), any(unavailable_handler))
                .route(&format!("{UI_PREFIX}/"), any(unavailable_handler))
                .route(&format!("{UI_PREFIX}/{{*path}}"), any(unavailable_handler));
            guarded(routes, self_origins).layer(Extension(Unavailable(Arc::clone(reason))))
        }
    }
}

/// `routes` behind [`require_gated_listener`] (outermost) and
/// [`require_same_origin_write`].
fn guarded(routes: Router<AppState>, self_origins: WriteOrigins) -> Router<AppState> {
    routes
        .route_layer(from_fn_with_state(self_origins, require_same_origin_write))
        .route_layer(from_fn(require_gated_listener))
}

/// The build error a failed mount answers with.
#[derive(Clone)]
struct Unavailable(Arc<str>);

/// Every dashboard path of a failed mount: `503` naming the build error.
async fn unavailable_handler(Extension(Unavailable(reason)): Extension<Unavailable>) -> Response {
    refuse(
        StatusCode::SERVICE_UNAVAILABLE,
        &format!("the architect dashboard is unavailable: {reason}"),
    )
}

/// A JSON `{"error": message}` with `status`.
fn refuse(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

/// Refuse with `403` a request no gated listener admitted.
///
/// What: passes only a request carrying an [`AdmittedBy`], which only the
/// loopback guard and the tailnet peer gate insert.
/// Test: `ungated_listener_is_refused`.
async fn require_gated_listener(req: Request, next: Next) -> Response {
    if req.extensions().get::<AdmittedBy>().is_none() {
        warn!(
            path = req.uri().path(),
            "architect dashboard: refused a request no gated listener admitted"
        );
        return refuse(
            StatusCode::FORBIDDEN,
            "the architect dashboard is served only on the loopback or tailnet-gated listener",
        );
    }
    next.run(req).await
}

/// Refuse with `403` a write whose `Origin` is missing or not the console's.
///
/// Why: the router-wide write guard admits a write with no `Origin`; a
/// dashboard write changes the Architect's documents, so it must come from
/// the console's own page.
/// What: `GET` and `HEAD` pass; any other method needs an `Origin` that
/// [`WriteOrigins::trusts`].
/// Test: `write_without_same_origin_is_refused`.
async fn require_same_origin_write(
    State(self_origins): State<WriteOrigins>,
    req: Request,
    next: Next,
) -> Response {
    if matches!(*req.method(), Method::GET | Method::HEAD) {
        return next.run(req).await;
    }
    let verdict = match req.headers().get(ORIGIN).map(|v| v.to_str()) {
        None => Err("missing"),
        Some(Err(_)) => Err("not UTF-8"),
        Some(Ok(o)) if self_origins.trusts(o) => Ok(()),
        Some(Ok(_)) => Err("not this console"),
    };
    if let Err(reason) = verdict {
        warn!(
            reason,
            path = req.uri().path(),
            "architect dashboard: refused a write whose Origin is {reason}"
        );
        return refuse(
            StatusCode::FORBIDDEN,
            "a dashboard write needs the console's own Origin header",
        );
    }
    next.run(req).await
}

/// `/api/architect/{path}` -> the dashboard's `/api/{path}`.
async fn api_handler(Extension(dash): Extension<Arc<Dashboard>>, req: Request) -> Response {
    let target = map_target(req.uri(), API_PREFIX, "/api");
    serve(dash, req, target).await
}

/// `/tools/architect/{path}` -> the dashboard's `/{path}`.
async fn ui_handler(Extension(dash): Extension<Arc<Dashboard>>, req: Request) -> Response {
    let target = map_target(req.uri(), UI_PREFIX, "");
    serve(dash, req, target).await
}

/// The dashboard target for `uri`: `prefix` replaced by `base`, the raw
/// (still percent-encoded) path and query kept, as the dashboard decodes them.
fn map_target(uri: &axum::http::Uri, prefix: &str, base: &str) -> String {
    let path = uri.path();
    let rest = path.strip_prefix(prefix).unwrap_or(path);
    match uri.query() {
        Some(q) => format!("{base}{rest}?{q}"),
        None => format!("{base}{rest}"),
    }
}

/// Adapts `req` to the dashboard, runs it on a blocking thread, and adapts
/// the answer back. A body over [`Dashboard::max_body`] is `413` unread; a
/// body sent without `Content-Length` is given one, as the dashboard reads
/// by length.
async fn serve(dash: Arc<Dashboard>, req: Request, target: String) -> Response {
    let (parts, body) = req.into_parts();
    let limit = usize::try_from(dash.max_body()).unwrap_or(usize::MAX);
    let body = match to_bytes(body, limit).await {
        Ok(b) => b.to_vec(),
        Err(e) => {
            warn!(error = %e, "architect dashboard: request body refused");
            return refuse(StatusCode::PAYLOAD_TOO_LARGE, "request body too large");
        }
    };
    let mut headers: Vec<(String, String)> = parts
        .headers
        .iter()
        .map(|(k, v)| {
            (
                k.as_str().to_owned(),
                String::from_utf8_lossy(v.as_bytes()).into_owned(),
            )
        })
        .collect();
    // #12302: the dashboard reads `Content-Length` bytes; a chunked body has
    // none, so name the length of the body already read.
    if !parts.headers.contains_key(CONTENT_LENGTH) {
        headers.push(("content-length".to_owned(), body.len().to_string()));
    }
    let dreq = DashRequest {
        method: parts.method.as_str().to_owned(),
        target,
        headers,
    };
    match tokio::task::spawn_blocking(move || dash.handle(dreq, body)).await {
        Ok(resp) => to_response(resp),
        Err(e) => {
            warn!(error = %e, "architect dashboard: the handler task failed");
            refuse(StatusCode::INTERNAL_SERVER_ERROR, "internal error")
        }
    }
}

/// The axum response for a dashboard answer: its status, its headers minus
/// [`HOP_HEADERS`], and its body, kept open when the answer is a stream.
fn to_response(mut resp: DashResponse) -> Response {
    let status = StatusCode::from_u16(resp.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let body = std::mem::take(&mut resp.body);
    let body = match resp.take_events() {
        Some(stream) => events::body(body, stream),
        None => Body::from(body),
    };
    let mut out = Response::new(body);
    *out.status_mut() = status;
    for (k, v) in &resp.headers {
        if HOP_HEADERS.iter().any(|h| h.eq_ignore_ascii_case(k)) {
            continue;
        }
        match (
            HeaderName::try_from(k.as_str()),
            HeaderValue::try_from(v.as_str()),
        ) {
            (Ok(name), Ok(value)) => {
                out.headers_mut().append(name, value);
            }
            _ => warn!(header = %k, "architect dashboard: dropped an invalid response header"),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::map_target;

    /// The prefixes map onto the dashboard's own paths, query kept.
    #[test]
    fn map_target_rewrites_the_prefix_and_keeps_the_query() {
        let uri = |s: &str| s.parse::<axum::http::Uri>().expect("uri");
        assert_eq!(
            map_target(
                &uri("/api/architect/items?view=tasks"),
                super::API_PREFIX,
                "/api"
            ),
            "/api/items?view=tasks"
        );
        assert_eq!(
            map_target(&uri("/tools/architect/"), super::UI_PREFIX, ""),
            "/"
        );
        assert_eq!(
            map_target(&uri("/tools/architect/doc/a%20b.md"), super::UI_PREFIX, ""),
            "/doc/a%20b.md"
        );
    }
}
