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
//! send (fail closed); a Python traceback is one `<verb>: <error>` line; a
//! state, ledger or transcript path with neither its variable nor a checkout
//! refuses the run (exit 1), a refusal the scripts did not have;
//! `turn-active` reads stdin as raw bytes, without Python's universal-newline
//! translation, so a `\r` stays in the capture.
//! `ctx_cycle` (W3a-3) ports `ctx-cycle.py`; its departures are in its module doc.
//! `posted` and `brief` (W3a-1b) port `posted.sh` with `relay-marker.py`, and
//! `relaunch_brief.py`; their departures are in their module docs.
//! Test: `tests/session_parity.rs`, `tests/session_dry_run.rs`.

// #12289 W3a-1b: relaunch_brief.py.
pub mod brief;
pub mod cli;
pub mod control;
pub mod ctx_cycle;
pub(crate) mod effort; // #11826: the poll cycle's effort step reads it
mod fleet;
pub mod host;
mod idle;
// #12289 W3a-1b: posted.sh and relay-marker.py.
pub mod posted;
mod relaunch;
mod self_clear;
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

/// One destructive fleet step: `tmux kill-server` and `tm sessions resume`.
///
/// Why: #12289 AC1: `fleet-restart` takes down every session on a socket and
/// starts them again, so both steps are injected and the binary wires
/// [`DryRunFleet`] until the Architect clears them live.
/// What: [`FleetControl::live`] false means neither step runs.
/// Test: `fleet_dry_run_stops_before_the_kill`.
pub trait FleetControl {
    /// True when the two steps run.
    fn live(&self) -> bool;
    /// `tmux -S <socket> kill-server`: its exit code.
    ///
    /// # Errors
    /// [`SessionError::Tmux`] when tmux cannot start, times out, or is killed.
    fn kill_server(&self, socket: &str) -> Result<i32, SessionError>;
    /// `tm sessions resume <session> 2>&1`: its combined output.
    ///
    /// # Errors
    /// [`SessionError::Tmux`] when `tm` cannot start or times out.
    fn resume(&self, session: &str) -> Result<String, SessionError>;
}

/// The fleet steps the binary wires (#12289 AC1): neither runs.
#[derive(Debug, Clone, Copy, Default)]
pub struct DryRunFleet;

impl FleetControl for DryRunFleet {
    fn live(&self) -> bool {
        false
    }

    fn kill_server(&self, _socket: &str) -> Result<i32, SessionError> {
        Err(SessionError::Tmux {
            verb: "kill-server".to_owned(),
            detail: "dry run: the server is not killed".to_owned(),
        })
    }

    fn resume(&self, _session: &str) -> Result<String, SessionError> {
        Err(SessionError::Tmux {
            verb: "resume".to_owned(),
            detail: "dry run: no session is resumed".to_owned(),
        })
    }
}

/// The tmux verbs the session ports read with; every other verb is refused.
// #12289: `display` (session-relaunch) and `display-message` (fleet-restart)
// read a pane's command, the socket path and pids.
const READ_VERBS: [&str; 4] = [
    "capture-pane",
    "list-sessions",
    "display",
    "display-message",
];

/// The verb of a tmux argv: the first word after an optional `-S <socket>`.
pub(crate) fn verb_of<'a>(args: &[&'a str]) -> &'a str {
    match args {
        ["-S", _, verb, ..] => verb,
        [verb, ..] => verb,
        [] => "",
    }
}

/// True when `verb` is one of the session reads.
pub(crate) fn is_read_verb(verb: &str) -> bool {
    READ_VERBS.contains(&verb)
}

/// Refuses a tmux verb that is not one of the session reads.
///
/// Why: #12289 AC1: an allow-list, so `send-keys`, its alias `send`,
/// `kill-server`, and any other writing verb cannot reach a pane through
/// the read path.
/// What: `Ok` for the [`READ_VERBS`], else [`SessionError::Tmux`] naming
/// the verb.
/// Test: `only_the_read_verbs_pass`.
fn refuse_unless_read_verb(verb: &str) -> Result<(), SessionError> {
    if READ_VERBS.contains(&verb) {
        return Ok(());
    }
    Err(SessionError::Tmux {
        verb: verb.to_owned(),
        detail: format!("refused: {verb} is not a session read"),
    })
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
        let verb = verb_of(args).to_owned();
        // #12289 AC1: the read path never carries keys into a pane.
        refuse_unless_read_verb(&verb)?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_read_verbs_pass() {
        for verb in READ_VERBS {
            assert!(refuse_unless_read_verb(verb).is_ok(), "{verb}");
        }
        assert_eq!(verb_of(&["-S", "/x", "display", "-p"]), "display");
        assert_eq!(verb_of(&["display-message", "-p"]), "display-message");
        for verb in [
            "send-keys",
            "send",
            "kill-server",
            "rename-window",
            "paste-buffer",
            "",
        ] {
            let err = refuse_unless_read_verb(verb).unwrap_err().to_string();
            assert_eq!(
                err,
                format!("tmux {verb}: refused: {verb} is not a session read")
            );
        }
    }
}
