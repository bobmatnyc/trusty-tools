//! `GET`/`POST /api/share`: `dashboard_share.handle` on the live server
//! (#12717 PR3c-1).
//!
//! Why: the brief viewer's "Share to Slack canvas" and "Share to Notion"
//! buttons queue a request the Architect sends later. The port
//! ([`crate::share::dashboard`]) existed but answered 404 here.
//! What: [`handle`] gives the port the server's inbox, the share log
//! (`SHARE_LOG`, else `<checkout>/local/share-log.jsonl`), the store's
//! `meta/settings`, the doc path check of `GET /doc` ([`resolve`]: the
//! reader's `resolve_doc` over the live root and the archive roots, at most
//! `MAX_DOC` bytes), the clock and a random request id. `GET`/`HEAD` is the
//! unguarded status read; every other method passes the CSRF guard (verb
//! `list`) before the body is read, so a refused request reads nothing and
//! writes nothing.
//! Test: `share_matches_the_python_goldens_through_the_live_server`,
//! `share_refusals_leave_every_file_unchanged`,
//! `share_store_error_is_a_fixed_500` (tests/dashboard_writes_pr3c.rs).
// #12717: PR3c-1, the share route.

use std::io::{self, Read};
use std::path::PathBuf;

use super::csrf::content_length;
use super::{LiveError, LiveSources, LiveViews};
use crate::dashboard::serve::reader::{MAX_DOC, resolve_doc};
use crate::dashboard::serve::seam::{Exchange, Views};
use crate::dashboard::serve::{ServeError, ServeOptions};
use crate::dashboard::{Format, Store};
use crate::share::dashboard::{Request, Route};

/// What the share route reads besides the views' own state.
pub(super) struct ShareSources {
    /// The dashboard store as the port reads it (`meta/settings`).
    store: Store,
    /// The share log `last_shares` reads.
    log: PathBuf,
}

impl ShareSources {
    /// The store `opts` names and the share log `src`'s environment names.
    ///
    /// # Errors
    /// A store format other than `dir` or `jsonl`.
    pub(super) fn new(opts: &ServeOptions, src: &LiveSources) -> Result<Self, LiveError> {
        let format = match opts.store_format.as_str() {
            "dir" => Format::Dir,
            "jsonl" => Format::Jsonl,
            other => {
                return Err(ServeError::Store(format!("unknown store format {other:?}")).into());
            }
        };
        let env = |k: &str| (src.env)(k);
        Ok(Self {
            store: Store::new(opts.store_root.clone(), format),
            log: crate::share::requests::log_path(&src.architect_root, &env),
        })
    }
}

/// `handler._resolve(project, path)`: the `GET /doc` path check.
fn resolve(v: &LiveViews, project: &str, path: &str) -> Option<PathBuf> {
    let rel: Vec<String> = path.split('/').map(str::to_owned).collect();
    let extra = || v.archive_roots(project, &rel);
    resolve_doc(&(v.projects)(), project, &rel, &extra)
        .filter(|r| std::fs::metadata(r).is_ok_and(|m| m.len() <= MAX_DOC))
}

/// The parsed query as query text the port parses again.
fn query_text(query: &[(String, Vec<String>)]) -> String {
    fn enc(t: &str, out: &mut String) {
        for b in t.bytes() {
            if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                out.push(char::from(b));
            } else {
                out.push_str(&format!("%{b:02X}"));
            }
        }
    }
    let mut out = String::new();
    for (k, vals) in query {
        for v in vals {
            if !out.is_empty() {
                out.push('&');
            }
            enc(k, &mut out);
            out.push('=');
            enc(v, &mut out);
        }
    }
    out
}

/// Eight hex digits from `/dev/urandom` (`secrets.token_hex(4)`).
fn hex8() -> io::Result<String> {
    let mut raw = [0u8; 4];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut raw)?;
    Ok(raw.iter().map(|b| format!("{b:02x}")).collect())
}

/// Why: `dashboard_share.handle(handler, parts, host_ok, origin_ok)`.
/// What: the guard runs first for a write; an admitted write reads the body
/// and a request id, then [`crate::share::dashboard::handle`] answers. The
/// port's own 404 (session mode, an extra segment) wins over the guard's
/// answer, as in the Python. A request id that cannot be made is a 500
/// before any file is touched.
/// Test: `share_matches_the_python_goldens_through_the_live_server`,
/// `share_refusals_leave_every_file_unchanged`.
///
/// # Errors
/// The response write failed.
pub(super) fn handle(v: &LiveViews, parts: &[String], ex: &mut dyn Exchange) -> io::Result<()> {
    let method = ex.method().to_owned();
    let read = matches!(method.as_str(), "GET" | "HEAD");
    let refused = if read {
        None
    } else {
        super::writes::refusal(v, &*ex, "list")
    };
    let served = v.architect && parts.is_empty();
    let (mut raw, mut id) = (Vec::new(), String::new());
    if served && !read && refused.is_none() {
        let n = {
            let header = |h: &str| ex.header(h).map(str::to_owned);
            content_length(&header)
        };
        // The guard admitted only a valid length.
        raw = ex.read_body(n.unwrap_or(0))?;
        id = match hex8() {
            Ok(id) => id,
            Err(e) => {
                tracing::warn!("internal error on {method} /api/share: request id: {e}");
                return ex.err(500, "internal", "internal error");
            }
        };
    }
    let query = query_text(ex.query());
    let segs: Vec<&str> = parts.iter().map(String::as_str).collect();
    let resolve = |p: &str, path: &str| resolve(v, p, path);
    let now = || crate::classify::alerts::iso(v.now().floor());
    let hex = || id.clone();
    let route = Route {
        mode: if v.architect { "architect" } else { "session" },
        inbox: &v.inbox,
        log: &v.share.log,
        store: &v.share.store,
        resolve: &resolve,
        now: &now,
        hex8: &hex,
    };
    let req = Request {
        method: &method,
        parts: &segs,
        query: &query,
        body: &raw,
    };
    let reply = crate::share::dashboard::handle(&route, &req, || refused);
    if let Some(line) = &reply.log {
        tracing::warn!("{}", line.trim_end());
    }
    ex.send_json(reply.status, &reply.body)
}

#[cfg(test)]
mod tests {
    use super::query_text;

    #[test]
    fn query_text_round_trips_through_the_port() {
        let q = vec![
            ("project".to_owned(), vec!["proj a".to_owned()]),
            ("path".to_owned(), vec!["docs/é&x=1.md".to_owned()]),
        ];
        assert_eq!(
            query_text(&q),
            "project=proj%20a&path=docs%2F%C3%A9%26x%3D1.md"
        );
    }
}
