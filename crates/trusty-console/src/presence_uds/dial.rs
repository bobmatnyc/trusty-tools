//! The console's dial to tm's `mpm.presence.*` methods (#13963 slice 1).
//!
//! Why: the console has no Cargo edge on trusty-mpm, so the method names are
//! literals here; and it must never start tm itself, so an absent daemon is
//! a 503, never an approval.
//! What: [`Verb`], the six page verbs and their literal method names;
//! [`PresenceDial`], one framed JSON-RPC call on tm's socket; [`DialError`],
//! which keeps "could not reach" apart from "reached, then failed" and from
//! "tm refused".
//! Test: `routes_dial_the_literal_method_names`, `tm_unreachable_is_503_not_ok`,
//! `dial_error_never_reads_as_approved`.

use std::path::PathBuf;
use std::time::Duration;

use serde_json::{Value, json};
use trusty_common::uds::UdsRpcError;
use trusty_common::uds::server::{JSONRPC_VERSION, RpcResponse};

/// How long the console waits for tm's reply; every presence verb is local.
pub const CALL_TIMEOUT: Duration = Duration::from_secs(20);
/// The longest tm refusal message relayed to the page, in bytes.
pub const MAX_MESSAGE_BYTES: usize = 512;

/// One page verb.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verb {
    /// `mpm.presence.status`.
    Status,
    /// `mpm.presence.pending`.
    Pending,
    /// `mpm.presence.register.start`.
    EnrolBegin,
    /// `mpm.presence.register.finish`.
    EnrolFinish,
    /// `mpm.presence.approve`.
    Approve,
    /// `mpm.presence.verify`.
    Verify,
}

impl Verb {
    /// The tm method this verb calls; a literal, since the console does not
    /// link trusty-mpm.
    ///
    /// Test: `routes_dial_the_literal_method_names`.
    pub fn method(self) -> &'static str {
        match self {
            Self::Status => "mpm.presence.status",
            Self::Pending => "mpm.presence.pending",
            Self::EnrolBegin => "mpm.presence.register.start",
            Self::EnrolFinish => "mpm.presence.register.finish",
            Self::Approve => "mpm.presence.approve",
            Self::Verify => "mpm.presence.verify",
        }
    }
}

/// Why a call produced no result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DialError {
    /// tm's socket could not be reached: nothing serves it, or it failed
    /// the hardening check.
    Unavailable,
    /// tm was reached but the exchange did not complete.
    Transport,
    /// tm refused; `exit` is its `error.data.exit` class.
    Refused {
        /// tm's exit class: 1 refused, 2 bad params, 3 unavailable.
        exit: Option<i64>,
        /// tm's message, truncated to [`MAX_MESSAGE_BYTES`].
        message: String,
    },
}

/// Calls tm on its socket; never starts it.
///
/// What: `socket` is `None` in production, which resolves
/// `trusty_common::mpm_rpc::mpm_socket()` per call, so a tm started after
/// the console is found.
#[derive(Debug, Default)]
pub struct PresenceDial {
    socket: Option<PathBuf>,
}

impl PresenceDial {
    /// A dial for exactly `socket` (tests).
    pub fn at(socket: PathBuf) -> Self {
        Self {
            socket: Some(socket),
        }
    }

    /// Call `verb` with `params`.
    ///
    /// What: one framed request; any failure before a reply is
    /// [`DialError::Unavailable`] or [`DialError::Transport`], an error
    /// frame is [`DialError::Refused`], and a frame with neither result nor
    /// error is [`DialError::Transport`].
    ///
    /// # Errors
    ///
    /// [`DialError`].
    pub async fn call(&self, verb: Verb, params: Value) -> Result<Value, DialError> {
        let socket = self
            .socket
            .clone()
            .unwrap_or_else(trusty_common::mpm_rpc::mpm_socket);
        let request = json!({
            "jsonrpc": JSONRPC_VERSION,
            "id": 1,
            "method": verb.method(),
            "params": params,
        });
        let response: RpcResponse =
            trusty_common::uds::send_framed_request(&socket, &request, CALL_TIMEOUT)
                .await
                .map_err(classify)?;
        match (response.result, response.error) {
            (_, Some(error)) => Err(DialError::Refused {
                exit: error
                    .data
                    .as_ref()
                    .and_then(|data| data.get("exit"))
                    .and_then(Value::as_i64),
                message: truncate(error.message),
            }),
            (Some(result), None) => Ok(result),
            (None, None) => Err(DialError::Transport),
        }
    }
}

/// `message` cut to at most [`MAX_MESSAGE_BYTES`], on a char boundary.
fn truncate(mut message: String) -> String {
    if message.len() > MAX_MESSAGE_BYTES {
        let mut end = MAX_MESSAGE_BYTES;
        while !message.is_char_boundary(end) {
            end -= 1;
        }
        message.truncate(end);
    }
    message
}

fn classify(error: UdsRpcError) -> DialError {
    match error {
        UdsRpcError::Dial { .. } | UdsRpcError::ConnectRetriesExhausted { .. } => {
            DialError::Unavailable
        }
        _ => DialError::Transport,
    }
}
