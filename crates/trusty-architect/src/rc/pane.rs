//! The rc ports' tmux seam and one session's pane (#12281).
//!
//! Why: the scripts reach tmux two ways: `rc-lib.sh`'s `_rc_tmux` and
//! `input-state.py` add `-S $TMUX_SOCKET`, the scripts' own calls do not.
//! The port keeps that split visible ([`Via`]) so a test can pin it.
//! What: [`RcTmux`] is one tmux call; `LiveTmux` runs the real binary through
//! [`TmuxCli`] (fixed directory list, 10 s bound); `Pane` builds every call
//! on an [`ExactTarget`]; [`box_line`] is `input-state.py`'s printed line.
//! Test: `the_box_line_is_input_state_py_output`,
//! `a_missing_tmux_fails_every_call`.

use std::path::PathBuf;

use super::RcError;
use crate::input::{InputState, classify_turn};
use crate::questions::{ExactTarget, QuestionsError, Socket, TmuxCli};

/// Which of the scripts' two tmux paths a call takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Via {
    /// The scripts' own `tmux ...`: never a socket.
    Raw,
    /// `rc-lib.sh`'s `_rc_tmux` and `input-state.py`: `-S $TMUX_SOCKET` when set.
    Lib,
}

/// One tmux call for the rc ports.
///
/// Why: the seam the parity tests replace with a scripted fake.
/// What: runs `args` (after `-S <socket>` for a [`Via::Lib`] call when
/// `TMUX_SOCKET` is set) and answers `(exit code, stdout)`.
/// Test: `tests/rc_parity.rs`.
pub trait RcTmux {
    /// Runs one call.
    ///
    /// # Errors
    /// [`RcError::Tmux`] when tmux cannot start, times out, or is killed.
    fn tmux(&self, via: Via, args: &[&str]) -> Result<(i32, Vec<u8>), RcError>;
}

/// The real tmux: `raw` with no socket, `lib` on `TMUX_SOCKET` when set.
pub(crate) struct LiveTmux {
    raw: TmuxCli,
    lib: TmuxCli,
}

impl LiveTmux {
    /// `program`, with `socket` (a set, non-empty `TMUX_SOCKET`) on the lib calls.
    pub(crate) fn new(program: impl Into<PathBuf>, socket: Option<String>) -> Self {
        let program = program.into();
        let lib = match socket.filter(|s| !s.is_empty()) {
            Some(s) => TmuxCli::private(program.clone(), Socket::Path(s.into())),
            None => TmuxCli::at(program.clone()),
        };
        Self {
            raw: TmuxCli::at(program),
            lib,
        }
    }
}

impl RcTmux for LiveTmux {
    fn tmux(&self, via: Via, args: &[&str]) -> Result<(i32, Vec<u8>), RcError> {
        let cli = match via {
            Via::Raw => &self.raw,
            Via::Lib => &self.lib,
        };
        // #14264: leave copy mode in the same call; the goldens keep the script's argv.
        let argv = crate::tmux::leave_copy_mode_first(args);
        let argv: Vec<&str> = argv.iter().map(AsRef::as_ref).collect();
        cli.call_bytes(&argv).map_err(|e| match e {
            QuestionsError::Tmux { detail, .. } => RcError::Tmux {
                verb: args.first().copied().unwrap_or_default().to_owned(),
                detail,
            },
            other => RcError::Tmux {
                verb: args.first().copied().unwrap_or_default().to_owned(),
                detail: other.to_string(),
            },
        })
    }
}

/// Stands in for tmux when no binary was found: every call fails.
pub(crate) struct NoTmux(pub(crate) String);

impl RcTmux for NoTmux {
    fn tmux(&self, _via: Via, args: &[&str]) -> Result<(i32, Vec<u8>), RcError> {
        Err(RcError::Tmux {
            verb: args.first().copied().unwrap_or_default().to_owned(),
            detail: self.0.clone(),
        })
    }
}

/// `input-state.py <pane>`'s line less the pane: `<state> | <text[:100]>`,
/// or `no-prompt |`.
pub(crate) fn box_line(capture: &str) -> String {
    // #12433: the one `classify_turn` port, shared with the `input-state` verb.
    let (state, text) = classify_turn(capture);
    if state == InputState::NoPrompt {
        return "no-prompt |".to_owned();
    }
    let shown: String = text.chars().take(100).collect();
    format!("{state} | {shown}")
}

/// One session's pane: [`ExactTarget::session`] for `has-session`, `=<s>:` for the rest.
pub(crate) struct Pane<'a> {
    tmux: &'a dyn RcTmux,
    session: ExactTarget,
    window: ExactTarget,
}

/// A shell `$(...)`: stdout as text, trailing newlines removed.
fn text(out: &[u8]) -> String {
    String::from_utf8_lossy(out)
        .trim_end_matches('\n')
        .to_owned()
}

impl<'a> Pane<'a> {
    pub(crate) fn new(tmux: &'a dyn RcTmux, name: &str) -> Self {
        Self {
            tmux,
            session: ExactTarget::session(name),
            window: ExactTarget::active_window(name),
        }
    }

    /// `tmux has-session -t =<s>`: true on exit 0.
    pub(crate) fn has_session(&self) -> Result<bool, RcError> {
        let args = ["has-session", "-t", self.session.as_target()];
        Ok(self.tmux.tmux(Via::Raw, &args)?.0 == 0)
    }

    /// `tmux display -p -t =<s>: '#{pane_current_command}'`.
    pub(crate) fn foreground(&self) -> Result<String, RcError> {
        let t = self.window.as_target();
        let args = ["display", "-p", "-t", t, "#{pane_current_command}"];
        Ok(text(&self.tmux.tmux(Via::Raw, &args)?.1))
    }

    /// `tmux capture-pane -t =<s>: -p`: the visible screen.
    pub(crate) fn screen(&self) -> Result<String, RcError> {
        let args = ["capture-pane", "-t", self.window.as_target(), "-p"];
        Ok(text(&self.tmux.tmux(Via::Raw, &args)?.1))
    }

    /// `tmux rename-window -t =<s>: <s>`; its exit code is ignored.
    pub(crate) fn rename_window(&self, name: &str) -> Result<(), RcError> {
        let args = ["rename-window", "-t", self.window.as_target(), name];
        self.tmux.tmux(Via::Raw, &args).map(drop)
    }

    /// `_rc_cap`: the joined screen with 200 lines of history, as piped.
    pub(crate) fn cap(&self) -> Result<String, RcError> {
        let t = self.window.as_target();
        let args = ["capture-pane", "-t", t, "-p", "-J", "-S", "-200"];
        Ok(String::from_utf8_lossy(&self.tmux.tmux(Via::Lib, &args)?.1).into_owned())
    }

    /// `_rc_box`: `input-state.py`'s line less the pane. A failed capture is
    /// `missing |`; one that is not UTF-8 crashes the script, so it reads as
    /// empty text.
    pub(crate) fn box_line(&self) -> Result<String, RcError> {
        let args = ["capture-pane", "-t", self.window.as_target(), "-p", "-e"];
        let (code, out) = self.tmux.tmux(Via::Lib, &args)?;
        if code != 0 {
            return Ok("missing |".to_owned());
        }
        Ok(std::str::from_utf8(&out).map_or_else(|_| String::new(), box_line))
    }

    /// `_rc_tmux send-keys -t =<s>: -l <text>`.
    pub(crate) fn type_text(&self, keys: &str) -> Result<(), RcError> {
        let args = ["send-keys", "-t", self.window.as_target(), "-l", keys];
        self.tmux.tmux(Via::Lib, &args).map(drop)
    }

    /// `_rc_tmux send-keys -t =<s>: <key>`: true when tmux accepted it (exit 0).
    pub(crate) fn press(&self, key: &str) -> Result<bool, RcError> {
        let args = ["send-keys", "-t", self.window.as_target(), key];
        Ok(self.tmux.tmux(Via::Lib, &args)?.0 == 0)
    }

    /// Why: #12281: once keys are sent, a failure must not leave the pane
    /// changed; the scripts reach their C-u or Escape because a failed
    /// capture reads as empty.
    /// What: runs `steps`; on an error, presses `key` best-effort (its own
    /// error dropped) and returns the original error unchanged.
    /// Test: `a_failure_after_keys_were_sent_cleans_up_the_pane`.
    pub(crate) fn or_press<T>(
        &self,
        key: &str,
        steps: impl FnOnce() -> Result<T, RcError>,
    ) -> Result<T, RcError> {
        steps().inspect_err(|_| drop(self.press(key)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_box_line_is_input_state_py_output() {
        let rule = "────";
        assert_eq!(box_line(&format!("x\n{rule}\n❯ \n{rule}\n")), "empty | ");
        assert_eq!(box_line(&format!("{rule}\n❯ hi\n{rule}\n")), "typed | hi");
        let busy = format!("✶ Thinking… (3s)\n{rule}\n❯ \n{rule}\n");
        assert_eq!(box_line(&busy), "busy | ");
        assert_eq!(box_line("no prompt\n"), "no-prompt |");
        let long = format!("❯ {}\n", "é".repeat(150));
        assert_eq!(box_line(&long), format!("typed | {}", "é".repeat(100)));
    }

    /// Records every call's argv; every call answers exit 0.
    struct Recorder(std::cell::RefCell<Vec<String>>);

    impl RcTmux for Recorder {
        fn tmux(&self, _via: Via, args: &[&str]) -> Result<(i32, Vec<u8>), RcError> {
            self.0.borrow_mut().push(args.join(" "));
            Ok((0, Vec::new()))
        }
    }

    /// #13643: `Pane::new` (rc, `session::fleet`, `session::self_clear`)
    /// probes a dotted fleet name as `=<name>:`, the form tmux 3.7 reads as
    /// that session; a name that prefixes it stays the exact `=<name>`.
    #[test]
    fn pane_has_session_targets_a_dotted_name_exactly_13643() -> Result<(), RcError> {
        let rec = Recorder(std::cell::RefCell::new(Vec::new()));
        assert!(Pane::new(&rec, "tm-x.y").has_session()?);
        assert!(Pane::new(&rec, "tm-x").has_session()?);
        assert_eq!(
            *rec.0.borrow(),
            ["has-session -t =tm-x.y:", "has-session -t =tm-x"]
        );
        Ok(())
    }

    #[test]
    fn a_missing_tmux_fails_every_call() {
        let live = LiveTmux::new("/nonexistent/rc-test/tmux", Some("/tmp/x".into()));
        let pane = Pane::new(&live, "tm-demo-01");
        assert!(matches!(pane.has_session(), Err(RcError::Tmux { .. })));
        assert!(matches!(pane.cap(), Err(RcError::Tmux { .. })));
        let none = NoTmux("no tmux".into());
        let err = Pane::new(&none, "tm-demo-01").has_session();
        assert!(matches!(err, Err(RcError::Tmux { ref verb, .. }) if verb == "has-session"));
    }
}
