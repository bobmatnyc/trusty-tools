//! The status request on an instance's ask socket (#13064).
//!
//! Why: a running daemon could not say which build it is, so the running
//! build could not be proven without a restart log. `agents.health` cannot
//! carry it: it is one socket shared by every daemon, served by the first
//! one only, and its wire type lives in trusty-agents-common.
//! What: a request line `{"protocol":6,"op":"status"}` on the instance's own
//! socket is answered with one [`StatusReply`] line from the compile-time
//! build constants. It takes no ask lock, builds no engine and writes no
//! turn. A daemon built before this accepts at most protocol 5 and replies
//! `protocol_mismatch`; [`query_status`] reports that as
//! [`DaemonStatus::Older`]. No new listener is opened.
//! Test: `super::tests::status_tests`.

use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::unix::OwnedWriteHalf;

use super::{AskDaemonError, AskReply, MAX_LINE_BYTES, ReplyErrorKind, ReplyOutcome};
use crate::build_info;

/// The version a status request is sent at: one above the newest ask
/// protocol, so a daemon of an older build refuses it instead of reading it
/// as an ask with no question.
/// Test: `super::tests::status_tests::an_ask_at_protocol_6_and_a_status_op_below_it_are_refused`.
pub const STATUS_PROTOCOL_VERSION: u32 = 6;

/// The `op` value of a status request.
pub const STATUS_OP: &str = "status";

/// #14811: the feature a client reads before it sends a spoken turn: this
/// daemon honours `spoken` and refuses its yes.
pub const SPOKEN_TURN_FEATURE: &str = "spoken_turn_v1";

/// #14811: this daemon reads a request's `input` mark (`"typed"` or
/// `"spoken"`): only a typed owner chat yes grants with no Touch ID.
pub const TURN_INPUT_FEATURE: &str = "turn_input_v1";

/// What this build's daemon supports, as [`StatusReply::features`] names it.
/// Test: `super::tests::status_tests::status_reply_names_the_spoken_turn_feature`.
pub const FEATURES: &[&str] = &[SPOKEN_TURN_FEATURE, TURN_INPUT_FEATURE];

/// How long [`query_status`] waits for the reply line.
const STATUS_BUDGET: Duration = Duration::from_secs(5);

/// The socket file name's parts around the instance id
/// ([`super::instance_socket_in`]).
const SOCKET_PREFIX: &str = "trusty-agents-";
const SOCKET_SUFFIX: &str = ".sock";

/// What a running daemon reports about its own build.
/// Test: `super::tests::status_tests::status_request_answers_version_and_commit`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusReply {
    /// The instance id the socket serves, from its file name.
    pub instance: String,
    /// The crate version ([`build_info::VERSION`]).
    pub version: String,
    /// The short commit SHA ([`build_info::GIT_HASH`]).
    pub commit: String,
    /// The full commit SHA ([`build_info::GIT_HASH_FULL`]).
    pub commit_full: String,
    /// The commit's committer date ([`build_info::GIT_COMMIT_DATE`]).
    pub commit_date: String,
    /// Whether the build tree was dirty ([`build_info::is_dirty`]).
    pub dirty: bool,
    /// The serving process's id.
    pub pid: u32,
    /// #14811: what this daemon supports ([`FEATURES`]). A daemon built
    /// before #14811 sends no key, which reads as empty: it supports none.
    /// Test: `super::tests::status_tests::status_reply_names_the_spoken_turn_feature`,
    /// `super::tests::status_tests::a_status_reply_without_features_parses_as_none`.
    #[serde(default)]
    pub features: Vec<String>,
}

impl StatusReply {
    /// The reply for the daemon serving `socket`.
    ///
    /// What: every build field comes from [`build_info`]; `instance` is the
    /// id in `trusty-agents-<id>.sock`, else the whole file name.
    /// Test: `super::tests::status_tests::status_request_answers_version_and_commit`.
    pub(super) fn for_socket(socket: &Path) -> Self {
        let name = socket
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let instance = name
            .strip_prefix(SOCKET_PREFIX)
            .and_then(|rest| rest.strip_suffix(SOCKET_SUFFIX))
            .map_or_else(|| name.clone(), str::to_string);
        Self {
            instance,
            version: build_info::VERSION.to_string(),
            commit: build_info::GIT_HASH.to_string(),
            commit_full: build_info::GIT_HASH_FULL.to_string(),
            commit_date: build_info::GIT_COMMIT_DATE.to_string(),
            dirty: build_info::is_dirty(),
            pid: std::process::id(),
            features: FEATURES.iter().map(|f| (*f).to_string()).collect(),
        }
    }

    /// The short SHA, `-dirty` suffixed for a dirty build tree.
    pub fn commit_mark(&self) -> String {
        if self.dirty {
            format!("{}-dirty", self.commit)
        } else {
            self.commit.clone()
        }
    }
}

/// What [`query_status`] found serving a socket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DaemonStatus {
    /// A daemon of this build or later: its own report.
    Current(StatusReply),
    /// A daemon built before #13064: it refused the request, so only its
    /// pid is known.
    Older { pid: u32 },
}

/// Whether `line` is a status request: protocol 6 and `op` `status`.
///
/// What: any other line, including an `op` at another protocol, is left to
/// the ask parser, so protocols 1 to 5 behave exactly as before.
/// Test: `super::tests::status_tests::an_ask_at_protocol_6_and_a_status_op_below_it_are_refused`.
pub(super) fn is_status_request(line: &str) -> bool {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
        return false;
    };
    value.get("protocol").and_then(serde_json::Value::as_u64)
        == Some(u64::from(STATUS_PROTOCOL_VERSION))
        && value.get("op").and_then(serde_json::Value::as_str) == Some(STATUS_OP)
}

/// Write `reply` as one line; a client already gone is not an error.
pub(super) async fn write_status(write: &mut OwnedWriteHalf, reply: &StatusReply) {
    let mut line = match serde_json::to_string(reply) {
        Ok(line) => line,
        Err(e) => {
            tracing::error!(error = %e, "ask daemon: status not serialisable");
            return;
        }
    };
    line.push('\n');
    if let Err(e) = write.write_all(line.as_bytes()).await {
        tracing::info!(error = %e, "ask daemon: client left before the status");
    }
}

/// Ask the daemon serving `socket` which build it is.
///
/// Why: the `ta status` verb's one wire call (#13064).
/// What: the same hardened connect as an ask; nobody serving is `Ok(None)`.
/// The peer must have this process's uid. One request line, one reply line,
/// bounded by [`STATUS_BUDGET`]. A `protocol_mismatch` refusal is
/// [`DaemonStatus::Older`] with the peer's pid (the reply's own pid when the
/// kernel gives none); any other reply is [`AskDaemonError::BadReply`].
/// Test: `super::tests::status_tests::status_request_answers_version_and_commit`,
/// `super::tests::status_tests::an_older_daemon_is_named_by_its_pid`,
/// `super::tests::status_tests::an_absent_socket_has_no_status`.
pub async fn query_status(socket: &Path) -> Result<Option<DaemonStatus>, AskDaemonError> {
    let Some(stream) = super::client::connect(socket).await? else {
        return Ok(None);
    };
    trusty_common::uds::ensure_peer_is_self(&stream).map_err(AskDaemonError::Connect)?;
    let peer = trusty_common::uds::peer_pid(&stream);
    let (read, mut write) = stream.into_split();
    let request = format!("{{\"protocol\":{STATUS_PROTOCOL_VERSION},\"op\":\"{STATUS_OP}\"}}\n");
    write
        .write_all(request.as_bytes())
        .await
        .map_err(AskDaemonError::io("send the status request"))?;
    let mut line = String::new();
    let mut limited = BufReader::new(read).take(MAX_LINE_BYTES);
    let read = tokio::time::timeout(STATUS_BUDGET, limited.read_line(&mut line))
        .await
        .map_err(|_| AskDaemonError::Io {
            what: "read the daemon's status",
            source: std::io::Error::from(std::io::ErrorKind::TimedOut),
        })?
        .map_err(AskDaemonError::io("read the daemon's status"))?;
    drop(write);
    if read == 0 {
        return Err(AskDaemonError::Disconnected);
    }
    parse_status(&line, peer).map(Some)
}

/// The [`DaemonStatus`] in reply `line`; `peer` is the kernel's peer pid.
/// Test: `super::tests::status_tests::an_older_daemon_is_named_by_its_pid`.
pub(super) fn parse_status(line: &str, peer: Option<u32>) -> Result<DaemonStatus, AskDaemonError> {
    if let Ok(reply) = serde_json::from_str::<StatusReply>(line) {
        return Ok(DaemonStatus::Current(reply));
    }
    match serde_json::from_str::<AskReply>(line) {
        Ok(AskReply {
            daemon_pid,
            outcome:
                ReplyOutcome::Error {
                    kind: ReplyErrorKind::ProtocolMismatch,
                    ..
                },
            ..
        }) => Ok(DaemonStatus::Older {
            pid: peer.unwrap_or(daemon_pid),
        }),
        _ => Err(AskDaemonError::BadReply(format!(
            "not a status reply: {}",
            line.trim_end()
        ))),
    }
}
