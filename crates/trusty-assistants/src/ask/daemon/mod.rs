//! The per-instance ask daemon and its client (#11650, slice 3b).
//!
//! Why: `ta ask <instance> <question>` must answer through one long-lived
//! process per instance, so the turn log has one writer and concurrent asks
//! queue instead of racing. The owner's constraints: one on-demand daemon per
//! instance at `<trusty-agents data dir>/trusty-agents-<id>.sock`, a singleton
//! hardened bind (0600 socket, peer-uid check), idle exit with no timers, no
//! polling and no network listener, and the #11550 `agents.health` socket
//! served beside it.
//! What:
//! - this file — paths, the wire protocol ([`AskRequest`], [`AskReply`]) and
//!   [`AskDaemonError`];
//! - `server` — [`bind`] and [`BoundDaemon::serve`]: the accept loop, the
//!   peer check, one ask at a time, cancel on client hang-up, idle exit;
//! - `client` — [`ask_instance`]: start the daemon on demand, then ask;
//! - `run` — [`run_daemon`], the `ta ask-daemon` body;
//! - `status` — [`query_status`]: the build a running daemon reports (#13064);
//! - `turn_timing` — the one `ask turn timing:` line per ask (#13441);
//! - `activity` — the opt-in model and tool step lines of a turn (#14098);
//! - `log_rotation` — the daemon rotates its own stderr log (#12745).
//!
//! Wire protocol: one connection carries one ask. The client writes one
//! newline-terminated [`AskRequest`] and keeps its write half OPEN; the daemon
//! writes one newline-terminated [`AskReply`]. EOF on the daemon's read side
//! therefore means the client is gone, and the daemon drops that ask with any
//! model call in flight; no answer is logged for it (#12453). #14098: a
//! request with `progress: true` gets zero or more `{"activity": ...}` lines
//! before its reply line; any other request gets the reply line alone.
//!
//! Idle exit: the daemon exits when no connection is open, no ask is in
//! flight, and its spawner has released it (closed the daemon's stdin). Every
//! wake-up is an event — an accept, a connection ending, stdin EOF, a signal.
//! Test: `tests` (in-process) and `tests/ask_daemon.rs` (the built binary).

pub mod activity;
mod backlog;
mod client;
mod log_rotation;
mod run;
mod server;
mod status;
mod turn_timing;

#[cfg(test)]
mod tests;

use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;
use trusty_common::uds::UdsSecurityError;

use crate::ask::attachments_input::AttachmentName;
use crate::ask::spoken::TurnInput;
use crate::ask::{AskKind, AskOrigin, ClientSurface, FilesSession, ReplyDraft, ThreadRef};
use crate::assistants::{AssistantError, AssistantHome, AssistantInstanceId};

pub use client::{
    DaemonLauncher, START_BUDGET, ask_at, ask_instance, post_to_thread, stop_running_daemon,
};
pub(crate) use run::log_filter;
pub use run::{DaemonExit, DaemonExitCode, EXIT_SIGNALLED, run_daemon};
pub use server::{Bound, BoundDaemon, EngineFactory, ServeExit, ServeOptions, ServeSummary, bind};
pub use status::{
    DaemonStatus, FEATURES, SPOKEN_TURN_FEATURE, STATUS_OP, STATUS_PROTOCOL_VERSION, StatusReply,
    TURN_INPUT_FEATURE, query_status,
};

/// The version a request carrying `kind` is sent at.
///
/// Why: #12453 — version 2 adds [`AskRequest::kind`]. A daemon built before
/// it accepts only version 1 and drops unknown fields, so a brief sent at
/// version 1 would run on the everyday model without a word. A request with a
/// kind is therefore sent at version 2: an old daemon refuses it, and the
/// client reports [`AskDaemonError::ProtocolMismatch`].
/// Test: `tests::a_brief_is_refused_by_a_version_1_daemon`.
pub const PROTOCOL_VERSION: u32 = 2;

/// The version a request carrying [`AskRequest::thread`] is sent at
/// (#12453 M23).
///
/// Why: a daemon of an older build accepts at most version 2 and drops
/// unknown fields, so it would answer a thread request as a plain ask and log
/// it to ask-turns.jsonl. At version 3 it refuses instead.
/// Test: `tests::a_thread_request_goes_at_version_3_and_writes_only_its_thread`.
pub const THREAD_PROTOCOL_VERSION: u32 = 3;

/// The version a request carrying [`AskRequest::files_session`] is sent at
/// (#12832 Dc4).
///
/// Why: a daemon of an older build accepts at most version 3 and drops
/// unknown fields, so it would save the turn's files into `ta-ask:<id>`, not
/// the UI thread's store. At version 4 it refuses instead.
/// Test: `tests::a_files_session_request_saves_into_that_store_and_returns_its_files`.
pub const FILES_PROTOCOL_VERSION: u32 = 4;

/// The newest wire protocol version this build speaks: a request carrying
/// [`AskRequest::owner_channel`] is sent at it (#12975).
///
/// Why: a daemon of an older build accepts at most version 4 and drops
/// unknown fields, so it would answer the console's verified owner as a
/// plain `chat` ask while the console's reply says the owner asked. At
/// version 5 it refuses instead; a flag sent below 5 is read as no flag.
/// Test: `tests::origin_tests::chat_owner_request_at_protocol_5_is_accepted`,
/// `tests::origin_tests::the_owner_flag_below_protocol_5_stays_chat_and_read_only`.
pub const OWNER_PROTOCOL_VERSION: u32 = 5;

/// The version a request carrying [`AskRequest::attachments`] is sent at
/// (#14330). Version 6 is the status request ([`STATUS_PROTOCOL_VERSION`]).
///
/// Why: a daemon of an older build drops unknown fields, so it would answer
/// the question and say nothing of the files. At version 7 it refuses.
/// Test: `tests::attachments_tests::files_need_their_protocol_a_session_and_a_plain_ask`.
pub const ATTACHMENTS_PROTOCOL_VERSION: u32 = 7;

/// The version a routine check's turn is sent at (#12800). Version 6 is the
/// status request ([`STATUS_PROTOCOL_VERSION`]), 7 is attachments (#14330).
///
/// Why: a daemon of an older build reads the origin `check` as unknown and
/// would run the turn with its read-only tools, a web search among them. At
/// this version it refuses instead, and the check fails and is tried again.
/// Test: `tests::origin_tests::a_check_turn_is_refused_by_an_older_daemon`.
pub const CHECK_PROTOCOL_VERSION: u32 = 8;

/// The version a request carrying [`AskRequest::spoken`] is sent at (#14811).
///
/// Why: a daemon of an older build drops unknown fields, so it would run a
/// spoken "yes" on the owner's channel and grant a pending action. At this
/// version it refuses instead, and the turn fails with nothing granted. The
/// flag itself is honoured at every version, because it only removes rights.
/// Test: `tests::origin_tests::a_spoken_request_at_protocol_9_is_accepted`.
pub const SPOKEN_PROTOCOL_VERSION: u32 = 9;

/// The oldest version this daemon accepts. A request without a kind is sent
/// at this version, so a running daemon of an older build still answers it.
/// Test: `tests::a_request_without_a_usage_log_is_unchanged_on_the_wire`.
pub const MIN_PROTOCOL_VERSION: u32 = 1;

/// The version a request carrying `kind` is sent at.
/// Test: `tests::a_brief_is_refused_by_a_version_1_daemon`.
pub fn request_protocol(kind: Option<AskKind>) -> u32 {
    if kind.is_some() {
        PROTOCOL_VERSION
    } else {
        MIN_PROTOCOL_VERSION
    }
}

/// The `ta` verb that runs one instance's daemon.
pub const DAEMON_VERB: &str = "ask-daemon";

/// The line a daemon prints on stdout once its socket is bound.
pub const READY_LINE: &str = "ready";

/// The line a daemon prints when another daemon already serves the socket.
pub const BUSY_LINE: &str = "busy";

/// Largest request or reply line, in bytes.
pub const MAX_LINE_BYTES: u64 = 1024 * 1024;

/// One question for the daemon.
/// Test: `tests::an_ask_round_trips_and_the_daemon_exits_idle`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskRequest {
    /// The sender's version: [`request_protocol`] of `kind`.
    pub protocol: u32,
    /// The question, as typed.
    pub question: String,
    /// Where to log this ask's per-request usage (#12518): the client's
    /// `TA_ASK_USAGE_LOG`, absolute. Sent per ask, never read from the
    /// daemon's own environment, so a running daemon of this build or later
    /// honours it and a daemon started with the variable does not log other
    /// asks. A running daemon from an older build drops the field silently.
    /// Omitted from the wire when `None`, so the request is unchanged.
    /// Test: `tests::a_usage_log_in_the_request_reaches_the_daemons_engine`,
    /// `tests::a_request_without_a_usage_log_is_unchanged_on_the_wire`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_log: Option<PathBuf>,
    /// What the ask is for (#12453); absent means [`AskKind::Ask`] and is
    /// omitted from the wire. Needs protocol 2 ([`PROTOCOL_VERSION`]).
    /// Test: `tests::a_brief_in_the_request_runs_on_the_brief_model`,
    /// `tests::an_old_format_request_still_parses`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<AskKind>,
    /// #12453 M23: the origin-labelled thread to answer in; absent is a plain
    /// ask on ask-turns.jsonl, and is omitted from the wire. Needs protocol 3
    /// ([`THREAD_PROTOCOL_VERSION`]).
    /// Test: `tests::a_thread_request_goes_at_version_3_and_writes_only_its_thread`,
    /// `tests::a_request_without_a_thread_behaves_as_before`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread: Option<ThreadRef>,
    /// #12832 Dc4: the UI thread whose file store this ask's `save_markdown`
    /// writes to, `thr_` and 16 hex digits ([`FilesSession`]); any other
    /// value fails the parse, so the request is refused, never saved into the
    /// default store. Absent is omitted from the wire. Needs protocol 4
    /// ([`FILES_PROTOCOL_VERSION`]).
    /// Test: `tests::a_files_session_request_saves_into_that_store_and_returns_its_files`,
    /// `tests::an_invalid_files_session_is_refused_and_saves_nothing`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files_session: Option<FilesSession>,
    /// #12453: the window-thread key of a plain ask; absent is the
    /// instance's one plain-ask thread, and is omitted from the wire. Any
    /// protocol version carries it; an older daemon ignores it.
    /// Test: `tests::a_thread_key_in_the_request_reaches_the_engine`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_key: Option<String>,
    /// #12453: the entry point that sent the ask. Only [`AskOrigin::Cli`] is
    /// an owner channel; absent (an older client), `chat` (a non-owner
    /// console ask, #13140) and any value this build does not know are not,
    /// so their turns can neither propose nor grant a write action. #12975:
    /// absent stays `None`, never `unknown`, and gets the read-only tool set.
    /// Any protocol version carries it; an older daemon ignores it, and one
    /// built before #13140 reads `chat` as unknown.
    /// Test: `tests::origin_tests::a_yes_with_no_origin_or_an_unknown_origin_never_grants`,
    /// `tests::origin_tests::the_origin_travels_on_the_wire_and_an_unknown_one_still_parses`,
    /// `tests::origin_tests::an_older_build_reads_a_chat_origin_as_unknown`.
    /// #12975: read through `owner_turns::wire_origin`, so `chat_owner` on
    /// the wire is `unknown`; only [`AskRequest::channel_origin`] makes it.
    #[serde(
        default,
        deserialize_with = "crate::ask::owner_turns::wire_origin",
        skip_serializing_if = "Option::is_none"
    )]
    pub origin: Option<AskOrigin>,
    /// #12975: set by trusty-console, never by its client, on the verified
    /// owner's `chat` ask. Read only by [`AskRequest::channel_origin`]: with
    /// `origin: chat` at [`OWNER_PROTOCOL_VERSION`] or later the turn runs
    /// as [`AskOrigin::ChatOwner`]; with any other origin, a lower version or
    /// `false` it changes nothing. Absent is omitted from the wire.
    /// Test: `tests::origin_tests::chat_owner_request_at_protocol_5_is_accepted`,
    /// `tests::origin_tests::the_owner_flag_on_any_other_origin_is_ignored`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_channel: Option<bool>,
    /// #12945: the UI family the client reports; display only, printed by
    /// `about_me` and read by no gate. Absent is omitted from the wire; a
    /// value this build does not know parses as [`ClientSurface::Unknown`].
    /// Test: `tests::a_request_without_a_client_surface_parses_and_an_unknown_one_is_unknown`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_surface: Option<ClientSurface>,
    /// #14098: `Some(true)` asks for the turn's model and tool step lines
    /// ([`activity::ActivityLine`]) before the reply line. Absent or `false`
    /// gets the reply line alone, as before, and is omitted from the wire.
    /// Any protocol version carries it; an older daemon ignores it and sends
    /// the reply line alone.
    /// Test: `tests::activity_tests::a_progress_turn_writes_model_and_tool_events_in_order`,
    /// `tests::activity_tests::a_turn_without_progress_writes_only_its_reply_line`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<bool>,
    /// Reply digests and helpfulness only. Never an owner decision.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reply_feedback: Vec<(String, bool)>,
    /// #14330: the files of this message, as base names in the uploads
    /// directory of `files_session` ([`AttachmentName`]); any other spelling
    /// fails the parse. Empty is omitted from the wire, so a request without
    /// files keeps its bytes. Needs [`ATTACHMENTS_PROTOCOL_VERSION`].
    /// Test: `tests::attachments_tests::a_request_without_files_keeps_its_bytes`,
    /// `tests::attachments_tests::files_need_their_protocol_a_session_and_a_plain_ask`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<AttachmentName>,
    /// #14811: `Some(true)` marks a turn the owner spoke, not typed. Read by
    /// [`AskRequest::channel_origin`] at every protocol: a spoken turn runs as
    /// [`AskOrigin::Chat`], so it never approves, confirms or answers a
    /// pending action. Sent at [`SPOKEN_PROTOCOL_VERSION`]. A value that is
    /// not a JSON boolean fails the parse (`bad_request`). Absent is omitted
    /// from the wire, so a typed request keeps its bytes.
    /// Test: `tests::origin_tests::a_spoken_turn_runs_as_chat_at_every_protocol_and_origin`,
    /// `tests::origin_tests::a_non_boolean_spoken_is_a_bad_request`.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub spoken: Option<bool>,
    /// #14811: how the owner gave the turn, `"typed"` or `"spoken"`
    /// ([`TurnInput`]); read through [`AskRequest::turn_input`]. Only a typed
    /// mark at [`SPOKEN_PROTOCOL_VERSION`] or later lets an owner chat yes
    /// grant with no Touch ID; no mark falls back to Touch ID. Any other
    /// value, `null` included, fails the parse (`bad_request`). Absent is
    /// omitted from the wire.
    /// Test: `tests::origin_tests::a_malformed_input_mark_is_a_bad_request`,
    /// `tests::origin_tests::the_input_mark_reads_typed_only_when_explicit`.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub input: Option<TurnInput>,
}

/// A field that, when present, must parse as `T`; `null` is refused too.
/// Test: `tests::origin_tests::a_non_boolean_spoken_is_a_bad_request`,
/// `tests::origin_tests::a_malformed_input_mark_is_a_bad_request`.
fn present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

impl AskRequest {
    /// The origin this ask's turn runs as (#12975).
    ///
    /// Why: the console's verified owner asks as `chat` plus the owner flag;
    /// only that pair, at the owner protocol, may become an owner channel.
    /// What: [`AskOrigin::ChatOwner`] when `origin` is [`AskOrigin::Chat`],
    /// `owner_channel` is `Some(true)` and `protocol` is at least
    /// [`OWNER_PROTOCOL_VERSION`]; otherwise `origin` unchanged, so the flag
    /// on any other origin, below protocol 5, or `false` does nothing.
    /// #14459: a [`AskKind::ShortcutResult`] ask is [`AskOrigin::Chat`] for
    /// every origin and flag, so it reads only and is no owner turn.
    /// #14811: so is a spoken ask, at every protocol.
    /// Test: `tests::origin_tests::chat_owner_request_at_protocol_5_is_accepted`,
    /// `tests::origin_tests::the_owner_flag_on_any_other_origin_is_ignored`,
    /// `tests::origin_tests::the_owner_flag_below_protocol_5_stays_chat_and_read_only`,
    /// `tests::origin_tests::a_spoken_turn_runs_as_chat_at_every_protocol_and_origin`.
    pub fn channel_origin(&self) -> Option<AskOrigin> {
        // #14459: the question carries a shortcut's output.
        // #14811: speech never approves; the flag only removes rights.
        let spoken = self.turn_input() == Some(TurnInput::Spoken);
        if self.kind == Some(AskKind::ShortcutResult) || spoken {
            return Some(AskOrigin::Chat);
        }
        let owner = self.owner_channel == Some(true) && self.protocol >= OWNER_PROTOCOL_VERSION;
        match self.origin {
            Some(AskOrigin::Chat) if owner => Some(AskOrigin::ChatOwner),
            origin => origin,
        }
    }

    /// How the owner gave this turn, failing closed (#14811).
    ///
    /// What: [`TurnInput::Spoken`] when `spoken` is `Some(true)` or `input`
    /// says spoken, at every protocol (it only removes rights);
    /// [`TurnInput::Typed`] only when `input` says typed, nothing says
    /// spoken, and `protocol` is at least [`SPOKEN_PROTOCOL_VERSION`];
    /// otherwise `None`, no mark, which never grants a chat yes without
    /// Touch ID.
    /// Test: `tests::origin_tests::the_input_mark_reads_typed_only_when_explicit`.
    pub fn turn_input(&self) -> Option<TurnInput> {
        if self.spoken == Some(true) || self.input == Some(TurnInput::Spoken) {
            return Some(TurnInput::Spoken);
        }
        let typed = self.input == Some(TurnInput::Typed);
        (typed && self.protocol >= SPOKEN_PROTOCOL_VERSION).then_some(TurnInput::Typed)
    }

    /// Refuse files on a request that cannot carry them (#14330).
    ///
    /// Why: a request that names files must never be answered without them.
    /// What: with files, the protocol must be
    /// [`ATTACHMENTS_PROTOCOL_VERSION`] or #14811 [`SPOKEN_PROTOCOL_VERSION`]
    /// (the console sends the highest floor of a spoken ask with files),
    /// `files_session` must name the conversation, and the ask must be a
    /// plain one (no thread, no kind).
    /// Test: `tests::attachments_tests::files_need_their_protocol_a_session_and_a_plain_ask`,
    /// `tests::attachments_tests::spoken_files_are_accepted_at_protocol_9_and_still_refused_at_8`.
    fn check_attachments(&self) -> Result<(), String> {
        let plain = self.thread.is_none() && self.kind.unwrap_or_default() == AskKind::Ask;
        // #14811: a spoken ask with files arrives at 9.
        let carries = [ATTACHMENTS_PROTOCOL_VERSION, SPOKEN_PROTOCOL_VERSION];
        if self.attachments.is_empty()
            || (carries.contains(&self.protocol) && self.files_session.is_some() && plain)
        {
            return Ok(());
        }
        Err(format!(
            "attachments need protocol {ATTACHMENTS_PROTOCOL_VERSION} or \
             {SPOKEN_PROTOCOL_VERSION}, a files_session and a plain ask"
        ))
    }
}

/// The daemon's one reply on a connection.
/// Test: `tests::an_ask_round_trips_and_the_daemon_exits_idle`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskReply {
    /// The request's version, echoed; [`FILES_PROTOCOL_VERSION`] on a refusal.
    pub protocol: u32,
    /// The daemon's process id, so a client can tell daemons apart.
    pub daemon_pid: u32,
    /// The answer or the failure.
    #[serde(flatten)]
    pub outcome: ReplyOutcome,
    /// #12832 Dc4: the names of the files this ask saved, in its store, in
    /// call order. Empty is omitted from the wire, so a reply without files
    /// keeps its bytes.
    /// Test: `tests::a_files_session_request_saves_into_that_store_and_returns_its_files`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    /// #13525: the answer's suggested reply drafts, each with its source and
    /// filter A's flags ([`crate::ask::reply_drafts::for_answer`]). Display
    /// data only: nothing records a draft. Empty is omitted from the wire,
    /// so a reply without a draft keeps its bytes; a client reads absent as
    /// none, and an older client ignores the field.
    /// Test: `tests::a_reply_with_a_draft_carries_its_flagged_drafts_on_the_wire`,
    /// `crate::ask::tests::reply_drafts_tests::the_reply_json_omits_drafts_when_none_and_carries_the_contract_shape`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub drafts: Vec<ReplyDraft>,
}

/// What one ask produced.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum ReplyOutcome {
    /// The model's answer; the turn is in the log.
    Answer { answer: String },
    /// No answer; the turn log is unchanged.
    Error {
        kind: ReplyErrorKind,
        message: String,
    },
}

/// Why a reply carries no answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplyErrorKind {
    /// The request named a protocol version this daemon does not speak.
    ProtocolMismatch,
    /// The request was not a valid [`AskRequest`].
    BadRequest,
    /// #14330: an attached file was refused; the message is safe to show.
    /// Sent only for a request with files, at version 7.
    Attachment,
    /// The ask itself failed ([`crate::ask::AskError`]).
    Ask,
}

/// A failure to run, reach or use an instance's ask daemon.
///
/// Why: item 6 of the 3b acceptance list — every failure names what to fix
/// (the instance id, the socket or the daemon's log). None is turned into an
/// answer, and a bind failure never falls back to an unhardened socket.
#[derive(Debug, Error)]
pub enum AskDaemonError {
    /// The instance id is not a valid name.
    #[error("invalid assistant instance id: {0}")]
    InvalidInstance(#[source] AssistantError),

    /// No home directory exists for the instance.
    // #11742: the message names the instances that do exist.
    #[error(
        "unknown assistant instance `{id}`: no home at {}; {}",
        home.display(),
        available_hint(available)
    )]
    UnknownInstance {
        id: String,
        home: PathBuf,
        /// The instance homes beside `home` ([`crate::assistants::list_instances`]).
        available: Vec<AssistantInstanceId>,
    },

    /// #12453: the instance is stopped; no daemon is started or asked.
    #[error("{0}")]
    Stopped(String),

    /// #14124: the instance is reached only through the Architect relay; no
    /// daemon is started or asked.
    #[error("{}", crate::assistants::instance::RELAY_ONLY_REFUSAL)]
    RelayOnly,

    /// The trusty-agents data directory could not be resolved.
    #[error("cannot resolve the trusty-agents data directory: {0}")]
    DataDir(String),

    /// #14745: the instance's engine cannot be built (an undefined declared
    /// AWS profile, an agent config that does not load); nothing is bound.
    #[error("the ask engine for `{id}` cannot start, so nothing is served: {reason}")]
    EngineStart { id: String, reason: String },

    /// The daemon could not bind its socket. Never retried unhardened.
    #[error("cannot bind the ask socket {}: {source}", socket.display())]
    Bind {
        socket: PathBuf,
        #[source]
        source: UdsSecurityError,
    },

    /// The daemon process could not be spawned.
    #[error("cannot start the ask daemon `{}`: {source}", program.display())]
    Spawn {
        program: PathBuf,
        #[source]
        source: std::io::Error,
    },

    /// The daemon exited before it was ready.
    #[error(
        "the ask daemon for `{id}` failed to start ({detail}); its log is {}",
        log.display()
    )]
    StartFailed {
        id: String,
        log: PathBuf,
        detail: String,
    },

    /// The daemon did not report ready within the start budget.
    #[error(
        "the ask daemon for `{id}` was not ready within {secs}s and was stopped; its log is {}",
        log.display()
    )]
    StartTimeout { id: String, log: PathBuf, secs: u64 },

    /// Starting raced with other clients more often than allowed.
    #[error(
        "no ask daemon for `{id}` was reachable after {attempts} starts; its log is {}",
        log.display()
    )]
    Unreachable {
        id: String,
        log: PathBuf,
        attempts: u32,
    },

    /// The socket exists but failed the ownership or mode check, or the
    /// connect failed for a reason other than "nobody is serving".
    #[error("cannot connect to the ask daemon: {0}")]
    Connect(#[source] UdsSecurityError),

    /// The two ends speak different protocol versions.
    #[error(
        "protocol version mismatch: this client speaks {ours}, the daemon speaks {theirs}; \
         stop the old daemon (it exits when idle) and retry"
    )]
    ProtocolMismatch { ours: u32, theirs: u32 },

    /// The daemon closed the connection without a reply.
    #[error("the ask daemon closed the connection without an answer")]
    Disconnected,

    /// The reply was not a valid [`AskReply`].
    #[error("the ask daemon sent an unreadable reply: {0}")]
    BadReply(String),

    /// The daemon refused the request as malformed.
    #[error("the ask daemon refused the request: {0}")]
    BadRequest(String),

    /// The ask ran and failed; the turn log is unchanged.
    #[error("{0}")]
    Ask(String),

    /// An I/O failure on the socket, the log or a pipe.
    #[error("{what}: {source}")]
    Io {
        what: &'static str,
        #[source]
        source: std::io::Error,
    },
}

/// The clause of [`AskDaemonError::UnknownInstance`] naming the instances.
/// Test: `tests::an_unknown_instance_is_named_with_its_path`.
fn available_hint(available: &[AssistantInstanceId]) -> String {
    if available.is_empty() {
        return format!(
            "no instances exist yet; an instance is a directory holding {}",
            crate::assistants::INSTRUCTIONS_FILE
        );
    }
    let names: Vec<&str> = available.iter().map(AssistantInstanceId::as_str).collect();
    format!("available instances: {}", names.join(", "))
}

impl AskDaemonError {
    /// An [`AskDaemonError::Io`] naming what was being done.
    pub(crate) fn io(what: &'static str) -> impl FnOnce(std::io::Error) -> Self {
        move |source| Self::Io { what, source }
    }
}

/// The trusty-agents data directory, created if absent.
/// Test: `tests/ask_daemon.rs` resolves it through `TRUSTY_DATA_DIR_OVERRIDE`.
pub fn data_dir() -> Result<PathBuf, AskDaemonError> {
    trusty_common::resolve_data_dir(trusty_agents_common::health::AGENTS_APP_NAME)
        .map_err(|e| AskDaemonError::DataDir(format!("{e:#}")))
}

/// `<data_dir>/trusty-agents-<id>.sock`, the owner's spelling.
/// Test: `tests::paths_follow_the_owners_spelling`.
pub fn instance_socket_in(data_dir: &Path, id: &AssistantInstanceId) -> PathBuf {
    data_dir.join(format!("trusty-agents-{id}.sock"))
}

/// `<data_dir>/trusty-agents-<id>.log`, where a spawned daemon's stderr goes.
/// Test: `tests::paths_follow_the_owners_spelling`.
pub fn instance_log_in(data_dir: &Path, id: &AssistantInstanceId) -> PathBuf {
    data_dir.join(format!("trusty-agents-{id}.log"))
}

/// The home of `raw_id` under `root`, which must exist.
///
/// Why: an unknown id is refused before any daemon starts, naming the path
/// that was looked for.
/// What: `root` `None` means [`crate::assistants::assistants_root`].
/// Test: `tests::an_unknown_instance_is_named_with_its_path`.
pub fn resolve_home(root: Option<&Path>, raw_id: &str) -> Result<AssistantHome, AskDaemonError> {
    let home = match root {
        Some(root) => AssistantInstanceId::new(raw_id)
            .map(|id| AssistantHome::under(root, id))
            .map_err(AskDaemonError::InvalidInstance)?,
        None => AssistantHome::for_instance(raw_id).map_err(AskDaemonError::InvalidInstance)?,
    };
    if !home.path().is_dir() {
        // #11742: list the root's real instances; a failed read lists none.
        let available = home
            .path()
            .parent()
            .and_then(|root| crate::assistants::list_instances(root).ok())
            .unwrap_or_default();
        return Err(AskDaemonError::UnknownInstance {
            id: home.id().to_string(),
            home: home.path().to_path_buf(),
            available,
        });
    }
    Ok(home)
}

/// A socket path this process bound, remembered by inode.
///
/// Why: requirement 5 — the daemon removes its own socket on exit, and only
/// its own: a successor may have bound the same path after this process
/// stopped answering it.
/// What: records `(dev, ino)` after the bind; [`Self::remove`] unlinks the
/// path only while it still names that inode.
/// Test: `tests::an_ask_round_trips_and_the_daemon_exits_idle`,
/// `tests::the_health_socket_is_served_and_removed`.
#[derive(Debug)]
pub(crate) struct OwnedSocketPath {
    path: PathBuf,
    dev: u64,
    ino: u64,
}

impl OwnedSocketPath {
    /// Record the inode now at `path`.
    pub(crate) fn capture(path: &Path) -> std::io::Result<Self> {
        let meta = std::fs::symlink_metadata(path)?;
        Ok(Self {
            path: path.to_path_buf(),
            dev: meta.dev(),
            ino: meta.ino(),
        })
    }

    /// The recorded path.
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Unlink the path if it still names the recorded inode.
    pub(crate) fn remove(&self) {
        match std::fs::symlink_metadata(&self.path) {
            Ok(meta) if meta.dev() == self.dev && meta.ino() == self.ino => {
                if let Err(e) = std::fs::remove_file(&self.path) {
                    tracing::warn!(socket = %self.path.display(), error = %e, "socket not removed");
                }
            }
            Ok(_) => tracing::info!(
                socket = %self.path.display(),
                "socket path now names another socket; left in place",
            ),
            Err(_) => {}
        }
    }
}
