//! The MCP server's `agent.sock` client, in both modes.
//!
//! Why: every tool call must reach the broker as the bytes Python 0.7.0
//! sends (`json.dumps` with its default `", "`/`": "` separators) and every
//! socket failure must surface as Python's refusal (`agent_mcp.py`
//! `CodeSession`, and `run`'s `call` for workflow mode).
//! What: [`CodeSession`] holds at most one attached connection, opened only
//! by `browser_connect`; any socket failure drops it and answers
//! `ServiceUnavailable`, and `GrantEnded` drops it and remembers the reason
//! for the next `NotConnected`. [`WorkflowWire`] is the one connection
//! workflow mode opens at start; a failure closes it for good.
//! Test: `connect_exchange_replays_byte_identically` and
//! `workflow_exchange_replays_byte_identically` in `tests/parity_mcp.rs`;
//! `mcp_session_tests.rs` (#12761).

use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::frame::{HEADER, MAX_FRAME};
use crate::mcp_args::repr;
use crate::mcp_upload::local;
use crate::pyjson::Json;

/// Socket timeout (`TIMEOUT`).
pub const TIMEOUT: Duration = Duration::from_secs(30);
/// #13486: the read timeout of a `page_timing` reply, which comes after its window (at most 30 s).
pub const TIMING_TIMEOUT: Duration = Duration::from_secs(70);
/// #13580: the read timeout of a `page_capture_network` reply: a window of at most 60 s, then the batches.
pub const CAPTURE_TIMEOUT: Duration = Duration::from_secs(180);
/// #14102: the read timeout of a `page_headers` reply. The broker reads up to
/// four values, each at the vault client's own bound, and then waits for the
/// worker's answers. The grants are made before the frame is sent and have
/// their own bounds. Test: `a_slow_vault_read_fits_the_read_timeout`.
pub const HEADERS_TIMEOUT: Duration = Duration::from_secs(
    crate::headers::MAX_HEADERS as u64 * trusty_secrets::granted::RESOLVE_WAIT.as_secs() + 60,
);
/// #14102: the read timeout of an op that may first clear another session's
/// headers. Each command takes at most 8 s, and a write that blocks 5 s more.
/// `close_tab`: 20 s for its turn, the clear and the close, 36 s. `select`: the
/// same with its probe, and 8 s per emulated tab still to be reset.
/// `close_orphans`: 60 s, then 36 s for the last tab it began. A client that gave
/// up first would lose its session. Test: `a_takeover_fits_the_read_timeout`.
pub const TAKEOVER_TIMEOUT: Duration = Duration::from_secs(120);
/// `ServiceUnavailable` message.
pub const UNAVAILABLE: &str = "The Trusty Browser service is not reachable on agent.sock; start it, then call browser_connect again";
/// `NotConnected` message.
pub const NOT_CONNECTED: &str = "No session; call browser_connect first";
/// `AlreadyConnected` message.
pub const ALREADY_CONNECTED: &str = "A session is already held; call browser_disconnect first";

/// Why a reply could not be read; the text is Python's exception message.
#[derive(Debug)]
enum ReplyError {
    Io(io::Error),
    Msg(&'static str),
}

impl ReplyError {
    fn text(&self) -> String {
        match self {
            ReplyError::Msg(m) => (*m).to_owned(),
            ReplyError::Io(e) if e.kind() == io::ErrorKind::UnexpectedEof => {
                "Trusty Browser closed the connection".to_owned()
            }
            ReplyError::Io(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                "timed out".to_owned()
            }
            ReplyError::Io(e) => match e.raw_os_error() {
                Some(n) => format!("[Errno {n}] {}", strerror(n)),
                None => e.to_string(),
            },
        }
    }
}

fn strerror(n: i32) -> String {
    let s = io::Error::from_raw_os_error(n).to_string();
    // Rust appends " (os error N)"; Python prints only the C text.
    s.split(" (os error").next().unwrap_or(&s).to_owned()
}

/// The read timeout of a slow op's reply; `None` keeps [`TIMEOUT`].
fn slow_reply(op: &str) -> Option<Duration> {
    match op {
        "page_timing" => Some(TIMING_TIMEOUT), // #13486: answers after its observation window.
        "page_capture_network" => Some(CAPTURE_TIMEOUT), // #13580
        crate::pages_console::OP => Some(TIMING_TIMEOUT), // #11213: also after a window of at most 30 s.
        crate::headers::OP => Some(HEADERS_TIMEOUT),      // #14102
        // #14813: `panel_page` takes a tab as `select` does.
        "select" | "close_tab" | "close_orphans" | crate::panel_open::OP => Some(TAKEOVER_TIMEOUT), // #14102
        crate::handoffs::ACCEPT => Some(TAKEOVER_TIMEOUT), // #14815: so does this.
        _ => None,
    }
}

fn open(path: &Path) -> io::Result<UnixStream> {
    let wire = UnixStream::connect(path)?;
    wire.set_read_timeout(Some(TIMEOUT))?;
    wire.set_write_timeout(Some(TIMEOUT))?;
    Ok(wire)
}

/// Request body bytes: `json.dumps(frame, allow_nan=False)`; `None` when over `MAX_FRAME`.
fn request_body(frame: &Json) -> Option<Vec<u8>> {
    let body = frame.dumps_spaced().ok()?;
    (body.len() <= MAX_FRAME).then(|| body.into_bytes())
}

/// Send one request and read one reply (Python `read_reply`).
fn exchange(wire: &mut UnixStream, body: &[u8]) -> Result<Json, ReplyError> {
    let size = u32::try_from(body.len())
        .map_err(|_| ReplyError::Msg("Trusty Browser request is too large"))?;
    let mut out = size.to_ne_bytes().to_vec();
    out.extend_from_slice(body);
    wire.write_all(&out).map_err(ReplyError::Io)?;
    let mut header = [0u8; HEADER];
    read_full(wire, &mut header, "Trusty Browser closed the connection")?;
    let size = u32::from_ne_bytes(header) as usize;
    if size == 0 || size > MAX_FRAME {
        return Err(ReplyError::Msg("Invalid Trusty Browser frame size"));
    }
    let mut payload = vec![0u8; size];
    read_full(wire, &mut payload, "Trusty Browser reply was interrupted")?;
    let reply =
        Json::parse(&payload).map_err(|_| ReplyError::Msg("Invalid Trusty Browser reply"))?;
    match reply.get("ok") {
        Some(Json::Bool(_)) => Ok(reply),
        _ => Err(ReplyError::Msg("Invalid Trusty Browser reply")),
    }
}

/// `stream.read(n)` on a buffered socket file: short only at EOF.
fn read_full(wire: &mut UnixStream, buf: &mut [u8], short: &'static str) -> Result<(), ReplyError> {
    let mut got = 0;
    while got < buf.len() {
        match wire.read(&mut buf[got..]) {
            Ok(0) => return Err(ReplyError::Msg(short)),
            Ok(n) => got += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(ReplyError::Io(e)),
        }
    }
    Ok(())
}

/// Connect mode's session (Python `CodeSession`).
#[derive(Debug)]
pub struct CodeSession {
    path: PathBuf,
    wire: Option<UnixStream>,
    /// #11239: the last `GrantEnded` reason, so `NotConnected` says why.
    ended: Option<String>,
    /// #12761: the grant the held connection attached to, from the attach acknowledgement.
    grant: Option<String>,
    /// #12983: the names for the page banner; `None` sends no `describe`.
    names: Option<Names>,
}

/// #12983: the MCP client and the project folder.
#[derive(Debug, Default)]
struct Names {
    client: Option<String>,
    project: Option<String>,
}

/// #12983: the characters of a name that are sent; the broker cuts it for the banner.
const NAME_SENT: usize = 256;

impl CodeSession {
    /// A session for the `agent.sock` at `path`; nothing is opened yet.
    pub fn new(path: PathBuf) -> CodeSession {
        CodeSession {
            path,
            wire: None,
            ended: None,
            grant: None,
            names: None,
        }
    }

    /// Name this session's agent to the broker after each attach (#12983).
    ///
    /// What: `project` is the project folder's name alone; the client's name
    /// follows with its `initialize` ([`CodeSession::client`]).
    /// Test: `each_attach_describes_the_client_and_folder_and_a_refusal_changes_nothing`.
    pub fn described(mut self, project: Option<String>) -> CodeSession {
        self.names = Some(Names {
            client: None,
            project,
        });
        self
    }

    /// The client's own name, from its `initialize` (#12983).
    pub(crate) fn client(&mut self, name: &str) {
        if let Some(names) = &mut self.names {
            names.client = Some(name.chars().take(NAME_SENT).collect());
        }
    }

    /// Send the names; a broker that does not know the op refuses it, which changes nothing.
    fn describe(&mut self) -> Result<(), Json> {
        let Some(names) = &self.names else {
            return Ok(());
        };
        let text = |v: &Option<String>| v.as_deref().map_or(Json::Null, Json::from);
        let frame = Json::object([
            ("op", Json::from("describe")),
            ("client", text(&names.client)),
            ("project", text(&names.project)),
        ]);
        self.send(&frame).map(|_| ())
    }

    fn unavailable() -> Json {
        local("ServiceUnavailable", UNAVAILABLE)
    }

    /// Peek without blocking: a closed or failed socket is dead.
    fn alive(wire: &UnixStream) -> bool {
        let mut byte = 0u8;
        // SAFETY: one writable byte, a live socket fd.
        let n = unsafe {
            libc::recv(
                wire.as_raw_fd(),
                (&raw mut byte).cast(),
                1,
                libc::MSG_PEEK | libc::MSG_DONTWAIT,
            )
        };
        match n {
            0 => false,
            n if n > 0 => true,
            _ => io::Error::last_os_error().kind() == io::ErrorKind::WouldBlock,
        }
    }

    /// One frame on the held connection; a failure drops it.
    fn send(&mut self, frame: &Json) -> Result<Json, Json> {
        let body = request_body(frame)
            .ok_or_else(|| local("InvalidRequest", "The request is too large"))?;
        let Some(wire) = self.wire.as_mut() else {
            return Err(Self::unavailable());
        };
        exchange(wire, &body).map_err(|_| {
            self.wire = None;
            Self::unavailable()
        })
    }

    /// `browser_profiles`: a one-shot connection; the session is untouched.
    pub fn profiles(&mut self) -> Result<Json, Json> {
        let held = self.wire.take();
        let result = match open(&self.path) {
            Ok(w) => {
                self.wire = Some(w);
                self.send(&Json::object([("op", Json::from("profiles"))]))
            }
            Err(_) => Err(Self::unavailable()),
        };
        self.wire = held;
        let reply = result?;
        refused_unless_ok(reply)
    }

    /// `browser_connect`: attach to a connected profile (no code).
    ///
    /// Why: a held connection whose grant ended (an extension reload brings a
    /// new browser incarnation) must not block its own reconnect (#12761).
    /// What: refuses `AlreadyConnected` only while the held connection is open
    /// and the broker still lists its grant (`held_grant_listed`); otherwise
    /// drops it and attaches anew.
    /// Test: `a_held_connection_whose_grant_ended_reconnects`,
    /// `a_held_connection_whose_grant_is_listed_is_already_connected`,
    /// `a_failed_grant_probe_keeps_the_held_connection`.
    pub fn connect(&mut self, profile: Option<&str>) -> Result<Json, Json> {
        if self.wire.as_ref().is_some_and(Self::alive) && self.held_grant_listed() {
            return Err(local("AlreadyConnected", ALREADY_CONNECTED));
        }
        self.wire = None;
        self.grant = None;
        self.ended = None; // a new attempt never reports the old grant's end
        self.wire = Some(open(&self.path).map_err(|_| Self::unavailable())?);
        let mut hello = Json::object([("op", Json::from("attach"))]);
        if let Some(p) = profile {
            hello.insert("profile", Json::from(p));
        }
        let reply = self.send(&hello)?;
        if reply.get("ok") != Some(&Json::Bool(true)) {
            self.wire = None; // The broker closes a refused attach; so do we.
            return Err(reply);
        }
        let grant = reply.get("grant").and_then(Json::as_str);
        self.grant = grant.map(str::to_owned);
        self.describe()?; // #12983
        Ok(reply)
    }

    /// #12761: whether the broker still lists the held connection's grant
    /// (`profiles`, a one-shot connection). An unknown grant, or a probe that
    /// fails, answers true: the held connection is kept, as before this check.
    fn held_grant_listed(&mut self) -> bool {
        let Some(grant) = self.grant.clone() else {
            return true;
        };
        let Ok(reply) = self.profiles() else {
            return true;
        };
        match reply.get("profiles") {
            Some(Json::Array(rows)) => rows
                .iter()
                .any(|row| row.get("grant").and_then(Json::as_str) == Some(grant.as_str())),
            _ => true,
        }
    }

    fn not_connected(&self) -> Json {
        let mut frame = local("NotConnected", NOT_CONNECTED);
        if let Some(reason) = &self.ended {
            frame.insert("reason", Json::from(reason.as_str()));
        }
        frame
    }

    /// The held connection, so its broker can be named in a grant (#14102).
    ///
    /// What: `NotConnected` without one; a connection the broker closed is
    /// dropped and answers `ServiceUnavailable`, as a send on it would.
    /// Test: `page_headers_refusals_send_no_frame_and_echo_nothing` in
    /// `tests/parity_mcp.rs`.
    pub(crate) fn held(&mut self) -> Result<&UnixStream, Json> {
        if self.wire.as_ref().is_some_and(|w| !Self::alive(w)) {
            self.wire = None;
            return Err(Self::unavailable());
        }
        self.wire.as_ref().ok_or_else(|| self.not_connected())
    }

    /// Any other op on the attached connection.
    pub fn call(&mut self, op: &str, fields: Vec<(&str, Json)>) -> Result<Json, Json> {
        if self.wire.is_none() {
            return Err(self.not_connected());
        }
        let mut frame = Json::object([("op", Json::from(op))]);
        for (k, v) in fields {
            frame.insert(k, v);
        }
        let slow = slow_reply(op);
        let wait = |wire: Option<&UnixStream>, t: Duration| {
            if let Some(w) = wire.filter(|_| slow.is_some()) {
                let _ = w.set_read_timeout(Some(t));
            }
        };
        wait(self.wire.as_ref(), slow.unwrap_or(TIMEOUT));
        let reply = self.send(&frame);
        wait(self.wire.as_ref(), TIMEOUT);
        let reply = reply?;
        if reply.get("ok") != Some(&Json::Bool(true)) {
            if reply.get("error").and_then(Json::as_str) == Some("GrantEnded") {
                self.wire = None; // The broker closes the socket after this frame.
                let reason = reply
                    .get("reason")
                    .and_then(Json::as_str)
                    .unwrap_or("unknown");
                self.ended = Some(reason.to_owned());
            }
            return Err(reply);
        }
        Ok(reply)
    }

    /// `browser_disconnect`.
    pub fn disconnect(&mut self) -> Json {
        let held = self.wire.take().is_some();
        self.ended = None;
        Json::object([("ok", Json::Bool(true)), ("disconnected", Json::Bool(held))])
    }
}

fn refused_unless_ok(reply: Json) -> Result<Json, Json> {
    if reply.get("ok") == Some(&Json::Bool(true)) {
        Ok(reply)
    } else {
        Err(reply)
    }
}

/// Workflow mode's one connection (Python `run`'s `call`).
#[derive(Debug)]
pub struct WorkflowWire {
    wire: Option<UnixStream>,
}

impl WorkflowWire {
    /// Connect to `agent.sock`.
    pub fn connect(path: &Path) -> io::Result<WorkflowWire> {
        Ok(WorkflowWire {
            wire: Some(open(path)?),
        })
    }

    /// Send `{"op": op, ...fields}`; an `ok:false` reply is its `error` text.
    pub fn call(&mut self, op: &str, fields: Vec<(&str, Json)>) -> Result<Json, String> {
        let mut frame = Json::object([("op", Json::from(op))]);
        for (k, v) in fields {
            frame.insert(k, v);
        }
        let body = request_body(&frame).ok_or("Trusty Browser request is too large")?;
        let Some(wire) = self.wire.as_mut() else {
            return Err(format!("[Errno {}] {}", libc::EBADF, strerror(libc::EBADF)));
        };
        let reply = exchange(wire, &body).map_err(|e| {
            self.wire = None;
            e.text()
        })?;
        if reply.get("ok") == Some(&Json::Bool(true)) {
            return Ok(reply);
        }
        Err(match reply.get("error") {
            None => "Request refused".to_owned(),
            Some(Json::Str(s)) => s.clone(),
            Some(other) => repr(other),
        })
    }
}

#[cfg(test)]
#[path = "mcp_session_tests.rs"]
mod tests;
