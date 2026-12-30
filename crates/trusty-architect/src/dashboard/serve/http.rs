//! HTTP/1.0 framing as `BaseHTTPRequestHandler` writes it, into memory: the
//! status line, the headers, and the body with Python's status phrases.
//!
//! Why: the page, the console and the tests read the Python server's exact
//! response framing (`HTTP/1.0` status line, `Server` and `Date` first, the
//! `send_error` HTML page for a method it does not serve). The port opens no
//! socket (#12302): trusty-console hands it a parsed request and the body.
//! What: [`DashRequest`] is the parsed request. [`Conn`] holds it with the
//! body as an in-memory reader and writes the response into a buffer:
//! [`Conn::start`] (status line, `Server`, `Date`), header lines, the body.
//! [`send_error`] is `send_error`. [`DashResponse::parse`] splits the
//! written bytes back into status, headers and body for the caller; an SSE
//! answer also carries its open [`EventStream`] (#13508).
//! Test: `unsupported-method` and every case in `tests/dashboard_serve_parity.rs`.

use std::io::{self, Cursor, Read, Write};
use std::sync::Arc;

use super::events::EventStream;

/// `server_version`.
const SERVER: &str = "dashboard-serve";

/// Python 3.14's `HTTPStatus` phrase for the codes the server sends.
pub(crate) fn phrase(code: u16) -> &'static str {
    match code {
        200 => "OK",
        201 => "Created",
        304 => "Not Modified",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        413 => "Content Too Large",
        415 => "Unsupported Media Type",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        _ => "",
    }
}

/// `HTTPStatus.description`, the `send_error` page's explanation line.
fn explain(code: u16) -> &'static str {
    match code {
        501 => "Server does not support this operation",
        _ => "",
    }
}

/// One parsed request: what `BaseHTTPRequestHandler` has read before it
/// dispatches on the method.
#[derive(Debug, Clone, Default)]
pub struct DashRequest {
    /// `command`: the method.
    pub method: String,
    /// `path`: the raw request target, path and query.
    pub target: String,
    /// Headers in arrival order.
    pub headers: Vec<(String, String)>,
}

impl DashRequest {
    /// `headers.get(name)`: the first value, name matched without case.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// One response as the server framed it.
///
/// Why: the console needs the status, the headers and the body as parts; the
/// parity test needs the exact bytes the Python server would have written.
/// What: `raw` is the full HTTP/1.0 response; the other fields are parsed
/// from it. A `HEAD` response carries its headers and an empty body.
/// Test: `dashboard_serve_matches_python_goldens`.
#[derive(Debug, Clone, Default)]
pub struct DashResponse {
    /// The status code.
    pub status: u16,
    /// The reason phrase (`send_error` puts its message here).
    pub reason: String,
    /// Header lines after the status line, in order (`Server` and `Date` first).
    pub headers: Vec<(String, String)>,
    /// The body.
    pub body: Vec<u8>,
    raw: Vec<u8>,
    events: Option<Arc<EventStream>>,
}

impl DashResponse {
    /// Splits written bytes into status, reason, headers and body. Bytes with
    /// no status line give status 500 and keep `raw` as written.
    pub(crate) fn parse(raw: Vec<u8>) -> Self {
        let split = raw.windows(4).position(|w| w == b"\r\n\r\n");
        let (head, body) = match split {
            Some(i) => (&raw[..i], raw[i + 4..].to_vec()),
            None => (&raw[..], Vec::new()),
        };
        let head = String::from_utf8_lossy(head).into_owned();
        let mut lines = head.split("\r\n");
        let status_line = lines.next().unwrap_or("");
        let mut words = status_line.splitn(3, ' ');
        let _version = words.next();
        let status = words.next().and_then(|c| c.parse().ok()).unwrap_or(500);
        let reason = words.next().unwrap_or("").to_owned();
        let headers = lines
            .filter(|l| !l.is_empty())
            .map(|l| {
                let (k, v) = l.split_once(": ").unwrap_or((l, ""));
                (k.to_owned(), v.to_owned())
            })
            .collect();
        Self {
            status,
            reason,
            headers,
            body,
            raw,
            events: None,
        }
    }

    /// The same response, left open for `events`.
    pub(crate) fn with_events(mut self, events: Option<EventStream>) -> Self {
        self.events = events.map(Arc::new);
        self
    }

    /// The open part of an SSE answer, for the host to send after `body`;
    /// `None` for a complete answer. Dropping it ends the subscription.
    /// Test: `a_write_wakes_the_stream_the_handler_returns`.
    // #13508
    pub fn take_events(&mut self) -> Option<Arc<EventStream>> {
        self.events.take()
    }

    /// The response exactly as the server framed it.
    pub fn raw(&self) -> &[u8] {
        &self.raw
    }
}

/// `email.utils.formatdate(usegmt=True)` for now.
fn http_date() -> String {
    chrono::Utc::now()
        .format("%a, %d %b %Y %H:%M:%S GMT")
        .to_string()
}

/// One request in flight: the parsed request, the body reader and the
/// response buffer.
pub(crate) struct Conn {
    pub(crate) req: DashRequest,
    reader: Cursor<Vec<u8>>,
    writer: Vec<u8>,
    /// #13508: set by the SSE route, whose answer stays open.
    pub(crate) events: Option<EventStream>,
}

impl Conn {
    /// A request whose body is `body`.
    pub(crate) fn new(req: DashRequest, body: Vec<u8>) -> Self {
        Self {
            req,
            reader: Cursor::new(body),
            writer: Vec::new(),
            events: None,
        }
    }

    /// The response written so far.
    pub(crate) fn into_response(self) -> DashResponse {
        DashResponse::parse(self.writer).with_events(self.events)
    }

    /// Reads up to `n` body bytes (`rfile.read(n)`).
    ///
    /// # Errors
    /// The read failed (an in-memory read does not).
    pub(crate) fn read_body(&mut self, n: usize) -> io::Result<Vec<u8>> {
        let mut out = Vec::with_capacity(n.min(1 << 20));
        (&mut self.reader).take(n as u64).read_to_end(&mut out)?;
        Ok(out)
    }

    /// Appends raw bytes to the response.
    ///
    /// # Errors
    /// The write failed (an in-memory write does not).
    pub(crate) fn write_raw(&mut self, data: &[u8]) -> io::Result<()> {
        self.writer.write_all(data)
    }

    /// `send_response(code)`: the status line plus `Server` and `Date`.
    pub(crate) fn start(code: u16, reason: &str) -> String {
        format!(
            "HTTP/1.0 {code} {reason}\r\nServer: {SERVER}\r\nDate: {}\r\n",
            http_date()
        )
    }

    /// Writes a head (status line and headers) and, unless HEAD, the body.
    ///
    /// # Errors
    /// The write failed.
    pub(crate) fn respond(
        &mut self,
        code: u16,
        headers: &[(&str, String)],
        body: &[u8],
    ) -> io::Result<()> {
        let mut head = Self::start(code, phrase(code));
        for (k, v) in headers {
            head.push_str(k);
            head.push_str(": ");
            head.push_str(v);
            head.push_str("\r\n");
        }
        head.push_str("\r\n");
        let mut out = head.into_bytes();
        if self.req.method != "HEAD" {
            out.extend_from_slice(body);
        }
        self.write_raw(&out)
    }
}

/// `send_error(code, message)` on a raw writer (the request may be unparsed).
///
/// # Errors
/// The write failed.
pub(crate) fn send_error(
    w: &mut impl Write,
    code: u16,
    message: &str,
    head_only: bool,
) -> io::Result<()> {
    let message = if message.is_empty() {
        phrase(code)
    } else {
        message
    };
    let esc = |s: &str| {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    };
    let body = format!(
        "<!DOCTYPE HTML>\n<html lang=\"en\">\n    <head>\n        <meta charset=\"utf-8\">\n        <style type=\"text/css\">\n            :root {{\n                color-scheme: light dark;\n            }}\n        </style>\n        <title>Error response</title>\n    </head>\n    <body>\n        <h1>Error response</h1>\n        <p>Error code: {code}</p>\n        <p>Message: {}.</p>\n        <p>Error code explanation: {code} - {}.</p>\n    </body>\n</html>\n",
        esc(message),
        explain(code)
    );
    let mut out = Conn::start(code, message);
    out.push_str("Connection: close\r\n");
    let has_body = code >= 200 && !matches!(code, 204 | 205 | 304);
    if has_body {
        out.push_str("Content-Type: text/html;charset=utf-8\r\n");
        out.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    out.push_str("\r\n");
    let mut bytes = out.into_bytes();
    if has_body && !head_only {
        bytes.extend_from_slice(body.as_bytes());
    }
    w.write_all(&bytes)?;
    w.flush()
}
