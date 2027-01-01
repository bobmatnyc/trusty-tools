//! trusty-console's read side of trusty-assistants (#11747, epic #11746).
//!
//! Why: the Trusty Assistants web console lists instances and shows their turn
//! history. trusty-assistants (`ta`) owns both facts on disk, and its per-instance
//! ask daemon owns the answer path. The console has no Cargo edge on
//! trusty-assistants (ruling Df0), so every rule it needs is mirrored here and
//! pinned to its source by the contract tests in `tests.rs`.
//!
//! What:
//! - the assistants root and the instance rule `ta list` applies
//!   ([`assistants_root`], [`list_instances`], [`InstanceId`]);
//! - the ask daemon's wire structs and socket path ([`AskRequest`],
//!   [`AskReply`], [`PROTOCOL_VERSION`], [`FilesSession`], [`socket_path_in`]);
//! - `ask` and `ask_route`, the #11748 ask client and
//!   `POST /api/console/assistants/{id}/ask`, with the guards on every route;
//!   `ask_progress`, its opt-in live step stream (#14098);
//! - `turns`, the tolerant tail read of `<home>/stores/ask-turns.jsonl`;
//! - `scheduled`, the finished plan turns in `<home>/stores/threads/` (#13112);
//! - `handoffs`, the tolerant fold of `<home>/stores/handoffs.jsonl` (#12453);
//! - `plans` and `plans_cli`, the plan routes that run `ta plan` (#12865);
//! - `config_routes`, the project, index, skill, sign-in and profile routes
//!   that run `ta settings` (#14063);
//! - `project_routes`, the owner-made project list routes that run
//!   `ta settings projects` (#14069);
//! - `memory_routes`, the memory browser that runs `ta settings memory`
//!   (#14068);
//! - `contacts_routes`, the contacts of this Mac, handed to `ta okg
//!   import-contacts` (#14462);
//! - `routes`, the two `GET /api/console/assistants…` handlers;
//! - `status_route`, one daemon's status and features (#14811).
//!
//! Test: `tests.rs` (rules and contract) and `tests/assistants_routes.rs`
//! (the routes through the real router).

pub mod ask;
// #14330: the ask route's body checks, split out for the SLOC cap.
mod ask_body;
// #14098: the opt-in live step stream of the ask route.
pub mod ask_progress;
pub mod ask_route;
// #12800: the routine checks and their failures, from the plan store.
pub(crate) mod check_runs;
// #14492: the Architect's answers, as turns of the chat they belong to.
pub mod architect_answers;
// #14063: the configuration routes the native app calls, run through `ta settings`.
pub mod config_routes;
// #14462: the routes of the "Sync contacts" button, run through `ta okg`.
mod contacts_routes;
// #12453: `GET /api/console/assistants/{id}/handoffs`.
pub mod handoffs;
// #14068: the memory browser routes, mounted by `config_routes::router`.
pub mod memory_routes;
// #14392: the read routes over one assistant's knowledge tree, run through `ta okg`.
pub mod okg_routes;
// #13070: the owner login and owner token file, from config.yaml.
pub mod owner_config;
// #12453: which asks the console forwards as the owner's.
pub mod owner_origin;
// #12865: the plan routes, run through `ta plan`.
pub mod plans;
pub mod plans_cli;
// #14069: the owner-made project routes, mounted by `config_routes::router`.
pub mod project_routes;
pub mod routes;
// #13112: finished `ta plan` runs, read from their thread files.
pub mod scheduled;
// #14811: `GET /api/console/assistants/{id}/status`, the daemon's features.
pub mod status_route;
// #13414: the startup report on the ask-socket directory.
pub(crate) mod socket_dir_report;
pub mod turns;
// #13133, #14320: the same-origin guard and the owner guards.
pub(crate) mod write_guard;

#[cfg(all(test, unix))]
mod ask_progress_tests;
#[cfg(test)]
mod ask_tests;
// #14320: the owner rule on every configuration and history route.
#[cfg(all(test, unix))]
mod config_access_tests;
// #14462: who reaches the contacts routes, and what `ta` is given.
#[cfg(all(test, unix))]
mod contacts_routes_tests;
#[cfg(all(test, unix))]
mod gate_tests;
// #14392: what the okg read routes leave in the log.
#[cfg(all(test, unix))]
mod okg_log_tests;
#[cfg(all(test, unix))]
mod owner_origin_tests;
#[cfg(all(test, unix))]
mod owner_token_tests;
#[cfg(all(test, unix))]
mod plan_writer_tests;
#[cfg(all(test, unix))]
mod plans_tests;
// #13414: the startup report on the ask-socket directory.
#[cfg(test)]
mod socket_dir_report_tests;
#[cfg(test)]
mod tests;

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

// ─── mirrored from trusty-assistants ─────────────────────────────────────────
//
// Literals, not imports (ruling Df0). `tests::the_mirrored_constants_match_the_source`
// reads each declaration back out of trusty-assistants and fails when one moves.

/// The newest ask wire protocol version. Mirrors
/// `crates/trusty-assistants/src/ask/daemon/mod.rs` `PROTOCOL_VERSION`.
/// Test: `tests::the_mirrored_constants_match_the_source`.
pub const PROTOCOL_VERSION: u32 = 2;

/// The oldest version a daemon accepts, and the one a request without a kind
/// is sent at (`ask/daemon/mod.rs` `MIN_PROTOCOL_VERSION`, #12453).
/// Test: `tests::the_mirrored_constants_match_the_source`.
pub const MIN_PROTOCOL_VERSION: u32 = 1;

/// The version a request carrying `kind` is sent at
/// (`ask/daemon/mod.rs` `request_protocol`). An ask without a kind goes at
/// [`MIN_PROTOCOL_VERSION`] and any daemon build answers it; #13525: one
/// with `digest` goes at [`PROTOCOL_VERSION`] or above.
/// Test: `tests::the_mirrored_constants_match_the_source`,
/// `tests::the_wire_shapes_are_pinned`.
pub fn request_protocol(kind: Option<AskKind>) -> u32 {
    if kind.is_some() {
        PROTOCOL_VERSION
    } else {
        MIN_PROTOCOL_VERSION
    }
}

/// The version a request carrying `files_session` is sent at
/// (`ask/daemon/mod.rs` `FILES_PROTOCOL_VERSION`, #12832 Dc4). An older
/// daemon refuses it instead of saving into its default store.
/// Test: `tests::the_mirrored_constants_match_the_source`.
pub const FILES_PROTOCOL_VERSION: u32 = 4;

/// The version the verified owner's ask is sent at, with `owner_channel`
/// (`ask/daemon/mod.rs` `OWNER_PROTOCOL_VERSION`, #12975). A daemon without
/// the flag refuses it instead of answering the owner as plain `chat`.
/// Test: `tests::the_mirrored_constants_match_the_source`,
/// `ask_tests::an_owner_request_is_sent_at_protocol_5`.
pub const OWNER_PROTOCOL_VERSION: u32 = 5;

/// The version a request naming files is sent at
/// (`ask/daemon/mod.rs` `ATTACHMENTS_PROTOCOL_VERSION`, #14330). A daemon
/// without them refuses it instead of answering as if there were no files.
/// Test: `tests::the_attachment_contract_matches_the_source`.
pub const ATTACHMENTS_PROTOCOL_VERSION: u32 = 7;

/// [`ATTACHMENTS_PROTOCOL_VERSION`] with files, else no floor.
/// Test: `ask_forwards_attachments_at_protocol_7` (`tests/assistants_ask.rs`).
pub fn attachments_protocol(attachments: &[String]) -> u32 {
    if attachments.is_empty() {
        MIN_PROTOCOL_VERSION
    } else {
        ATTACHMENTS_PROTOCOL_VERSION
    }
}

/// The version a spoken request is sent at
/// (`ask/daemon/mod.rs` `SPOKEN_PROTOCOL_VERSION`, #14811). A daemon that
/// would drop `spoken` and run the turn as the owner's refuses it instead.
/// Test: `tests::the_mirrored_constants_match_the_source`.
pub const SPOKEN_PROTOCOL_VERSION: u32 = 9;

/// [`SPOKEN_PROTOCOL_VERSION`] for a marked ask, typed or spoken, else no
/// floor (#14811). A daemon older than 9 would drop the mark, so it refuses.
/// Test: `ask_forwards_spoken_at_protocol_9`,
/// `ask_forwards_the_input_mark_at_protocol_9` (`tests/assistants_ask.rs`).
pub fn spoken_protocol(marked: bool) -> u32 {
    if marked {
        SPOKEN_PROTOCOL_VERSION
    } else {
        MIN_PROTOCOL_VERSION
    }
}

/// The version the console sends a request at: [`FILES_PROTOCOL_VERSION`]
/// with a files session, else [`request_protocol`] of no kind.
/// Test: `tests::a_files_session_goes_at_version_4_and_a_bad_one_is_refused`.
pub fn sent_protocol(files_session: Option<&FilesSession>) -> u32 {
    if files_session.is_some() {
        FILES_PROTOCOL_VERSION
    } else {
        request_protocol(None)
    }
}

/// A UI thread id naming the file store an ask saves into
/// (`ask/save_markdown.rs` `FilesSession`, #12832 Dc4).
///
/// Why: the chat thread must own the files its turn saves; a value that is
/// not a thread id is refused at the console, never sent.
/// What: `thr_` and 16 lower-case hex digits, the rule of `ta`'s
/// `FilesSession::parse`; anything else is `Err`, and a serde error.
/// Test: `tests::a_files_session_goes_at_version_4_and_a_bad_one_is_refused`,
/// `tests::the_mirrored_constants_match_the_source`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct FilesSession(String);

impl FilesSession {
    /// `raw` when it is `thr_` and 16 lower-case hex digits.
    ///
    /// # Errors
    ///
    /// A message naming the rule `raw` broke.
    pub fn parse(raw: &str) -> Result<Self, String> {
        let hex = raw.strip_prefix("thr_").unwrap_or_default();
        if hex.len() == 16 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            Ok(Self(raw.to_owned()))
        } else {
            Err("thread_id is not a thread id (`thr_` and 16 lower-case hex digits)".into())
        }
    }

    /// The id as a string slice.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for FilesSession {
    type Error = String;
    fn try_from(raw: String) -> Result<Self, String> {
        Self::parse(&raw)
    }
}

impl From<FilesSession> for String {
    fn from(session: FilesSession) -> Self {
        session.0
    }
}

/// Which model an ask runs on (`ask/config.rs` `AskKind`, #12453). The
/// console sets only `digest` (#13525) and `shortcut_result` (#14459), when
/// its caller asks for one.
/// Test: `tests::the_wire_structs_match_the_source`, `tests::the_wire_shapes_are_pinned`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AskKind {
    /// An everyday question.
    #[default]
    Ask,
    /// A brief.
    Brief,
    /// #13525: a thread digest; the engine offers it no send, draft-creating
    /// or handoff tool.
    Digest,
    /// #14459: a shortcut's result; the engine reads only and counts no owner
    /// turn.
    #[serde(rename = "shortcut_result")]
    ShortcutResult,
}

/// The entry point an ask names (`ask/owner_turns.rs` `AskOrigin`, #12453).
///
/// Why: #12453 — the console names the owner channel only for the configured
/// owner on the tailnet; #13140 — every other ask names the console's own
/// non-owner channel, so the daemon's turn log and `about_me` can tell it
/// apart from an older client. It mirrors two of the daemon's values.
/// What: `chat`, which the console sends for every ask; #12975: with
/// [`AskRequest::owner_channel`] at [`OWNER_PROTOCOL_VERSION`] the daemon
/// runs it as its `chat_owner` channel. `cli`, the daemon's typed `ta ask`
/// owner channel, is not a console value. Only `owner_origin::ask_origin`
/// picks the value; no client text does.
/// Test: `tests::the_wire_structs_match_the_source`, `tests::the_wire_shapes_are_pinned`,
/// `tests::the_console_origin_cannot_name_cli`,
/// `tests::the_console_origin_mirror_has_no_cli_variant`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AskOrigin {
    // #12975: `Cli` removed; the console cannot name the typed-yes channel.
    // #13140: the console's channel; alone it grants nothing.
    /// Every console ask; the owner flag marks the verified owner's.
    Chat,
}

/// The assistants-root override `ta` reads first (`assistants/home.rs`).
/// Test: `tests::the_mirrored_constants_match_the_source`.
pub const ASSISTANTS_DIR_ENV: &str = "TA_ASSISTANTS_DIR";

/// The pre-rename override `ta` reads second (`assistants/home.rs`).
/// Test: `tests::the_mirrored_constants_match_the_source`.
pub const LEGACY_ASSISTANTS_DIR_ENV: &str = "TAGENT_ASSISTANTS_DIR";

/// The dotless directory under the user's home holding one home per instance.
/// Test: `tests::the_mirrored_constants_match_the_source`.
pub const ASSISTANTS_DIR_NAME: &str = "trusty-agents";

/// The file that makes a directory an instance home (`assistants/home.rs`).
/// Test: `tests::the_mirrored_constants_match_the_source`.
pub const INSTRUCTIONS_FILE: &str = "instructions.md";

/// The app name whose data directory holds the ask sockets
/// (`trusty-agents-common/src/health.rs` `AGENTS_APP_NAME`).
/// Test: `tests::the_mirrored_constants_match_the_source`.
pub const AGENTS_APP_NAME: &str = "trusty-agents";

/// The `ta` binary's name (`trusty-assistants/Cargo.toml` `[[bin]] name`).
/// Test: `tests::the_daemon_hint_names_the_real_verb`.
pub const TA_BIN_NAME: &str = "ta";

/// The verb that runs one instance's ask daemon in the foreground
/// (`ask/daemon/mod.rs` `DAEMON_VERB`).
/// Test: `tests::the_daemon_hint_names_the_real_verb`.
pub const DAEMON_VERB: &str = "ask-daemon";

/// The 503 hint when no daemon serves `id`'s socket.
///
/// Why: #11748 review (ruling (a)) — `ta ask` releases the daemon it starts,
/// and the daemon then exits when idle, so it never leaves one for the
/// console. A daemon run by hand keeps its terminal's stdin open, which is
/// the lease its idle exit waits for (`ask/daemon/run.rs`), so it stays.
/// Test: `tests::the_daemon_hint_names_the_real_verb`,
/// `ask_with_no_socket_is_503_with_the_hint` (`tests/assistants_ask.rs`).
pub fn daemon_hint(id: &InstanceId) -> String {
    format!(
        "run `{TA_BIN_NAME} {DAEMON_VERB} {}` in a terminal and leave it running; the console never starts an assistant",
        id.as_str()
    )
}

/// The instance the console never dials: only the Architect relay reaches it
/// (`assistants/instance.rs` `RELAY_ONLY_ID`, #14124).
/// Test: `tests::the_mirrored_constants_match_the_source`.
pub const RELAY_ONLY_ID: &str = "architect";

/// The file whose existence means an instance is stopped
/// (`trusty-assistants/src/lifecycle/mod.rs` `STOPPED_FILE`, #12453).
/// Test: `tests::the_mirrored_constants_match_the_source`.
pub const STOPPED_FILE: &str = "stopped.json";

/// Why the instance at `home` refuses asks, or `None` when it may answer.
///
/// Why: #12453 — `ta stop` is terminal and the console has no stop or resume
/// verb; it must refuse a stopped instance before dialing its socket, since
/// a daemon from before the stop may still be serving it.
/// What: existence of [`STOPPED_FILE`] means stopped, like `ta`; any stat
/// error other than `NotFound` also refuses (fail closed). The marker is not
/// parsed. The reason names no path.
/// Test: `ask_to_a_stopped_instance_is_409_and_never_dials` (`tests/assistants_ask.rs`).
pub fn stopped_reason(home: &Path) -> Option<&'static str> {
    match std::fs::symlink_metadata(home.join(STOPPED_FILE)) {
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Ok(_) => Some(
            "the assistant was stopped with `ta stop`; it stays stopped until its owner \
             removes the stop marker by hand",
        ),
        Err(_) => Some("the assistant's stop marker cannot be checked, so it counts as stopped"),
    }
}

/// Longest accepted instance id (`assistants/instance.rs` `MAX_ID_LEN`).
const MAX_ID_LEN: usize = 64;

/// One question for an instance's ask daemon.
/// Test: `tests::the_wire_shapes_are_pinned`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskRequest {
    /// The sender's version: [`request_protocol`] of `kind`.
    pub protocol: u32,
    /// The question, as typed.
    pub question: String,
    /// Where the daemon logs this ask's usage (trusty-assistants #12518).
    /// The console never sets it; `None` is omitted from the wire, so an
    /// older daemon gets the same request bytes.
    /// Test: `tests::a_request_without_a_usage_log_keeps_the_old_wire_shape`.
    // #12633: mirror `AskRequest.usage_log`, optional both ways.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_log: Option<PathBuf>,
    /// The kind of ask (#12453). The console never sets it; `None` is omitted
    /// from the wire and the request goes at [`MIN_PROTOCOL_VERSION`].
    /// Test: `tests::a_request_without_a_usage_log_keeps_the_old_wire_shape`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<AskKind>,
    /// #12832 Dc4: the chat thread whose file store this ask saves into; the
    /// request then goes at [`FILES_PROTOCOL_VERSION`]. `None` is omitted
    /// from the wire, so a request without one keeps its bytes.
    /// Test: `tests::a_files_session_goes_at_version_4_and_a_bad_one_is_refused`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files_session: Option<FilesSession>,
    /// The window-thread key of a plain ask (#12453); `None` is omitted from
    /// the wire. The console never sends trusty-assistants' `thread`.
    /// Test: `tests::the_wire_structs_match_the_source`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_key: Option<String>,
    /// #12945: the UI family the browser reported, already checked by the
    /// route; display only. `None` is omitted from the wire.
    /// Test: `tests::the_wire_shapes_are_pinned`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_surface: Option<String>,
    /// Reply digests and helpfulness only. Never an owner decision.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reply_feedback: Vec<(String, bool)>,
    /// #12453: the origin, set only by `owner_origin::ask_origin`: `chat` for
    /// every ask (#13140), the owner's included (#12975). `None` (a caller
    /// of `ask_socket`) is omitted from the wire.
    /// Test: `tests::the_wire_shapes_are_pinned`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<AskOrigin>,
    /// #12975: `Some(true)` only for the verified owner, set by
    /// `owner_origin::ask_origin` and sent at [`OWNER_PROTOCOL_VERSION`];
    /// `None` is omitted from the wire, so every other ask keeps its bytes.
    /// Test: `tests::the_wire_shapes_are_pinned`,
    /// `ask_tests::an_owner_request_is_sent_at_protocol_5`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_channel: Option<bool>,
    /// #14098: `Some(true)` only when the caller sent `X-TA-Progress: 1`;
    /// the daemon then sends its step lines before the reply line. `None`
    /// is omitted from the wire, so every other ask keeps its bytes.
    /// Test: `tests::the_wire_shapes_are_pinned`,
    /// `ask_progress_tests::the_exchange_hands_step_lines_to_the_sink_then_reads_the_reply`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<bool>,
    /// #14330: the message's files, as upload names in the uploads directory
    /// of `files_session`, already checked by the route. Empty is omitted
    /// from the wire, so every other ask keeps its bytes.
    /// Test: `tests::the_attachment_contract_matches_the_source`,
    /// `tests::a_request_without_a_usage_log_keeps_the_old_wire_shape`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<String>,
    /// #14811: `Some(true)` only for a turn the caller marked spoken, sent at
    /// [`SPOKEN_PROTOCOL_VERSION`]; the daemon runs it as `chat`, so it never
    /// approves. `None` is omitted from the wire, so a typed ask keeps its
    /// bytes.
    /// Test: `tests::the_wire_shapes_are_pinned`,
    /// `a_typed_ask_carries_no_spoken_key` (`tests/assistants_ask.rs`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spoken: Option<bool>,
    /// #14811: how the owner gave the turn, sent at
    /// [`SPOKEN_PROTOCOL_VERSION`]; only `typed` lets the daemon grant an
    /// owner chat yes with no Touch ID. `None` is omitted from the wire.
    /// Test: `tests::the_wire_shapes_are_pinned`,
    /// `ask_forwards_the_input_mark_at_protocol_9` (`tests/assistants_ask.rs`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<TurnInput>,
}

/// How the owner gave a turn (#14811); mirror of trusty-assistants'
/// `ask/spoken.rs` `TurnInput`.
/// Test: `tests::the_mirrored_constants_match_the_source`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnInput {
    /// The owner typed the turn.
    Typed,
    /// The owner spoke the turn.
    Spoken,
}

/// The daemon's one reply on a connection.
/// Test: `tests::the_wire_shapes_are_pinned`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskReply {
    /// The request's version, echoed; [`PROTOCOL_VERSION`] on a refusal.
    pub protocol: u32,
    /// The daemon's process id.
    pub daemon_pid: u32,
    /// The answer or the failure.
    #[serde(flatten)]
    pub outcome: ReplyOutcome,
    /// #12832 Dc4: the names of the files this ask saved, in call order;
    /// absent on the wire means none.
    /// Test: `tests::a_files_session_goes_at_version_4_and_a_bad_one_is_refused`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    /// #13525: the answer's suggested reply drafts with their review flags;
    /// absent on the wire means none. Forwarded to the page as is.
    /// Test: `tests::the_wire_structs_match_the_source`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub drafts: Vec<ReplyDraft>,
}

/// One suggested reply in an answer, mirrored from trusty-assistants'
/// `ask::reply_drafts::ReplyDraft` (#13525): display data, never a commitment.
/// Test: `tests::the_wire_structs_match_the_source`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplyDraft {
    /// The draft text as the answer shows it.
    pub text: String,
    /// The thread and messages the draft answers.
    pub source: DraftSource,
    /// The spans of `text` the engine's filter marks for review.
    pub flags: Vec<DraftFlag>,
}

/// The thread and messages one draft answers (#13525).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftSource {
    /// The source thread, or null when the engine could not name it.
    pub thread_id: Option<String>,
    /// The cited message ids, in order.
    pub message_ids: Vec<String>,
}

/// One flagged span of a draft (#13525): char indices, end exclusive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftFlag {
    /// First char of the span.
    pub start: usize,
    /// One past the last char of the span.
    pub end: usize,
    /// The engine's rule name, kept as a string so a new rule still passes.
    pub rule: String,
    /// The matched text.
    #[serde(rename = "match")]
    pub matched: String,
}

/// What one ask produced.
/// Test: `tests::the_wire_shapes_are_pinned`.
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
/// Test: `tests::the_wire_shapes_are_pinned`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplyErrorKind {
    /// The request named a protocol version the daemon does not speak.
    ProtocolMismatch,
    /// The request was not a valid [`AskRequest`].
    BadRequest,
    /// #14330: an attached file was refused; the message is fixed text naming
    /// the file, and the route returns it.
    Attachment,
    /// The ask itself failed.
    Ask,
}

/// A validated assistant instance id: one directory name.
///
/// Why: the id arrives in a URL path. It must be refused before it reaches
/// the filesystem when it could name anything but one child of the root.
/// What: the rule of `ta`'s `AssistantInstanceId::new`, minus its trim (a
/// name that changes under the trim is not a listed directory either): 1 to
/// 64 bytes of `[a-z0-9._-]`, at least one letter or digit, never `.` or `..`.
/// Test: `tests::instance_ids_follow_the_ta_rule`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(transparent)]
pub struct InstanceId(String);

impl InstanceId {
    /// Validate `raw`, naming the rule it broke.
    ///
    /// # Errors
    ///
    /// A message naming the broken rule.
    pub fn parse(raw: &str) -> Result<Self, String> {
        if raw.is_empty() {
            return Err("an instance id may not be blank".into());
        }
        if raw.len() > MAX_ID_LEN {
            return Err(format!("an instance id is at most {MAX_ID_LEN} characters"));
        }
        if raw == "." || raw == ".." {
            return Err("`.` and `..` are not instance ids".into());
        }
        if let Some(bad) = raw.chars().find(|c| !is_allowed(*c)) {
            return Err(format!(
                "`{}` is not allowed in an instance id; use lowercase letters, digits, `-`, `_` or `.`",
                bad.escape_default()
            ));
        }
        if !raw.chars().any(|c| c.is_ascii_alphanumeric()) {
            return Err("an instance id needs a letter or digit".into());
        }
        Ok(Self(raw.to_owned()))
    }

    /// The id as a string slice.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Characters an instance id may contain (`assistants/instance.rs` `is_allowed`).
fn is_allowed(c: char) -> bool {
    c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_' | '.')
}

/// The root holding one home per instance, resolved as `ta` resolves it.
///
/// What: `$TA_ASSISTANTS_DIR` when set and non-empty, else
/// `$TAGENT_ASSISTANTS_DIR` the same way, else `$HOME` (or `$USERPROFILE`)
/// joined with `trusty-agents`.
///
/// # Errors
///
/// A message naming the override when no home directory is set.
/// Test: `tests::the_root_resolves_like_ta`.
pub fn assistants_root() -> Result<PathBuf, String> {
    root_from(|key| std::env::var_os(key))
}

/// [`assistants_root`] over an injected environment.
fn root_from(var: impl Fn(&str) -> Option<std::ffi::OsString>) -> Result<PathBuf, String> {
    for key in [ASSISTANTS_DIR_ENV, LEGACY_ASSISTANTS_DIR_ENV] {
        if let Some(dir) = var(key).filter(|d| !d.is_empty()) {
            return Ok(PathBuf::from(dir));
        }
    }
    var("HOME")
        .or_else(|| var("USERPROFILE"))
        .filter(|h| !h.is_empty())
        .map(|h| PathBuf::from(h).join(ASSISTANTS_DIR_NAME))
        .ok_or_else(|| {
            format!("no home directory is set; set {ASSISTANTS_DIR_ENV} to the assistants root")
        })
}

/// The instance homes under `root`, sorted — exactly what `ta list` prints.
///
/// What: the children of `root` that are directories, carry a valid
/// [`InstanceId`] name and hold a regular [`INSTRUCTIONS_FILE`]. A missing
/// `root` is an empty list; any other read failure is returned.
/// Mirrors `crates/trusty-assistants/src/assistants/listing.rs`.
///
/// # Errors
///
/// An I/O failure reading `root`, other than its absence.
/// Test: `list_names_only_instance_homes` (`tests/assistants_routes.rs`).
pub fn list_instances(root: &Path) -> std::io::Result<Vec<InstanceId>> {
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut found = Vec::new();
    for entry in entries {
        let path = entry?.path();
        if !path.is_dir() || !path.join(INSTRUCTIONS_FILE).is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if let Ok(id) = InstanceId::parse(name) {
            found.push(id);
        }
    }
    found.sort();
    Ok(found)
}

/// `<data_dir>/trusty-agents-<id>.sock`, where an instance's ask daemon listens.
///
/// Why: #11748 dials it; landing the spelling now lets the contract test pin it.
/// What: mirrors `instance_socket_in` in `ask/daemon/mod.rs`; `data_dir` is
/// `trusty_common::resolve_data_dir(AGENTS_APP_NAME)` in production.
/// Test: `tests::the_socket_path_follows_the_ta_spelling`.
pub fn socket_path_in(data_dir: &Path, id: &InstanceId) -> PathBuf {
    data_dir.join(format!("trusty-agents-{}.sock", id.as_str()))
}
