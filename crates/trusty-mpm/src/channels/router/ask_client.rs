//! The daemon's client for one assistant instance's ask daemon (#13417).
//!
//! Why: a routed Slack DM is answered by the instance `ta ask-daemon <id>`
//! already serves. trusty-mpm has no Cargo edge on trusty-assistants (it
//! would pull the memory and search engines in), so this mirrors the
//! console's client (`trusty-console/src/assistants_uds/ask.rs`, ruling
//! Df0): never start a daemon, never hang on one, and keep the write half
//! open until the reply arrives (the daemon reads EOF as a hang-up).
//! What: [`socket_path_in`] is `ta`'s socket spelling; [`ask_socket`] dials
//! it with `connect_hardened`, writes one protocol-1 request with origin
//! `event`, reads one reply line and returns the answer or an [`AskFailure`].
//! A routed DM is not the owner's turn: origin `event` gives it `ta`'s
//! read-only tools (`ToolScope::ReadOnly`). Write and send tools for a
//! non-owner sender are an owner decision pending #12975 PR 2. The origin
//! is a constant; no caller can send `chat` or the owner's `cli`.
//! Test: `router_tests.rs` (`ask_client_*`, and the routed tests over a fake
//! ask daemon).

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use trusty_common::uds::{UdsSecurityError, connect_hardened};

/// The protocol version a request with no kind is sent at; every daemon
/// build accepts it (`ask/daemon/mod.rs` `MIN_PROTOCOL_VERSION`).
pub const REQUEST_PROTOCOL: u32 = 1;

/// The origin every routed ask names: a channel event, not the owner's
/// turn, so `ta` gives it read-only tools (#12453; Architect ruling on
/// #13417, option b).
pub const ROUTED_ORIGIN: &str = "event";

/// Bound on dialling the socket.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);

/// Bound on one whole ask, connect included.
///
/// Why: the routed ask runs inside the Socket Mode effect, which
/// `ACT_TIMEOUT` (60 s) bounds; this leaves room for the reply post
/// (`POST_TIMEOUT`, 10 s) so the claim settles with the real outcome.
pub const ASK_TIMEOUT: Duration = Duration::from_secs(45);

/// Largest reply line read, newline included (`ta`'s `MAX_LINE_BYTES`).
pub const MAX_REPLY_BYTES: usize = 1024 * 1024;

/// Why an ask produced no answer; none is ever an answer.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AskFailure {
    /// No socket, or nobody listening: the daemon is not running.
    #[error("the ask daemon is not running")]
    NotRunning,
    /// The socket failed the hardened check, or the connect failed.
    #[error("the ask socket could not be dialled")]
    Unreachable,
    /// No reply within the bound.
    #[error("no reply in time")]
    Timeout,
    /// Sending or reading failed, or the daemon closed without a reply.
    #[error("the exchange failed: {0}")]
    Exchange(&'static str),
    /// The reply was not a valid reply to this request.
    #[error("malformed reply")]
    BadReply,
    /// The daemon replied with an error outcome.
    #[error("the ask daemon refused the ask")]
    Refused,
}

impl AskFailure {
    /// A content-free code for the log and the claim.
    pub fn code(&self) -> &'static str {
        match self {
            Self::NotRunning => "ask_not_running",
            Self::Unreachable => "ask_unreachable",
            Self::Timeout => "ask_timeout",
            Self::Exchange(_) => "ask_exchange_failed",
            Self::BadReply => "ask_bad_reply",
            Self::Refused => "ask_refused",
        }
    }
}

/// `<data_dir>/trusty-agents-<instance>.sock`, `ta`'s spelling.
///
/// Test: `ask_client_socket_path_follows_the_ta_spelling`.
pub fn socket_path_in(data_dir: &Path, instance: &str) -> PathBuf {
    data_dir.join(format!("trusty-agents-{instance}.sock"))
}

/// The trusty-agents data directory the ask sockets live in, without
/// creating it.
pub fn agents_data_dir() -> Result<PathBuf, String> {
    trusty_common::resolve_data_dir_no_create(trusty_agents_common::health::AGENTS_APP_NAME)
        .map_err(|e| format!("the trusty-agents data directory: {e:#}"))
}

/// Ask the daemon serving `socket` one question; never starts a daemon.
///
/// What: the connect is bounded by [`CONNECT_TIMEOUT`], the whole ask by
/// `ask_timeout`; on a timeout the stream is dropped, which the daemon reads
/// as a hang-up and cancels.
/// Test: `routed_dm_reply_is_posted_to_its_thread`,
/// `ask_socket_down_posts_exactly_one_error_reply`.
pub async fn ask_socket(
    socket: &Path,
    question: &str,
    ask_timeout: Duration,
) -> Result<String, AskFailure> {
    let run = async {
        let stream = match tokio::time::timeout(CONNECT_TIMEOUT, connect(socket)).await {
            Ok(connected) => connected?,
            Err(_) => return Err(AskFailure::Timeout),
        };
        exchange(stream, question).await
    };
    match tokio::time::timeout(ask_timeout, run).await {
        Ok(outcome) => outcome,
        Err(_) => Err(AskFailure::Timeout),
    }
}

/// Dial `socket` with `ta`'s hardened check; absent or refused is
/// [`AskFailure::NotRunning`].
async fn connect(socket: &Path) -> Result<UnixStream, AskFailure> {
    if matches!(std::fs::symlink_metadata(socket), Err(e) if e.kind() == ErrorKind::NotFound) {
        return Err(AskFailure::NotRunning);
    }
    match connect_hardened(socket).await {
        Ok(stream) => Ok(stream),
        Err(UdsSecurityError::StatForConnect { source, .. })
            if source.kind() == ErrorKind::NotFound =>
        {
            Err(AskFailure::NotRunning)
        }
        Err(UdsSecurityError::Connect { source, .. })
            if matches!(
                source.kind(),
                ErrorKind::ConnectionRefused | ErrorKind::NotFound
            ) =>
        {
            Err(AskFailure::NotRunning)
        }
        Err(_) => Err(AskFailure::Unreachable),
    }
}

/// The request line for `question`: protocol 1, origin [`ROUTED_ORIGIN`].
///
/// Test: `ask_client_request_is_protocol_1_with_the_event_origin`.
pub fn request_line(question: &str) -> Vec<u8> {
    let request = serde_json::json!({
        "protocol": REQUEST_PROTOCOL,
        "question": question,
        "origin": ROUTED_ORIGIN,
    });
    let mut line = request.to_string().into_bytes();
    line.push(b'\n');
    line
}

/// Send one request line on `stream` and read one reply line.
async fn exchange(stream: UnixStream, question: &str) -> Result<String, AskFailure> {
    let (read, mut write) = stream.into_split();
    write
        .write_all(&request_line(question))
        .await
        .map_err(|_| AskFailure::Exchange("send"))?;
    let cap = u64::try_from(MAX_REPLY_BYTES)
        .unwrap_or(u64::MAX)
        .saturating_add(1);
    let mut reply = Vec::new();
    let read_result = BufReader::new(read)
        .take(cap)
        .read_until(b'\n', &mut reply)
        .await;
    // Only now may the daemon see EOF.
    drop(write);
    let n = read_result.map_err(|_| AskFailure::Exchange("read"))?;
    if n == 0 || reply.last() != Some(&b'\n') {
        return Err(AskFailure::Exchange("no reply line"));
    }
    parse_reply(&reply)
}

/// The answer in one reply line to a protocol-1 request.
///
/// What: the reply must echo protocol 1; `outcome: answer` with a string
/// `answer` is the answer; `outcome: error` is [`AskFailure::Refused`];
/// anything else is [`AskFailure::BadReply`].
/// Test: `ask_client_parses_answer_error_and_mismatch`.
pub fn parse_reply(line: &[u8]) -> Result<String, AskFailure> {
    let value: serde_json::Value =
        serde_json::from_slice(line).map_err(|_| AskFailure::BadReply)?;
    let protocol = value.get("protocol").and_then(serde_json::Value::as_u64);
    if protocol != Some(u64::from(REQUEST_PROTOCOL)) {
        return Err(AskFailure::BadReply);
    }
    match value.get("outcome").and_then(serde_json::Value::as_str) {
        Some("answer") => value
            .get("answer")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
            .ok_or(AskFailure::BadReply),
        Some("error") => Err(AskFailure::Refused),
        _ => Err(AskFailure::BadReply),
    }
}
