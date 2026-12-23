//! Error types for tmux access and the guarded send path.

use crate::input::{InputState, Recheck};

/// A tmux call that could not run, or ran and failed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum TmuxError {
    /// `run` was given no arguments, so there is no tmux verb to run.
    #[error("tmux: no verb given")]
    EmptyCommand,
    /// `Tmux::run` was given the `send-keys` verb. Keys go out only through
    /// [`crate::send_guarded`], which checks the input box first.
    #[error("tmux send-keys is refused here; use send_guarded")]
    SendKeysRefused,
    /// The `tmux` process could not be started (not on `PATH`, no permission).
    #[error("tmux {verb}: could not start: {source}")]
    Spawn {
        /// The tmux verb, e.g. `send-keys`.
        verb: String,
        /// The underlying spawn error.
        #[source]
        source: std::io::Error,
    },
    /// tmux ran and exited non-zero.
    #[error("tmux {verb}: exit {code:?}: {stderr}")]
    Failed {
        /// The tmux verb, e.g. `send-keys`.
        verb: String,
        /// The exit code, or `None` when a signal ended the process.
        code: Option<i32>,
        /// tmux's stderr, trimmed.
        stderr: String,
    },
    /// tmux did not finish within the deadline; the child was killed and
    /// reaped (#9171 A3a).
    #[error("tmux {verb}: timed out after {after:?}")]
    Timeout {
        /// The tmux verb, e.g. `capture-pane`.
        verb: String,
        /// The deadline that passed.
        after: std::time::Duration,
    },
    /// Waiting on the tmux child failed; the child was killed and reaped.
    #[error("tmux {verb}: wait failed: {source}")]
    Wait {
        /// The tmux verb.
        verb: String,
        /// The underlying wait error.
        #[source]
        source: std::io::Error,
    },
    /// A pane target that is not tmux's immutable `%N` pane id.
    #[error("not a tmux pane id (want %N): {0:?}")]
    InvalidPaneId(String),
}

/// Why [`crate::send_guarded`] did not deliver keys.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum SendError {
    /// The input box did not accept input; nothing was sent.
    #[error("refused to send to {pane}: input box reads {state}")]
    Refused {
        /// The pane the keys were meant for.
        pane: String,
        /// The input-box state that blocked the send.
        state: InputState,
    },
    /// #12301: the caller's reading accepted input, but the re-read just
    /// before the first key did not (`rc_send_cmd`'s return 2); nothing was
    /// sent.
    #[error("skipped the send to {pane}: {reason}")]
    Changed {
        /// The pane the keys were meant for.
        pane: String,
        /// What the re-read found.
        reason: Recheck,
    },
    /// The box accepted input, but the tmux call failed.
    #[error(transparent)]
    Tmux(#[from] TmuxError),
    /// #11365: the typed line did not echo in the box, so Enter was not pressed.
    #[error("the line typed into {pane} did not echo; Enter not pressed")]
    NotEchoed {
        /// The pane the line was typed into.
        pane: String,
    },
}

/// Why the poller's wake did not complete (#9171 A3b-1).
///
/// The prototype raises `TmuxError` for each of these and `dispatch_wake`
/// reports `failed: <message>`; the messages match the prototype's where it
/// has one.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum WakeError {
    /// The pane's live session is not `tm-architect`; nothing was sent.
    #[error(
        "refusing to send to {pane} (session {})",
        crate::pystr::py_repr(session)
    )]
    NotOwner {
        /// The pane the keys were meant for.
        pane: String,
        /// The session `display-message` reported, stripped.
        session: String,
    },
    /// The send reading did not accept input; nothing was typed.
    #[error("refusing to type into {pane}: input box reads {state}")]
    Refused {
        /// The pane the pointer was meant for.
        pane: String,
        /// The reading that blocked the send.
        state: InputState,
    },
    /// The text to type was empty after whitespace is removed, so a later
    /// cleanup could not tell it from any box.
    #[error("refusing to type an empty pointer into {0}")]
    EmptyMessage(String),
    /// An owner check made for one pane was offered for another.
    #[error("owner check for {checked} cannot authorise a send to {pane}")]
    WrongPane {
        /// The pane the owner check read.
        checked: String,
        /// The pane the send was for.
        pane: String,
    },
    /// A tmux call failed.
    #[error(transparent)]
    Tmux(#[from] TmuxError),
}

/// Why [`crate::self_ctx::self_ctx_tokens`] could not measure a transcript.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum SelfCtxError {
    /// The chosen transcript could not be read.
    #[error("read transcript {}: {source}", path.display())]
    Io {
        /// The transcript path.
        path: std::path::PathBuf,
        /// The underlying I/O error.
        #[source]
        source: std::io::Error,
    },
    /// A usage field (or `usage` itself) is not what the sum needs.
    #[error("transcript usage field {0:?} is not an integer")]
    BadUsage(String),
    /// The bar threshold divides by a window of 0 (df-T7i P1b; the
    /// prototype raises `ZeroDivisionError` and loses the cycle).
    #[error(transparent)]
    ZeroWindow(#[from] crate::poller::ctx_bar::ZeroWindow),
}

/// An environment value the poller cannot use (#9171 A3a).
///
/// A bad `LOAD_FACTOR`, `PANE_CTX_WINDOW`, `SELF_CTX_WINDOW` or
/// `SELF_CTX_THRESHOLD` turns off the sensor that reads it and is listed in
/// `Config::problems` (for `LOAD_FACTOR`, Architect ruling Q4, #9171 A3b-2).
/// A bad poll interval is returned as this error before the loop starts.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("environment {name}={value:?} is not a valid {want}")]
pub struct ConfigError {
    /// The variable name, e.g. `LOAD_FACTOR`.
    pub name: &'static str,
    /// The value found.
    pub value: String,
    /// What the variable must hold (`number`, `integer`).
    pub want: &'static str,
}

/// Why `poll-state.json` could not be read or written (#9171 A3a).
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum StateError {
    /// The file could not be read, written, synced or renamed.
    #[error("state file {}: {source}", path.display())]
    Io {
        /// The path involved.
        path: std::path::PathBuf,
        /// The underlying I/O error.
        #[source]
        source: std::io::Error,
    },
    /// The file holds text that is not a poller state object.
    #[error("state file {}: not a poller state: {source}", path.display())]
    Corrupt {
        /// The state file.
        path: std::path::PathBuf,
        /// The parse error.
        #[source]
        source: serde_json::Error,
    },
}

/// Why a Remote Control or Architect-name book in `poll-state.json` could
/// not be read (#12294). Each message starts with the exception the
/// prototype raises in the same case.
///
/// Why: a stored time or count read as 0 would bypass the debounce and the
/// backoff and type into a pane; the step fails instead and writes nothing.
/// What: `book` is the dotted path of the map read (`state`, `rc`,
/// `rc.<session>`, `architect_name`), `key` the entry in it.
/// Test: `corrupt_rc_state_is_an_error_and_writes_nothing`,
/// `corrupt_architect_name_state_is_an_error_and_types_nothing`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum RcStateError {
    /// A stored value of the wrong JSON type.
    #[error("TypeError: poll-state {book}[{key:?}] is {value}, not {want}")]
    WrongType {
        /// The map read.
        book: String,
        /// The entry read.
        key: String,
        /// The JSON found.
        value: String,
        /// What was wanted (`an object`, `a number`, `an integer`).
        want: &'static str,
    },
    /// A required entry absent from a book that exists.
    #[error("KeyError: poll-state {book} has no {key:?}")]
    Missing {
        /// The map read.
        book: String,
        /// The entry wanted.
        key: String,
    },
}

/// Why the PM intake could not append its held messages to `triage.jsonl`
/// (#12301 wire-2).
///
/// The cycle keeps the intake's offset and dedup book as they were, so the
/// next cycle reads the same messages again, and raises one `pm_intake`
/// alert in the failing set.
///
/// Test: `unwritable_triage_log_fails_open_and_keeps_the_offset`.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum TriageWriteError {
    /// The file could not be opened, read or written.
    #[error("triage log {}: {source}", path.display())]
    Io {
        /// `triage.jsonl`.
        path: std::path::PathBuf,
        /// The underlying error.
        #[source]
        source: std::io::Error,
    },
    /// A record could not be encoded.
    #[error("triage record: {0}")]
    Encode(#[from] serde_json::Error),
}

/// Why one poll cycle stopped before its alerts were written (#9171 A3b-2).
///
/// The prototype raises from `read_events` and `host_alerts` and its main
/// loop logs the exception; the port returns this, and the run commits
/// nothing from that cycle.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum CycleError {
    /// `events.jsonl` exists but could not be read.
    #[error("events: {0}")]
    Events(#[source] std::io::Error),
    /// The load average or the data disk could not be read.
    #[error("host: {0}")]
    Host(#[source] std::io::Error),
}

/// Why the poll loop, or one run of it, stopped (#9171 A3b-2).
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum RunError {
    /// Another poller holds `poll.lock` for this inbox.
    #[error("another poller is running: {} is locked", path.display())]
    AlreadyRunning {
        /// The lock file.
        path: std::path::PathBuf,
    },
    /// A setting the loop cannot start with (the interval).
    #[error(transparent)]
    Config(#[from] ConfigError),
    /// The cycle stopped before its alerts were written; nothing was committed.
    #[error(transparent)]
    Cycle(#[from] CycleError),
    /// A file the run writes could not be written, or a phase hook stopped it.
    #[error("{what}: {source}")]
    Io {
        /// What was being done (`append alerts`, `lock`, a phase).
        what: String,
        /// The underlying error.
        #[source]
        source: std::io::Error,
    },
    /// The state could not be saved; the cycle's alerts are already written.
    #[error(transparent)]
    State(#[from] StateError),
    /// A single run ([`crate::poller::Runner::run_single`]) did not finish its
    /// cycle: tmux could not list panes, or the state file could not be read
    /// and so was not saved (#9822).
    #[error("cycle incomplete: {0}")]
    Incomplete(String),
    /// A single run was refused because a setting is bad: each
    /// `Config::problems` entry, with the sensor it would turn off (#9822).
    #[error("poller configuration has problems: {0}")]
    BadConfig(String),
}

/// Why the usage step produced no reading or no alerts (#9801). Each message
/// starts with the Python exception the prototype raises in the same case.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum UsageError {
    /// A time that `datetime.fromisoformat` would reject, or one without a
    /// UTC offset (the prototype reads that as host-local time; the port
    /// refuses it).
    #[error("ValueError: not an ISO time with a UTC offset: {0:?}")]
    BadTime(String),
    /// A time outside `datetime`'s years 1-9999, or an infinite span.
    #[error("OverflowError: date value out of range")]
    OutOfRange,
    /// A zone key `ZoneInfo` refuses before any lookup: empty, absolute, or
    /// not a normalized relative path (#12030 P3b).
    #[error("ValueError: ZoneInfo keys must be normalized relative paths, got: {0}")]
    BadZoneKey(String),
    /// A well-formed zone key the bundled zone data does not hold. Never read
    /// as UTC (#12030 P3b).
    #[error("ZoneInfoNotFoundError: 'No time zone found with key {0}'")]
    UnknownZone(String),
    /// Wall-clock fields `datetime(...)` rejects, such as February 30.
    #[error("ValueError: {0}")]
    BadDate(String),
    /// A `/usage` reset date whose month `_MONTHS` lacks (#12030 P3c2).
    #[error("KeyError: '{0}'")]
    UnknownMonth(String),
    /// A `/usage` percent `int()` cannot hold: infinite (Python's
    /// `OverflowError`) or an integer past `i64` (#12030 P3c2 ruling
    /// `huge_integral_percent_refused`; Python keeps the big int).
    #[error("OverflowError: percent {0} does not fit")]
    BadPercent(String),
    /// A ledger or state value of the wrong JSON type.
    #[error("TypeError: {key} is {value}, not {want}")]
    WrongType {
        /// The key read.
        key: String,
        /// The JSON found.
        value: String,
        /// What was wanted (`a number`, `a string`, `an object`).
        want: &'static str,
    },
    /// The ledger is not UTF-8.
    #[error("UnicodeDecodeError: {0} is not UTF-8")]
    NotUtf8(std::path::PathBuf),
    /// A ledger append failed.
    #[error("OSError: {what} {path}: {source}")]
    Io {
        /// What was being done.
        what: &'static str,
        /// The file.
        path: std::path::PathBuf,
        /// The underlying error.
        #[source]
        source: std::io::Error,
    },
    /// The ledger lock was not granted, or the ledger rewrite (temp file,
    /// fsync, rename) failed; nothing was written (#12030 P3c3).
    #[error("OSError: usage ledger {0}")]
    Store(#[source] LedgerError),
}

/// Why a macOS notification was not shown (#9801).
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum NotifyError {
    /// `osascript` could not be started.
    #[error("osascript could not start: {0}")]
    Spawn(#[source] std::io::Error),
    /// `osascript` did not finish in time; it was killed and reaped.
    #[error("osascript timed out after {0:?}")]
    Timeout(std::time::Duration),
    /// Waiting on `osascript` failed; it was killed and reaped.
    #[error("osascript wait failed: {0}")]
    Wait(#[source] std::io::Error),
    /// `osascript` ran and exited non-zero.
    #[error("osascript exit {code:?}: {stderr}")]
    Failed {
        /// The exit code, or `None` when a signal ended it.
        code: Option<i32>,
        /// Its stderr, trimmed.
        stderr: String,
    },
}

/// Why a [`crate::poller::MessageSink`] did not record a message (#9167).
///
/// The sink is the caller's, so its reason is the caller's text.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct MessageSinkError(pub String);

/// Why a PM ledger read, check, init or write failed (#9756 P0, #9758).
/// [`LedgerError::code`] maps each to the `mpm.dbatg.*` error class and so
/// to the prototype's exit code: a conflict is 1, an unreadable or locked
/// store 3, every other variant 2 (the input or the store is refused and
/// nothing was written).
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum LedgerError {
    /// A field, id, code, session name or op broke a rule; the text names it.
    #[error("{0}")]
    Invalid(String),
    /// The store was written by a newer schema; a writer leaves it untouched.
    #[error("store schema {found} is newer than this writer's {supported}")]
    NewerSchema {
        /// The store's `schema`.
        found: u64,
        /// [`crate::ledger::SCHEMA_VERSION`].
        supported: u64,
    },
    /// The code is registered to another session that is still live.
    #[error("code {code} is registered to live session {session}")]
    CodeTaken {
        /// The requested code.
        code: String,
        /// The session holding it.
        session: String,
    },
    /// Every id of a prefix (`01`..`ff`) is in use.
    #[error("no free {0} id (01-ff exhausted)")]
    NoFreeId(char),
    /// `state.json`, a log line or the registry is not the contract's JSON.
    #[error("malformed ledger JSON: {0}")]
    Json(#[from] serde_json::Error),
    /// A store or registry file could not be read or written.
    #[error("{path}: {source}")]
    Io {
        /// The file.
        path: std::path::PathBuf,
        /// The underlying error.
        #[source]
        source: std::io::Error,
    },
    /// The store changed under the write: `if_v` did not match, or `v`
    /// moved during the read-modify-write (LDG-2.8.2 `tamper`).
    #[error("{0}")]
    Conflict(String),
    /// The store lock was not granted in time, or a commit journal does not
    /// match the files it would complete.
    #[error("{0}")]
    Unavailable(String),
}

impl LedgerError {
    /// The `mpm.dbatg.*` error class, which fixes the CLI exit code.
    pub fn code(&self) -> crate::ledger::rpc::RpcErrorCode {
        use crate::ledger::rpc::RpcErrorCode;
        match self {
            Self::Conflict(_) => RpcErrorCode::Conflict,
            Self::Io { .. } | Self::Unavailable(_) => RpcErrorCode::Unavailable,
            _ => RpcErrorCode::Invalid,
        }
    }

    /// [`LedgerError::Io`] for `path`; a short form for `map_err`.
    pub(crate) fn io(path: &std::path::Path) -> impl FnOnce(std::io::Error) -> Self + '_ {
        move |source| Self::Io {
            path: path.to_path_buf(),
            source,
        }
    }
}
