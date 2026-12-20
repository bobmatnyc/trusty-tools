//! The `http` check: the dashboard answers 200 on `/` and `/api/chat/threads`.
//!
//! Why: the crate carries no HTTP client (its dependency list is fixed), and
//! one GET needs only a socket. The crate's `curl` path would add a child
//! process, and its exit codes do not name the failure.
//! What: [`status`] sends one `GET`, reads up to the end of the headers
//! within one deadline and returns the status, or the name of the exception
//! `urllib.request.urlopen` raises for that failure: `URLError` (no
//! connection), `TimeoutError`, `ConnectionResetError`, `RemoteDisconnected`
//! (closed with no reply), `BadStatusLine`, `HTTPError` (4xx, 5xx).
//! Differences: a redirect is not followed, so its 3xx status is a failure;
//! no proxy variable is read; the bound covers the request, not each read.
//! Test: `http_names_each_failure_as_urllib_does`.

use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};

use super::{Cx, Verdict};

/// More than any status line and header block the dashboard sends.
const HEAD_MAX: usize = 64 * 1024;

/// `check_http(c)`.
pub(super) fn check(cx: &Cx<'_>) -> Verdict {
    let mut bad = Vec::new();
    for path in ["/", "/api/chat/threads"] {
        match status(cx.o.http, path, cx.o.limits.http) {
            Ok(200) => {}
            Ok(st) => bad.push(format!("{path} {st}")),
            Err(class) => bad.push(format!("{path} {class}")),
        }
    }
    Ok((!bad.is_empty()).then(|| format!("http: {}", bad.join(", "))))
}

/// The exception class of a failed read.
fn read_class(kind: ErrorKind) -> &'static str {
    match kind {
        ErrorKind::WouldBlock | ErrorKind::TimedOut => "TimeoutError",
        ErrorKind::ConnectionReset => "ConnectionResetError",
        _ => "OSError",
    }
}

/// The status of `GET path`, or the class `urlopen` raises (module doc).
fn status(addr: SocketAddr, path: &str, bound: Duration) -> Result<u16, &'static str> {
    let deadline = Instant::now() + bound;
    let mut s = TcpStream::connect_timeout(&addr, bound).map_err(|_| "URLError")?;
    let request = format!(
        "GET {path} HTTP/1.1\r\nAccept-Encoding: identity\r\nHost: {addr}\r\nConnection: close\r\n\r\n"
    );
    s.set_write_timeout(Some(bound)).map_err(|_| "URLError")?;
    s.write_all(request.as_bytes()).map_err(|_| "URLError")?;
    let (mut head, mut buf) = (Vec::new(), [0_u8; 4096]);
    while head.len() < HEAD_MAX && !head.windows(4).any(|w| w == b"\r\n\r\n") {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err("TimeoutError");
        }
        s.set_read_timeout(Some(left)).map_err(|_| "OSError")?;
        match s.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => head.extend_from_slice(&buf[..n]),
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(read_class(e.kind())),
        }
    }
    if head.is_empty() {
        return Err("RemoteDisconnected");
    }
    let line = head.split(|b| *b == b'\n').next().unwrap_or_default();
    let line = String::from_utf8_lossy(line);
    let mut words = line.split_whitespace();
    let code = words
        .next()
        .filter(|v| v.starts_with("HTTP/"))
        .and_then(|_| words.next())
        .and_then(|c| c.parse::<u16>().ok())
        .filter(|c| (100..1000).contains(c))
        .ok_or("BadStatusLine")?;
    match code {
        200..400 => Ok(code),
        _ => Err("HTTPError"),
    }
}
