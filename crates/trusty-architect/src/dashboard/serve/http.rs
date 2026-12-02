//! HTTP/1.0 framing as `BaseHTTPRequestHandler` does it: the request line,
//! the headers, and the response with Python's status phrases.
//!
//! Why: the browser, the console and the tests talk to the Python server's
//! exact framing (one request per connection, `HTTP/1.0` status line, the
//! `send_error` HTML page for a request it cannot route).
//! What: [`read_request`] parses one request from a buffered stream;
//! [`Conn`] holds it and writes the response: [`Conn::start`] (status line,
//! `Server`, `Date`), header lines, the body. [`Conn::send_error`] is
//! `send_error`. Every read has the 30 s socket timeout (`REQUEST_TIMEOUT_S`).
//! Test: `unsupported-method` and every case in `tests/dashboard_serve_parity.rs`.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::time::Duration;

/// `REQUEST_TIMEOUT_S`: a stalled client releases its thread after this.
pub(crate) const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// `http.server`'s line limit.
const MAX_LINE: u64 = 65536;
/// `http.client`'s header count limit.
const MAX_HEADERS: usize = 100;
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
        414 => "URI Too Long",
        415 => "Unsupported Media Type",
        431 => "Request Header Fields Too Large",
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
        400 => "Bad request syntax or unsupported method",
        414 => "URI is too long",
        431 => "The server refused this request because the request header fields are too large",
        501 => "Server does not support this operation",
        _ => "",
    }
}

/// One parsed request.
#[derive(Debug, Clone, Default)]
pub(crate) struct Request {
    /// `command`.
    pub(crate) method: String,
    /// `path`: the raw request target.
    pub(crate) target: String,
    /// Headers in arrival order.
    pub(crate) headers: Vec<(String, String)>,
}

impl Request {
    /// `headers.get(name)`: the first value, name matched without case.
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// Why a request could not be parsed: the `send_error` status and message.
pub(crate) type BadRequest = (u16, String);

fn read_line(r: &mut impl BufRead) -> io::Result<Option<Vec<u8>>> {
    let mut buf = Vec::new();
    let n = r.take(MAX_LINE + 1).read_until(b'\n', &mut buf)?;
    if n == 0 {
        return Ok(None);
    }
    Ok(Some(buf))
}

/// `handle_one_request` up to the method dispatch. `Ok(None)`: the client
/// sent nothing. `Ok(Some(Err(..)))`: a malformed request to answer with
/// `send_error`.
pub(crate) fn read_request(
    r: &mut impl BufRead,
) -> io::Result<Option<Result<Request, BadRequest>>> {
    let Some(line) = read_line(r)? else {
        return Ok(None);
    };
    if line.len() as u64 > MAX_LINE {
        return Ok(Some(Err((414, String::new()))));
    }
    let text = String::from_utf8_lossy(&line);
    let reqline = text.trim_end_matches(['\r', '\n']);
    let words: Vec<&str> = reqline.split_whitespace().collect();
    if words.is_empty() {
        return Ok(None);
    }
    let bad = || {
        Ok(Some(Err((
            400,
            format!("Bad request syntax ({})", crate::pystr::py_repr(reqline)),
        ))))
    };
    if words.len() != 3 {
        return bad();
    }
    let version = words[2];
    let Some(num) = version.strip_prefix("HTTP/") else {
        return Ok(Some(Err((
            400,
            format!("Bad request version ({})", crate::pystr::py_repr(version)),
        ))));
    };
    if !num
        .split_once('.')
        .is_some_and(|(a, b)| a == "1" && !b.is_empty() && b.bytes().all(|c| c.is_ascii_digit()))
    {
        return Ok(Some(Err((
            400,
            format!("Bad request version ({})", crate::pystr::py_repr(version)),
        ))));
    }
    let mut headers = Vec::new();
    loop {
        let Some(h) = read_line(r)? else { break };
        if h.len() as u64 > MAX_LINE {
            return Ok(Some(Err((431, "Line too long".into()))));
        }
        let h = String::from_utf8_lossy(&h).into_owned();
        let h = h.trim_end_matches(['\r', '\n']);
        if h.is_empty() {
            break;
        }
        if headers.len() >= MAX_HEADERS {
            return Ok(Some(Err((431, "Too many headers".into()))));
        }
        if let Some((k, v)) = h.split_once(':') {
            headers.push((k.to_owned(), v.trim().to_owned()));
        }
    }
    Ok(Some(Ok(Request {
        method: words[0].to_owned(),
        target: words[1].to_owned(),
        headers,
    })))
}

/// `email.utils.formatdate(usegmt=True)` for now.
fn http_date() -> String {
    chrono::Utc::now()
        .format("%a, %d %b %Y %H:%M:%S GMT")
        .to_string()
}

/// One connection: the parsed request, the body reader and the response writer.
pub(crate) struct Conn {
    pub(crate) req: Request,
    reader: BufReader<TcpStream>,
    writer: TcpStream,
}

impl Conn {
    /// Wraps a connected stream with the request timeout set.
    ///
    /// # Errors
    /// The stream could not be cloned or configured.
    pub(crate) fn accept(stream: TcpStream) -> io::Result<(BufReader<TcpStream>, TcpStream)> {
        stream.set_read_timeout(Some(REQUEST_TIMEOUT))?;
        stream.set_write_timeout(Some(REQUEST_TIMEOUT))?;
        let writer = stream.try_clone()?;
        Ok((BufReader::new(stream), writer))
    }

    /// A connection that has read `req`.
    pub(crate) fn new(req: Request, reader: BufReader<TcpStream>, writer: TcpStream) -> Self {
        Self {
            req,
            reader,
            writer,
        }
    }

    /// Reads up to `n` body bytes (`rfile.read(n)`).
    ///
    /// # Errors
    /// The socket read failed or timed out.
    pub(crate) fn read_body(&mut self, n: usize) -> io::Result<Vec<u8>> {
        let mut out = Vec::with_capacity(n.min(1 << 20));
        (&mut self.reader).take(n as u64).read_to_end(&mut out)?;
        Ok(out)
    }

    /// The write half (the SSE stream writes to it directly).
    pub(crate) fn writer(&mut self) -> &mut TcpStream {
        &mut self.writer
    }

    /// Writes raw bytes and flushes.
    ///
    /// # Errors
    /// The socket write failed.
    pub(crate) fn write_raw(&mut self, data: &[u8]) -> io::Result<()> {
        self.writer.write_all(data)?;
        self.writer.flush()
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
    /// The socket write failed.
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
/// The socket write failed.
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
