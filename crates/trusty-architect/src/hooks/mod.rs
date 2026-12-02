//! The Architect's per-turn hooks (#12291 W3c-1): library ports of
//! `dash-footer-stop.py` and `ilio-start.py`, plus the transcript reads the
//! Stop hook makes.
//!
//! Why: the hooks run on every turn, so they move to Rust with the rest of
//! the Architect; the Python stays until the cutover slice flips the hook
//! commands. This slice is library code only: no binary, no hook flip.
//! What: [`dash_footer_stop::run`] and [`ilio_start::run`] take the hook's
//! stdin bytes and return the [`Outcome`] the script would print. Both fail
//! open, as the scripts do: any error prints nothing and exits 0, and the
//! error rides along in [`Outcome::error`] so a caller can log it. Neither
//! writes a file or sends anything; the caller prints `stdout`.
//! Test: `tests/hooks_parity.rs` (goldens recorded from the frozen scripts)
//! and `tests/hooks_fail_open.rs`.

pub mod dash_footer_stop;
pub mod ilio_start;
pub mod transcript;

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
    /// One warning line for the caller's stderr, never stdout (#12291).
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
