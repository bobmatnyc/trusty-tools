//! Remote Control on a live Claude pane: restore, disconnect, and the logged
//! URL (#12281, epic #12025).
//!
//! Why: ports `rc-lib.sh`, `rc-restore.sh`, `rc-disconnect.sh` and
//! `rc_urls.py`, frozen at Architect commit `0fbbc81eed` (P2), so the
//! questions session and the poller can drop the shell scripts at cutover.
//! What: [`cli::run`] is the `trusty-architect-rc` command line (`restore`,
//! `disconnect`, `url`). `connect` holds the `rc-lib.sh` steps (typed,
//! echo-checked commands; the already-active rule, see #10571), `restore`,
//! `disconnect` and `urls` the three scripts. Every tmux call goes through
//! [`RcTmux`] with an exact `=<session>` / `=<session>:` target.
//! Parity quirk kept: only the `rc-lib.sh` calls and the box read honour
//! `TMUX_SOCKET` ([`Via::Lib`]); the scripts' own tmux calls do not
//! ([`Via::Raw`]).
//! Divergences, each fail-closed: tmux is taken from a fixed directory list,
//! never `PATH`; a tmux call that cannot run or times out fails the session
//! (`<s> failed tmux ...`), and once keys were sent it first presses C-u
//! (typed, not submitted) or Escape (after the submit) best-effort, as the
//! scripts reach that key on an empty read; the log is opened before any
//! tmux call, and a log that cannot be opened is exit 1 with no tmux call.
//! Test: `tests/rc_parity.rs`,
//! `a_failure_after_keys_were_sent_cleans_up_the_pane`.

pub mod cli;
mod connect;
mod disconnect;
mod pane;
mod restore;
mod urls;

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::Path;

use crate::Clock;

pub(crate) use connect::{box_is_ours, connect as rc_connect, echoed, send_cmd, sleep_env, tries};
pub(crate) use pane::Pane;
pub(crate) use pane::box_line;
pub use pane::{RcTmux, Via};
pub use urls::latest_url;

/// A step of the rc ports that could not complete.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum RcError {
    /// A tmux call could not start, timed out, or ended by a signal.
    #[error("tmux {verb}: {detail}")]
    Tmux {
        /// The tmux verb.
        verb: String,
        /// What went wrong.
        detail: String,
    },
    /// The log could not be opened or written.
    #[error("cannot write {path}: {source}")]
    Log {
        /// The log path.
        path: String,
        /// The underlying error.
        #[source]
        source: std::io::Error,
    },
}

/// The append-only `relaunch.log`, opened once before any tmux call.
pub(crate) struct Log {
    file: File,
    path: String,
}

impl Log {
    /// Opens `path` for append, creating it.
    pub(crate) fn open(path: &Path) -> Result<Self, RcError> {
        let shown = path.to_string_lossy().into_owned();
        OpenOptions::new()
            .append(true)
            .create(true)
            .open(path)
            .map(|file| Self {
                file,
                path: shown.clone(),
            })
            .map_err(|source| RcError::Log {
                path: shown,
                source,
            })
    }
}

/// What one run reads and drives.
pub(crate) struct Ctx<'a> {
    pub(crate) tmux: &'a dyn RcTmux,
    pub(crate) clock: &'a dyn Clock,
    pub(crate) env: &'a dyn Fn(&str) -> Option<String>,
    pub(crate) log: Log,
    /// False for `fleet-restart.sh`, whose `log` writes no session (#12289).
    pub(crate) tag_session: bool,
}

impl Ctx<'_> {
    /// Appends `text` as is: a child's stderr the script sends to the log
    /// with `2>>"$L"` (#12433).
    pub(crate) fn append(&self, text: &str) -> Result<(), RcError> {
        (&self.log.file)
            .write_all(text.as_bytes())
            .map_err(|source| RcError::Log {
                path: self.log.path.clone(),
                source,
            })
    }

    /// The scripts' `log`: `<HH:MM:SSZ> <session> <msg>` appended, or
    /// `<HH:MM:SSZ> <msg>` when the caller's log names no session.
    pub(crate) fn log(&self, session: &str, msg: &str) -> Result<(), RcError> {
        let secs = self.clock.now_unix().floor() as i64;
        let stamp = chrono::DateTime::from_timestamp(secs, 0)
            .map(|t| t.format("%H:%M:%SZ").to_string())
            .unwrap_or_default();
        (&self.log.file)
            .write_all(
                if self.tag_session {
                    format!("{stamp} {session} {msg}\n")
                } else {
                    format!("{stamp} {msg}\n")
                }
                .as_bytes(),
            )
            .map_err(|source| RcError::Log {
                path: self.log.path.clone(),
                source,
            })
    }
}
