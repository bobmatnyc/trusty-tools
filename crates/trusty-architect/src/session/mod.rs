//! Session control: the effort governor, its gated send, and the two "is a
//! turn running" checks (#12289, epic #12025, W3a-1).
//!
//! Why: ports `effort-governor.py`, `effort-send.sh`, `turn-active.py` and
//! `architect-idle.py`, frozen at Architect commit `0fbbc81eed`, so the
//! poller and `self-clear.sh` can drop the scripts at cutover.
//! What: [`cli::run`] is the `trusty-architect-session` command line, one
//! verb per script. `effort` holds the governor's decision and its state
//! file, `send` the gated `/effort` send, `idle` the transcript check.
//! Every tmux read goes through [`SessionTmux`]; every key sent to a pane
//! goes through [`PaneSender`].
//! Departures, each named at its site: the binary sends no keys, it wires
//! [`DryRunSender`] until the Architect clears a live sender (AC1);
//! `turn-active` computes the turn state its docstring describes, where the
//! frozen script raised `KeyError: 'turn_active'` on every run; the two
//! silent fallbacks (a corrupt state file, a failed `list-sessions`) keep
//! their result and add one stderr warning; tmux comes from a fixed
//! directory list, and a tmux call that cannot run or times out skips the
//! send (fail closed); a Python traceback is one `<verb>: <error>` line.
//! Test: `tests/session_parity.rs`, `tests/session_dry_run.rs`.

pub mod cli;
mod effort;
mod idle;
mod send;

use crate::questions::{QuestionsError, Socket, TmuxCli};

/// A step of the session ports that could not complete.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum SessionError {
    /// A tmux call could not start, timed out, or ended by a signal.
    #[error("tmux {verb}: {detail}")]
    Tmux {
        /// The tmux verb.
        verb: String,
        /// What went wrong.
        detail: String,
    },
}

/// One read-only tmux call (`capture-pane`, `list-sessions`).
///
/// Why: the seam the parity tests replace with a scripted fake; no test
/// reaches a real tmux server.
/// What: runs `args` (after `-S $TMUX_SOCKET` when the implementation was
/// built with one) and answers `(exit code, stdout)`.
/// Test: `tests/session_parity.rs`.
pub trait SessionTmux {
    /// Runs one read.
    ///
    /// # Errors
    /// [`SessionError::Tmux`] when tmux cannot start, times out, or is killed.
    fn read(&self, args: &[&str]) -> Result<(i32, Vec<u8>), SessionError>;
}

/// One `send-keys` call into a pane: the only way a key leaves this module.
///
/// Why: #12289 AC1: the send path stays dry until the Architect clears it
/// live, so the sender is injected and the binary wires [`DryRunSender`].
/// What: [`PaneSender::live`] false means nothing is delivered;
/// `effort-send` then prints what it would send and stops before typing.
/// Test: `dry_run_prints_what_it_would_send_and_commits_nothing`.
pub trait PaneSender {
    /// True when [`PaneSender::send`] delivers keys.
    fn live(&self) -> bool;
    /// Runs one `send-keys` call; its exit code, which the script ignores.
    ///
    /// # Errors
    /// [`SessionError::Tmux`] when tmux cannot start, times out, or is killed.
    fn send(&self, args: &[&str]) -> Result<i32, SessionError>;
}

/// The sender the binary wires (#12289 AC1): it delivers nothing.
#[derive(Debug, Clone, Copy, Default)]
pub struct DryRunSender;

impl PaneSender for DryRunSender {
    fn live(&self) -> bool {
        false
    }

    fn send(&self, args: &[&str]) -> Result<i32, SessionError> {
        Err(SessionError::Tmux {
            verb: args.first().copied().unwrap_or_default().to_owned(),
            detail: "dry run: no keys are sent".to_owned(),
        })
    }
}

/// The real tmux for reads only: the first of
/// [`crate::questions::LIVE_TMUX`], `-S $TMUX_SOCKET` when set and non-empty.
pub(crate) struct LiveReads(Result<TmuxCli, String>);

impl LiveReads {
    /// Resolves tmux once; with none found every read fails.
    pub(crate) fn new(socket: Option<String>) -> Self {
        Self(
            TmuxCli::live()
                .map(|t| match socket.filter(|s| !s.is_empty()) {
                    Some(s) => TmuxCli::private(t.program(), Socket::Path(s.into())),
                    None => t,
                })
                .map_err(|e| e.to_string()),
        )
    }
}

impl SessionTmux for LiveReads {
    fn read(&self, args: &[&str]) -> Result<(i32, Vec<u8>), SessionError> {
        let verb = args.first().copied().unwrap_or_default().to_owned();
        // #12289 AC1: the read path never carries keys into a pane.
        if verb == "send-keys" {
            return Err(SessionError::Tmux {
                verb,
                detail: "refused: send-keys is not a read".to_owned(),
            });
        }
        let cli = self.0.as_ref().map_err(|e| SessionError::Tmux {
            verb: verb.clone(),
            detail: e.clone(),
        })?;
        cli.call_bytes(args).map_err(|e| match e {
            QuestionsError::Tmux { verb, detail } => SessionError::Tmux { verb, detail },
            other => SessionError::Tmux {
                verb,
                detail: other.to_string(),
            },
        })
    }
}
