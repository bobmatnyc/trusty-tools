//! The Architect's per-turn hooks (#12291): library ports of
//! `dash-footer-stop.py` and `ilio-start.py` (W3c-1), `ilio-stop.py` and
//! `pending_hook_dedupe.py` (W3c-2), plus the transcript reads they make.
//!
//! Why: the hooks run on every turn, so they move to Rust with the rest of
//! the Architect; the Python stays until the cutover slice flips the hook
//! commands. W3c-3 adds [`cli`], the one `trusty-architect-hooks` entry;
//! no hook config names it yet (no hook flip). #12599 adds [`route`], the
//! no-verb entry that routes every event through data [`rules`]; PR 5 makes
//! the router write where the scripts write ([`live_writes`]).
//! What: each `run` takes the hook's stdin bytes and returns the [`Outcome`]
//! the script would print. All fail open, as the scripts do: any error
//! prints nothing and exits 0, and the error rides along in
//! [`Outcome::error`] so a caller can log it. None sends anything; the W3c-2
//! hooks write only where their caller says ([`live_writes::Writes`]).
//! Test: `tests/hooks_parity.rs`, `tests/hooks_w3c2_parity.rs` (goldens
//! recorded from the scripts) and `tests/hooks_fail_open.rs`.

pub mod cli; // See #12291 W3c-3
pub mod dash_footer_stop;
pub mod datg_start; // See #12599 PR 3
pub mod datg_wrap; // #12298: the datg-hook.sh wrapper port, unwired until the hook flip.
pub mod footer_cycle; // The footer on every tenth non-owner il-block turn.
pub mod ilio_start;
pub mod ilio_stop; // See #12291 W3c-2
mod live_remind; // See #12291 W3c-5
mod live_signal; // See #12291 W3c-5
pub mod live_sources; // See #12291 W3c-5
pub mod live_tick; // See #12599 PR 5
pub mod live_writes; // See #12599 PR 5
pub(crate) mod machine_sent; // #13886: which prompts end a secondary user's limits
pub mod pending_dedupe; // See #12291 W3c-2
pub mod pending_output; // See #12291 W3c-2
pub mod py; // See #12291 W3c-2
pub mod route; // See #12599
pub mod rules; // See #12599
pub mod settings_cut; // #12599: AC1, drop the turn_record.py Stop hook
pub mod transcript;
pub mod turn_record; // #12599: the turn_record.py Stop entry, routed

use std::path::PathBuf;

use crate::pyjson_load::{PyValue, loads};
use crate::pyval::type_name;

/// Why a hook printed nothing on its error arm. The scripts swallow every
/// exception; the port names it instead of hiding it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HookError {
    /// Stdin is not UTF-8.
    #[error("hook input is not UTF-8")]
    InputEncoding,
    /// Stdin is not JSON (`json.load` raised).
    #[error("hook input is not JSON: {0}")]
    InputJson(String),
    /// Stdin is JSON but not an object (`hook.get` raised).
    #[error("hook input is a {0}, not an object")]
    InputShape(&'static str),
    /// `hook["transcript_path"]` is missing or not a string.
    #[error("hook input has no string transcript_path")]
    TranscriptPath,
    /// The transcript cannot be opened or read.
    #[error("{path}: cannot read the transcript: {msg}")]
    Read {
        /// The file.
        path: PathBuf,
        /// The I/O error text.
        msg: String,
    },
    /// The transcript is not UTF-8 (`UnicodeDecodeError`).
    #[error("{0}: the transcript is not UTF-8")]
    Encoding(PathBuf),
    /// A transcript line the script raises on (`json.loads`, `.get`, `join`).
    #[error("{path}: line {line}: {msg}")]
    Record {
        /// The file.
        path: PathBuf,
        /// 1-based line number after newline translation.
        line: usize,
        /// What the script would have raised.
        msg: String,
    },
    /// The dashboard footer could not be built.
    #[error("footer: {0}")]
    Footer(String),
    /// The ledger could not be resolved or loaded (`datg.load_state` raised).
    #[error("ledger: {0}")]
    Ledger(String),
    /// A hook file could not be written; nothing after it ran.
    #[error("{path}: cannot write: {msg}")]
    Write {
        /// The file.
        path: PathBuf,
        /// The I/O error text.
        msg: String,
    },
    /// The script raised past its own guards (`Kind: message`).
    #[error("raised: {0}")]
    Raised(String),
    /// #12291 W3c-3: the binary was not given exactly one known hook name.
    #[error("{0}")]
    Usage(String),
    /// #12291 W3c-3: no Architect checkout at or above the working directory.
    #[error("no Architect checkout (ARCHITECT.md) at or above {0}")]
    NoCheckout(PathBuf),
}

/// What a hook run prints.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    /// The JSON line for Claude Code, `""` for none (no trailing newline).
    pub stdout: String,
    /// Always 0: both hooks fail open.
    pub exit: i32,
    /// The error the run swallowed, if any; the scripts discard it.
    pub error: Option<HookError>,
    /// Text for the caller's stderr, one line per warning, never stdout (#12291).
    pub warning: Option<String>,
}

impl Outcome {
    /// The outcome of a decided run, error arm included.
    pub(crate) fn from_result(r: Result<Option<String>, HookError>) -> Self {
        match r {
            Ok(out) => Self {
                stdout: out.unwrap_or_default(),
                exit: 0,
                error: None,
                warning: None,
            },
            // #12291: fail open as the script does; the error is kept, not printed.
            Err(e) => Self {
                stdout: String::new(),
                exit: 0,
                error: Some(e),
                warning: None,
            },
        }
    }
}

/// `json.load(sys.stdin)` over raw bytes, requiring an object as `hook.get` does.
pub(crate) fn hook_object(text: &str) -> Result<PyValue, HookError> {
    let v = loads(text).map_err(|e| HookError::InputJson(e.py_str()))?;
    match v {
        PyValue::Dict(_) => Ok(v),
        other => Err(HookError::InputShape(type_name(&other))),
    }
}

/// Stdin as `str`, strict UTF-8.
pub(crate) fn stdin_text(stdin: &[u8]) -> Result<&str, HookError> {
    std::str::from_utf8(stdin).map_err(|_| HookError::InputEncoding)
}
