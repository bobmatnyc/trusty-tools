//! The live reads behind `service_directory`'s health part (#12453).
//!
//! Why: an unreachable service must be reported as what went wrong, never as
//! one "unknown". A runtime with an overridden data directory sees no bus
//! socket while the bus is up elsewhere, and "no socket here" must read
//! differently from "the bus refused" or "the bus timed out".
//! What: [`read_unary`] sends one read method over a Unix socket, one dial, no
//! retry, bounded by a timeout, and names each failure as a [`ReadFailure`].
//! It creates no directory and no socket file. [`Probe`] holds what the tool
//! reads: the event bus socket, the console socket, the timeout and whether
//! the data directory is overridden. A refused `TRUSTY_EVENTS_SOCKET` keeps
//! the helper's reason, bounded, quoting the value only when it is an
//! absolute path (#12972).
//! Test: `super::super::tests::service_directory_tests` — the whole module.

use std::ffi::OsStr;
use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde_json::json;
use trusty_common::console_rpc::CONSOLE_SERVICE;
use trusty_common::control_bus::{TRUSTY_EVENTS_SOCKET_ENV, events_dial_socket_path};
use trusty_common::data_dir::DATA_DIR_OVERRIDE_ENV;
use trusty_common::uds::rpc::UdsRpcError;
use trusty_common::uds::server::RpcResponse;
use trusty_common::uds::{
    ConnectRetry, MAX_FRAME_BYTES, SOCKET_DIR_MODE, UdsSecurityError, send_framed_request_retrying,
};

/// How long one read waits, dial included.
pub(crate) const READ_TIMEOUT: Duration = Duration::from_secs(2);

/// The JSON-RPC id every read sends; a reply carrying another id is refused.
const REQUEST_ID: u64 = 1;

/// Why one read returned no usable reply.
///
/// Why: each arm is a different fact for the reader: nothing listens where
/// this runtime looks, the directory is not trusted, the peer refused, hung
/// up or stayed silent, or it answered with an error or with bytes that do
/// not decode.
/// What: [`ReadFailure::as_str`] is the state name printed in the output; an
/// RPC error keeps only its numeric code, never the peer's message.
/// Test: `super::super::tests::service_directory_tests::no_socket_is_its_own_state`,
/// `super::super::tests::service_directory_tests::a_wide_directory_is_its_own_state`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReadFailure {
    /// The socket path could not be resolved.
    SocketPathUnresolved,
    /// A socket setting in the environment was refused; nothing was dialed.
    SocketSettingRefused,
    /// No socket file at the resolved path.
    NoSocket,
    /// The socket's directory is not mode 0700, so a dial is refused.
    DirectoryModeRefused,
    /// The socket failed another pre-dial trust check.
    SocketUntrusted,
    /// The socket file exists and the connect was refused.
    ConnectRefused,
    /// The peer closed the connection without a reply.
    PeerHungUp,
    /// The exchange did not finish within the timeout.
    Timeout,
    /// Writing the request or reading the reply failed at the OS level.
    ExchangeFailed,
    /// The peer answered with a JSON-RPC error.
    RpcError {
        /// The JSON-RPC error code.
        code: i64,
    },
    /// The reply did not decode as the expected type.
    Undecodable,
}

impl ReadFailure {
    /// The state name printed in the output.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::SocketPathUnresolved => "socket_path_unresolved",
            Self::SocketSettingRefused => "socket_setting_refused",
            Self::NoSocket => "no_socket",
            Self::DirectoryModeRefused => "directory_mode_refused",
            Self::SocketUntrusted => "socket_untrusted",
            Self::ConnectRefused => "connect_refused",
            Self::PeerHungUp => "peer_hung_up",
            Self::Timeout => "timeout",
            Self::ExchangeFailed => "exchange_failed",
            Self::RpcError { .. } => "rpc_error",
            Self::Undecodable => "reply_undecodable",
        }
    }

    /// One plain sentence for the reader.
    pub(crate) fn meaning(self) -> &'static str {
        match self {
            Self::SocketPathUnresolved => "this runtime could not resolve where the socket lives",
            Self::SocketSettingRefused => {
                "a socket setting in this runtime's environment is not a usable socket path, \
                 so nothing was dialed"
            }
            Self::NoSocket => "no socket exists where this runtime looks; nothing listens there",
            Self::DirectoryModeRefused => {
                "the socket's directory is not private (mode 0700), so the dial was refused"
            }
            Self::SocketUntrusted => "the socket failed a trust check, so the dial was refused",
            Self::ConnectRefused => "a socket file exists but nothing accepted the connection",
            Self::PeerHungUp => "the service closed the connection without answering",
            Self::Timeout => "the service did not answer within the time limit",
            Self::ExchangeFailed => "the request or reply failed in transit",
            Self::RpcError { .. } => "the service answered the health request with an error",
            Self::Undecodable => "the service answered with a reply this build cannot read",
        }
    }
}

/// Where the event bus socket is, or why it is not known.
///
/// Why: #12972 — a refused [`TRUSTY_EVENTS_SOCKET_ENV`] and an unresolvable
/// data directory are different facts, and only the first names a setting.
/// What: `At` is the resolved path; `Unresolved` is the data-directory
/// failure; `SettingRefused` carries the reason from [`setting_reason`].
/// Test: `super::super::tests::service_directory_tests::a_bad_events_socket_setting_is_named`,
/// `super::super::tests::service_directory_tests::an_unresolvable_data_dir_keeps_its_wording`.
#[derive(Debug, Clone)]
pub(crate) enum EventsSocket {
    /// The resolved socket path.
    At(PathBuf),
    /// The default path could not be resolved.
    Unresolved,
    /// [`TRUSTY_EVENTS_SOCKET_ENV`] is set and was refused; the bounded reason.
    SettingRefused(String),
}

impl EventsSocket {
    /// Classify one [`events_dial_socket_path`] result.
    ///
    /// What: `setting` is the raw [`TRUSTY_EVENTS_SOCKET_ENV`] value. An
    /// error while it is set came from the override check (the helper never
    /// falls back), so it becomes [`setting_reason`]; any other error is
    /// [`EventsSocket::Unresolved`], as before.
    /// Test: `super::super::tests::service_directory_tests::a_refused_setting_reason_is_the_helpers_text_bounded`,
    /// `super::super::tests::service_directory_tests::a_refused_non_path_value_is_withheld`.
    pub(crate) fn from_resolved(
        resolved: anyhow::Result<PathBuf>,
        setting: Option<&OsStr>,
    ) -> Self {
        match (resolved, setting) {
            (Ok(path), _) => Self::At(path),
            // #12972: keep the helper's reason instead of dropping it.
            (Err(e), Some(value)) => Self::SettingRefused(setting_reason(&format!("{e:#}"), value)),
            (Err(_), None) => Self::Unresolved,
        }
    }
}

/// Printed in place of a refused value that is not an absolute path.
const VALUE_WITHHELD: &str = "(value withheld: not an absolute path)";

/// The reason printed for a refused [`TRUSTY_EVENTS_SOCKET_ENV`] `value`,
/// from the helper's error `text`.
///
/// Why: #12972 review — the helper quotes the raw value, and a value that is
/// not a path (a URL with a token, say) must not reach the model.
/// What: an absolute value with no surrounding whitespace is a path, and the
/// text is kept. Otherwise the text is cut at its first `(`, where every
/// helper message that quotes the value starts quoting it, and
/// [`VALUE_WITHHELD`] is appended. A text with no `(` is kept only for a
/// blank value (the "set but empty" message); any other is replaced by a
/// fixed sentence. The result goes through [`bounded_reason`].
/// Test: `super::super::tests::service_directory_tests::a_refused_non_path_value_is_withheld`,
/// `super::super::tests::service_directory_tests::a_refused_setting_reason_is_the_helpers_text_bounded`.
pub(crate) fn setting_reason(text: &str, value: &OsStr) -> String {
    let is_path = value
        .to_str()
        .is_some_and(|v| v.trim() == v && Path::new(v).is_absolute());
    if is_path {
        return bounded_reason(text);
    }
    let kept = match text.split_once('(') {
        Some((head, _)) => format!("{head}{VALUE_WITHHELD}"),
        None if value.to_string_lossy().trim().is_empty() => text.to_owned(),
        None => format!(
            "{TRUSTY_EVENTS_SOCKET_ENV} is set to a value that is not a usable socket path \
             {VALUE_WITHHELD}"
        ),
    };
    bounded_reason(&kept)
}

/// The longest refused-setting reason printed, in characters.
pub(crate) const MAX_REASON_CHARS: usize = 240;

/// `text` with control characters replaced by spaces, cut to
/// [`MAX_REASON_CHARS`] characters; a cut text ends in `…`.
///
/// Why: #12972 — the helper's text names the variable and may quote an
/// absolute path; a long or odd one must not flood or reshape the output.
/// Test: `super::super::tests::service_directory_tests::a_refused_setting_reason_is_the_helpers_text_bounded`.
pub(crate) fn bounded_reason(text: &str) -> String {
    let mut out: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(MAX_REASON_CHARS)
        .collect();
    if text.chars().nth(MAX_REASON_CHARS).is_some() {
        out.pop();
        out.push('\u{2026}');
    }
    out
}

/// What `service_directory` reads in one call.
///
/// Why: tests pass a temp socket, a stub server and the override fact as
/// inputs; only the live-probe tests set a process environment variable.
/// What: `events` is the event bus socket or why it is unknown; `console` is
/// the resolved console path (`None` when it could not be resolved);
/// `overridden` is whether the data directory comes from
/// [`DATA_DIR_OVERRIDE_ENV`].
/// Test: `super::super::tests::service_directory_tests::an_overridden_runtime_says_so_without_the_path`.
#[derive(Debug, Clone)]
pub(crate) struct Probe {
    /// The event bus socket.
    pub events: EventsSocket,
    /// The console socket.
    pub console: Option<PathBuf>,
    /// Whether the data directory is overridden.
    pub overridden: bool,
    /// The bound on each read.
    pub timeout: Duration,
}

impl Probe {
    /// This process's sockets, resolved without creating anything.
    ///
    /// What: [`events_dial_socket_path`] and the console's no-create path;
    /// the override flag from the process environment.
    /// Test: `super::super::tests::service_directory_tests::the_override_flag_follows_the_variable`,
    /// `super::super::tests::service_directory_tests::a_bad_events_socket_setting_is_named`.
    pub(crate) fn live() -> Self {
        // #12972: the raw setting decides which error this is, and whether
        // its value may be quoted.
        let setting = std::env::var_os(TRUSTY_EVENTS_SOCKET_ENV);
        Self {
            events: EventsSocket::from_resolved(events_dial_socket_path(), setting.as_deref()),
            console: trusty_common::daemon_addr::daemon_socket_path_no_create(CONSOLE_SERVICE).ok(),
            overridden: override_in_effect(std::env::var(DATA_DIR_OVERRIDE_ENV).ok()),
            timeout: READ_TIMEOUT,
        }
    }
}

/// Whether `value` of [`DATA_DIR_OVERRIDE_ENV`] overrides the data directory.
///
/// What: the resolver ignores an unset or blank value; any other value
/// overrides it (an invalid one makes the path unresolvable).
/// Test: `super::super::tests::service_directory_tests::the_override_flag_follows_the_variable`.
pub(crate) fn override_in_effect(value: Option<String>) -> bool {
    value.is_some_and(|v| !v.trim().is_empty())
}

/// Send `method` with empty params to `socket` and decode its result as `T`.
///
/// Why: one read, no retry, bounded, and every failure named.
/// What: checks the socket exists and its directory is mode 0700 before the
/// dial, so those two facts are named apart from a refused connect. Then one
/// framed JSON-RPC exchange through [`send_framed_request_retrying`] with
/// [`ConnectRetry::single_attempt`]. Reads metadata only; creates nothing.
///
/// # Errors
///
/// The [`ReadFailure`] that names what went wrong.
///
/// Test: `super::super::tests::service_directory_tests::no_socket_is_its_own_state`,
/// `super::super::tests::service_directory_tests::a_refused_connect_is_its_own_state`,
/// `super::super::tests::service_directory_tests::a_hang_up_is_its_own_state`,
/// `super::super::tests::service_directory_tests::a_wide_directory_is_its_own_state`,
/// `super::super::tests::service_directory_tests::a_silent_peer_is_a_timeout`,
/// `super::super::tests::service_directory_tests::an_rpc_error_is_its_own_state_and_hides_the_message`,
/// `super::super::tests::service_directory_tests::an_undecodable_reply_is_its_own_state`.
pub(crate) async fn read_unary<T: DeserializeOwned>(
    socket: &Path,
    method: &str,
    timeout: Duration,
) -> Result<T, ReadFailure> {
    precheck(socket)?;
    let request = json!({ "jsonrpc": "2.0", "id": REQUEST_ID, "method": method, "params": {} });
    let response: RpcResponse = send_framed_request_retrying(
        socket,
        &request,
        timeout,
        MAX_FRAME_BYTES,
        ConnectRetry::single_attempt(),
    )
    .await
    .map_err(|e| classify(&e))?;
    if let Some(error) = response.error {
        return Err(ReadFailure::RpcError { code: error.code });
    }
    if response.id != json!(REQUEST_ID) {
        return Err(ReadFailure::Undecodable);
    }
    let result = response.result.ok_or(ReadFailure::Undecodable)?;
    serde_json::from_value(result).map_err(|_| ReadFailure::Undecodable)
}

/// The two pre-dial facts: a socket file exists, and its directory is 0700.
fn precheck(socket: &Path) -> Result<(), ReadFailure> {
    match std::fs::symlink_metadata(socket) {
        Ok(_) => {}
        Err(e) if e.kind() == ErrorKind::NotFound => return Err(ReadFailure::NoSocket),
        Err(_) => return Err(ReadFailure::SocketUntrusted),
    }
    let parent = socket.parent().ok_or(ReadFailure::SocketUntrusted)?;
    let meta = std::fs::symlink_metadata(parent).map_err(|_| ReadFailure::SocketUntrusted)?;
    if meta.is_dir() && meta.permissions().mode() & 0o777 != SOCKET_DIR_MODE {
        return Err(ReadFailure::DirectoryModeRefused);
    }
    Ok(())
}

/// The [`ReadFailure`] for one transport error.
fn classify(error: &UdsRpcError) -> ReadFailure {
    match error {
        UdsRpcError::Dial { source, .. } => classify_dial(source),
        UdsRpcError::ConnectRetriesExhausted { source, .. } => classify(source),
        UdsRpcError::NoResponse { .. } => ReadFailure::PeerHungUp,
        UdsRpcError::Timeout { .. } => ReadFailure::Timeout,
        UdsRpcError::Decode { .. } | UdsRpcError::FrameTooLarge { .. } => ReadFailure::Undecodable,
        _ => ReadFailure::ExchangeFailed,
    }
}

/// The [`ReadFailure`] for one dial error.
fn classify_dial(source: &UdsSecurityError) -> ReadFailure {
    match source {
        UdsSecurityError::Connect { source, .. }
        | UdsSecurityError::StatForConnect { source, .. }
            if source.kind() == ErrorKind::NotFound =>
        {
            ReadFailure::NoSocket
        }
        UdsSecurityError::Connect { source, .. }
            if source.kind() == ErrorKind::ConnectionRefused =>
        {
            ReadFailure::ConnectRefused
        }
        UdsSecurityError::UntrustedSocket { .. }
        | UdsSecurityError::SymlinkDir { .. }
        | UdsSecurityError::NotADirectory { .. }
        | UdsSecurityError::ForeignDirOwner { .. } => ReadFailure::SocketUntrusted,
        _ => ReadFailure::ExchangeFailed,
    }
}
