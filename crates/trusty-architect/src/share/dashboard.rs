//! `dashboard_share.py`: the dashboard's `POST /api/share` and `GET /api/share` (#12296 W3g).
//!
//! Why: the brief viewer's "Share to Slack canvas" and "Share to Notion"
//! buttons only queue a request (the dashboard cannot start the Slack or
//! Notion MCP); the Architect sends it and records the link.
//! What: [`handle`] routes one request, architect mode only. `GET`/`HEAD`
//! `?project=&path=` answers `{requests (newest first, at most 5), last,
//! notion_parent_set}`. `POST {project, path, target}` runs the request
//! guard (`dashboard_secrets.refusal`, passed in: it belongs to the
//! dashboard server port), reads the body, checks the target and the path,
//! refuses Notion with 409 while `meta/settings.notion_share_parent` is
//! unset, then [`super::requests::enqueue`]s with the brief's marker id and
//! title. Bodies are `json.dumps` text, the script's key order included.
//! The path check (`resolve_doc`) is the caller's [`Route::resolve`].
//! Shadow: nothing here is wired into a live server; the caller names the
//! inbox the queue is written to (#12296).
//! Known gap: an uncaught error's log line carries the Rust error text
//! where the server logs `repr(e)`.
//! Test: `share_dashboard_matches_python_goldens`.

use std::path::{Path, PathBuf};

use super::requests::{TARGETS, enqueue, for_doc, last_shares};
use crate::dashboard::{DashError, Store};
use crate::pyjson_load::{PyValue, loads};
use crate::pystr::strip;
use crate::pyval::{dumps, get, py_str, truthy};
use crate::writers::brief_ids::{marker_id, title_of};

/// `PREFIX`: the path segments this route owns.
pub const PREFIX: [&str; 2] = ["api", "share"];

/// What the server supplies to the route.
pub struct Route<'a> {
    /// `config["mode"]`; only `architect` serves the route.
    pub mode: &'a str,
    /// The inbox holding `share-requests.jsonl`.
    pub inbox: &'a Path,
    /// The share log `last_shares` reads (`SHARE_LOG`).
    pub log: &'a Path,
    /// The dashboard store (`meta/settings`).
    pub store: &'a Store,
    /// `handler._resolve(project, path)`: the real path of a readable brief.
    pub resolve: &'a dyn Fn(&str, &str) -> Option<PathBuf>,
    /// The request `ts` text.
    pub now: &'a dyn Fn() -> String,
    /// Eight hex digits for a new request id.
    pub hex8: &'a dyn Fn() -> String,
}

/// One request as the route reads it.
pub struct Request<'a> {
    /// `handler.command`.
    pub method: &'a str,
    /// The segments after `/api/share`.
    pub parts: &'a [&'a str],
    /// The query string (after `?`).
    pub query: &'a str,
    /// The request body.
    pub body: &'a [u8],
}

/// One reply: the HTTP status, the JSON body text, and a server log line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    /// The HTTP status.
    pub status: u16,
    /// `json.dumps(payload)`.
    pub body: String,
    /// What the server writes to stderr, if anything.
    pub log: Option<String>,
}

fn d(pairs: Vec<(&str, PyValue)>) -> PyValue {
    PyValue::Dict(pairs.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
}

fn s(t: &str) -> PyValue {
    PyValue::Str(t.to_owned())
}

fn send(status: u16, v: &PyValue) -> Reply {
    Reply {
        status,
        body: dumps(v, None, true),
        log: None,
    }
}

fn err(status: u16, code: &str, message: &str) -> Reply {
    send(status, &d(vec![("error", s(message)), ("code", s(code))]))
}

/// `%XX` decoding then UTF-8 with replacement (`urllib.parse.unquote`).
fn unquote(t: &str) -> String {
    let b = t.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |c: u8| (c as char).to_digit(16);
        if b[i] == b'%'
            && let (Some(h), Some(l)) = (
                b.get(i + 1).and_then(|c| hex(*c)),
                b.get(i + 2).and_then(|c| hex(*c)),
            )
        {
            out.push(u8::try_from(h * 16 + l).unwrap_or(0));
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `(parse_qs(query).get(key) or [""])[0]`: blank values are dropped.
fn query_first(query: &str, key: &str) -> String {
    for pair in query.split('&') {
        let Some((name, value)) = pair.split_once('=') else {
            continue;
        };
        if value.is_empty() {
            continue;
        }
        if unquote(&name.replace('+', " ")) == key {
            return unquote(&value.replace('+', " "));
        }
    }
    String::new()
}

/// `notion_parent_set(store)`: a non-blank `meta/settings.notion_share_parent`.
///
/// # Errors
/// A store failure other than a missing settings document.
pub fn notion_parent_set(store: &Store) -> Result<bool, DashError> {
    match store.get("meta", "settings") {
        Ok(doc) => Ok(matches!(
            doc.data.get("notion_share_parent"),
            Some(serde_json::Value::String(v)) if !strip(v).is_empty()
        )),
        Err(DashError::NotFound(_)) => Ok(false),
        Err(e) => Err(e),
    }
}

/// An uncaught error: the server's last-resort 500.
#[derive(Debug)]
struct Internal(String);

impl<E: std::fmt::Display> From<E> for Internal {
    fn from(e: E) -> Self {
        Self(e.to_string())
    }
}

fn status(r: &Route<'_>, query: &str) -> Result<Reply, Internal> {
    let (project, path) = (query_first(query, "project"), query_first(query, "path"));
    if project.is_empty() || path.is_empty() || (r.resolve)(&project, &path).is_none() {
        return Ok(err(
            400,
            "bad_request",
            "project and path of a readable brief are required",
        ));
    }
    let reqs: Vec<PyValue> = for_doc(r.inbox, &project, &path)?
        .into_iter()
        .rev()
        .take(5)
        .map(|j| j.0)
        .collect();
    let last = last_shares(&project, &path, r.log)?.0;
    let set = notion_parent_set(r.store)?;
    Ok(send(
        200,
        &d(vec![
            ("requests", PyValue::List(reqs)),
            ("last", last),
            ("notion_parent_set", PyValue::Bool(set)),
        ]),
    ))
}

/// `dashboard_secrets._body`: the body as a JSON object.
fn body(raw: &[u8]) -> Result<PyValue, Reply> {
    let raw: &[u8] = if raw.is_empty() { b"{}" } else { raw };
    let invalid = || err(400, "bad_request", "request body is not valid JSON");
    let text = std::str::from_utf8(raw).map_err(|_| invalid())?;
    match loads(text).map_err(|_| invalid())? {
        v @ PyValue::Dict(_) => Ok(v),
        _ => Err(err(
            400,
            "bad_request",
            "request body must be a JSON object",
        )),
    }
}

fn post(r: &Route<'_>, raw: &[u8]) -> Result<Reply, Internal> {
    let b = match body(raw) {
        Ok(b) => b,
        Err(reply) => return Ok(reply),
    };
    // `str(body.get(k) or "")`.
    let field = |k: &str| {
        get(&b, k)
            .filter(|v| truthy(v))
            .map_or_else(String::new, py_str)
    };
    let (project, path, target) = (field("project"), field("path"), field("target"));
    if !TARGETS.contains(&target.as_str()) {
        return Ok(err(400, "bad_request", "target is slack or notion"));
    }
    let real = if project.is_empty() || path.is_empty() {
        None
    } else {
        (r.resolve)(&project, &path)
    };
    let Some(real) = real else {
        return Ok(err(404, "not_found", "no such document"));
    };
    if target == "notion" && !notion_parent_set(r.store)? {
        return Ok(err(
            409,
            "notion_parent_unset",
            "Set a Notion parent page in settings",
        ));
    }
    // `open(real, encoding="utf-8", errors="replace")`, newlines translated.
    let text = String::from_utf8_lossy(&std::fs::read(&real)?)
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let mb = marker_id(&text);
    let title = title_of(&text, &path);
    let (req, created) = enqueue(
        r.inbox,
        &target,
        &project,
        &path,
        mb.as_deref(),
        &title,
        &(r.now)(),
        r.hex8,
    )?;
    Ok(send(
        200,
        &d(vec![
            ("ok", PyValue::Bool(true)),
            ("queued", PyValue::Bool(created)),
            ("request", req.0),
        ]),
    ))
}

/// `handle(handler, parts, host_ok, origin_ok)`: one `/api/share` request.
///
/// `guard()` is `dashboard_secrets.refusal(...)` for a non-GET request:
/// `Some((status, code, message))` refuses it.
pub fn handle(
    r: &Route<'_>,
    req: &Request<'_>,
    guard: impl FnOnce() -> Option<(u16, String, String)>,
) -> Reply {
    if r.mode != "architect" || !req.parts.is_empty() {
        return err(404, "not_found", "no such path");
    }
    let res = if matches!(req.method, "GET" | "HEAD") {
        status(r, req.query)
    } else if let Some((st, code, message)) = guard() {
        return err(st, &code, &message);
    } else {
        post(r, req.body)
    };
    res.unwrap_or_else(|Internal(e)| Reply {
        log: Some(format!(
            "internal error on {} /api/share: {e}\n",
            req.method
        )),
        ..err(500, "internal", "internal error")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_first_follows_parse_qs() {
        assert_eq!(query_first("project=a&path=b%2Fc.md", "path"), "b/c.md");
        assert_eq!(query_first("project=&project=x", "project"), "x");
        assert_eq!(query_first("p+q=a+b%zz", "p q"), "a b%zz");
        assert_eq!(query_first("project", "project"), "");
        assert_eq!(query_first("x=%C3%A9%FF", "x"), "é\u{fffd}");
    }
}
