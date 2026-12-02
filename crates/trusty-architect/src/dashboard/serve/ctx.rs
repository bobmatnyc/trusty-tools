//! One request in flight: `_send`, `_err`, `_send_validated`, `_body` and
//! the error mapping of `_dispatch_inner`.
//!
//! Why: every route answers through the same header order, gzip rule and
//! `X-Page-Rev`, as `Handler._send` does.
//! What: [`Ctx::send`] writes `Content-Type`, `Vary` (when a gzip copy was
//! considered), `Content-Encoding`, `Content-Length`, `Cache-Control`,
//! `X-Content-Type-Options`, the one-shot CSP and extra headers, then
//! `X-Page-Rev` when the page hash can be read. JSON and HTML over
//! `GZIP_MIN` bytes go gzipped to a client that accepts gzip.
//! [`RouteError`] is the exception a route raises.
//! Test: every case in `tests/dashboard_serve_parity.rs`.

use std::io;
use std::path::PathBuf;

use super::State;
use super::gzip::GZIP_MIN;
use super::http::Conn;
use super::seam::{Exchange, ViewError};
use crate::dashboard::store::py::PyStoreError;
use crate::pyjson_load::PyValue;

/// The exception a route raised.
#[derive(Debug)]
pub(crate) enum RouteError {
    /// `ds.StoreError` and subclasses: `(status, code, message)`.
    Store(u16, String, String),
    /// `FileNotFoundError`: 404 `missing file: <path>`.
    Missing(PathBuf),
    /// The client went away: no response.
    Gone(io::Error),
    /// Anything else: 500 `internal error`.
    Internal(String),
}

impl From<io::Error> for RouteError {
    fn from(e: io::Error) -> Self {
        Self::Gone(e)
    }
}

impl From<PyStoreError> for RouteError {
    fn from(e: PyStoreError) -> Self {
        match e.http() {
            Some((status, code)) => Self::Store(status, code.to_owned(), e.to_string()),
            None => Self::Internal(format!("{}: {e}", e.class())),
        }
    }
}

impl From<ViewError> for RouteError {
    fn from(e: ViewError) -> Self {
        match e {
            ViewError::Store {
                status,
                code,
                message,
            } => Self::Store(status, code, message),
            ViewError::Failed(m) => Self::Internal(m),
        }
    }
}

/// `ds.StoreError(message)`: 400 `invalid_argument`.
pub(crate) fn store_error(message: &str) -> RouteError {
    RouteError::Store(400, "invalid_argument".into(), message.into())
}

/// A route's result.
pub(crate) type Res = Result<(), RouteError>;

/// The request in flight.
pub(crate) struct Ctx<'a> {
    pub(crate) st: &'a State,
    pub(crate) conn: Conn,
    pub(crate) path: String,
    pub(crate) query: Vec<(String, Vec<String>)>,
    pub(crate) raw_query: String,
    pub(crate) csp: Option<String>,
    pub(crate) extra: Vec<(&'static str, String)>,
}

impl Ctx<'_> {
    /// `self.command`.
    pub(crate) fn method(&self) -> &str {
        &self.conn.req.method
    }

    /// `self.headers.get(name)`.
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.conn.req.header(name)
    }

    fn accepts_gzip(&self) -> bool {
        self.header("Accept-Encoding")
            .is_some_and(|v| v.to_lowercase().contains("gzip"))
    }

    /// `_send(status, body, ctype, cache, gz)`.
    pub(crate) fn send(
        &mut self,
        status: u16,
        body: Vec<u8>,
        ctype: &str,
        cache: &str,
        gz: Option<Vec<u8>>,
    ) -> Res {
        let accepts = self.accepts_gzip();
        let gz = match gz {
            None if body.len() > GZIP_MIN
                && (ctype.starts_with("application/json") || ctype.starts_with("text/html")) =>
            {
                Some(if accepts {
                    self.st.gzip.of(&body)
                } else {
                    Vec::new()
                })
            }
            other => other,
        };
        let gzip_ok = accepts && gz.as_ref().is_some_and(|g| !g.is_empty());
        let mut headers: Vec<(&str, String)> = vec![("Content-Type", ctype.to_owned())];
        if gz.is_some() {
            headers.push(("Vary", "Accept-Encoding".into()));
        }
        if gzip_ok {
            headers.push(("Content-Encoding", "gzip".into()));
        }
        let body = match (gzip_ok, gz) {
            (true, Some(g)) => g,
            _ => body,
        };
        headers.push(("Content-Length", body.len().to_string()));
        headers.push(("Cache-Control", cache.to_owned()));
        headers.push(("X-Content-Type-Options", "nosniff".into()));
        if let Some(csp) = self.csp.take() {
            headers.push(("Content-Security-Policy", csp));
        }
        headers.extend(std::mem::take(&mut self.extra));
        if let Ok(rev) = self.st.rev() {
            headers.push(("X-Page-Rev", rev));
        }
        self.conn.respond(status, &headers, &body)?;
        Ok(())
    }

    /// `_send(status, payload)` for a JSON value.
    pub(crate) fn send_value(&mut self, status: u16, v: &PyValue) -> Res {
        self.send_json(status, &crate::pyval::dumps(v, None, true))
    }

    /// `_send(status, payload)` for JSON text a view already dumped.
    pub(crate) fn send_json(&mut self, status: u16, json: &str) -> Res {
        self.send(
            status,
            json.as_bytes().to_vec(),
            "application/json; charset=utf-8",
            "no-store",
            None,
        )
    }

    /// `_err(status, code, message)`.
    pub(crate) fn err(&mut self, status: u16, code: &str, message: &str) -> Res {
        let v = PyValue::Dict(vec![
            ("error".into(), PyValue::Str(message.into())),
            ("code".into(), PyValue::Str(code.into())),
        ]);
        self.send_value(status, &v)
    }

    /// `_send_validated(body, etag, ctype)`: 304 when `If-None-Match` names
    /// the ETag, else 200 with it and `Cache-Control: no-cache`.
    pub(crate) fn send_validated(&mut self, body: Vec<u8>, etag: &str, ctype: &str) -> Res {
        let hit = self
            .header("If-None-Match")
            .unwrap_or("")
            .split(',')
            .any(|x| x.trim() == etag);
        if hit {
            self.csp = None;
            let mut headers: Vec<(&str, String)> = vec![
                ("ETag", etag.to_owned()),
                ("Vary", "Accept-Encoding".into()),
                ("Cache-Control", "no-cache".into()),
            ];
            if let Ok(rev) = self.st.rev() {
                headers.push(("X-Page-Rev", rev));
            }
            self.conn.respond(304, &headers, &[])?;
            return Ok(());
        }
        self.extra = vec![("ETag", etag.to_owned())];
        self.send(200, body, ctype, "no-cache", None)
    }

    /// `Content-Length` as `_DIGITS.fullmatch` reads it; `None` when it is not plain digits.
    pub(crate) fn content_length(&self, default: &str) -> Option<usize> {
        let raw = self.header("Content-Length").unwrap_or(default).trim();
        if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        Some(raw.parse().unwrap_or(usize::MAX))
    }

    /// `_body()`: the request JSON object, at most `MAX_BODY` bytes.
    pub(crate) fn body(&mut self) -> Result<PyValue, RouteError> {
        let n = self
            .content_length("0")
            .ok_or_else(|| store_error("bad Content-Length"))?;
        if n > super::MAX_BODY {
            return Err(store_error("request body too large"));
        }
        let raw = self.conn.read_body(n)?;
        let text = if raw.is_empty() {
            "{}".to_owned()
        } else {
            String::from_utf8(raw).map_err(|_| store_error("request body is not valid JSON"))?
        };
        match crate::pyjson_load::loads(&text) {
            Ok(v @ PyValue::Dict(_)) => Ok(v),
            Ok(_) => Err(store_error("request body must be a JSON object")),
            Err(_) => Err(store_error("request body is not valid JSON")),
        }
    }

    /// `_actor()`: `X-Actor`, else `page`, at most 40 characters.
    pub(crate) fn actor(&self) -> String {
        self.header("X-Actor")
            .unwrap_or("page")
            .chars()
            .take(40)
            .collect()
    }
}

impl Exchange for Ctx<'_> {
    fn method(&self) -> &str {
        &self.conn.req.method
    }
    fn header(&self, name: &str) -> Option<&str> {
        self.conn.req.header(name)
    }
    fn query(&self) -> &[(String, Vec<String>)] {
        &self.query
    }
    fn port(&self) -> u16 {
        self.st.port
    }
    fn tailnet_names(&self) -> &[String] {
        &self.st.opts.tailnet_names
    }
    fn read_body(&mut self, n: usize) -> io::Result<Vec<u8>> {
        self.conn.read_body(n)
    }
    fn send_json(&mut self, status: u16, json: &str) -> io::Result<()> {
        Ctx::send_json(self, status, json).map_err(to_io)
    }
    fn err(&mut self, status: u16, code: &str, message: &str) -> io::Result<()> {
        Ctx::err(self, status, code, message).map_err(to_io)
    }
}

fn to_io(e: RouteError) -> io::Error {
    match e {
        RouteError::Gone(e) => e,
        other => io::Error::other(format!("{other:?}")),
    }
}
