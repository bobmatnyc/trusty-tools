//! The reads the control verbs make outside tmux, and the bridge that hands
//! the `rc-lib.sh` port a tmux split into reads and keys (#12289, W3a-2).
//!
//! Why: `session-relaunch.sh`, `self-clear.sh` and `fleet-restart.sh` call
//! `python3`, `datg.py`, `architect-idle.py`, `turn-active.py`, `ps`,
//! `pgrep`, `kill -0` and `id -u`. The parity tests replace every one of
//! them, so none reaches a real process.
//! What: [`Host`] is that seam and `LiveHost` its real implementation.
//! `Bridge` is an [`RcTmux`] that sends each read through [`SessionTmux`]
//! and every other verb through [`PaneSender`], so the reused `rc-lib.sh`
//! steps cannot bypass the dry-run sender (AC1).
//! Test: `tests/session_control_parity.rs` (every golden's argv runs through
//! the bridge).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use super::idle::{check, newest_transcript};
use super::{PaneSender, SessionError, SessionTmux, is_read_verb, verb_of};
use crate::Clock;
use crate::classify::parse_pane;
use crate::process::run_bounded;
use crate::rc::{RcError, RcTmux, Via};

/// How long one helper process may run before it is killed.
const HELPER_TIMEOUT: Duration = Duration::from_secs(120);

/// The non-tmux reads of the control verbs.
///
/// Why: each is a process the scripts start; a fake answers them in tests.
/// What: one method per command, answering what the script reads of it.
/// Test: `tests/session_control_parity.rs`.
pub trait Host {
    /// `$$`: this process's id.
    fn pid(&self) -> u32;
    /// `kill -0 <pid>` exit 0: a process with that id can be signalled.
    fn alive(&self, pid: &str) -> bool;
    /// `python3 <script> <args>`: `(exit code, stdout, stderr)`.
    ///
    /// # Errors
    /// The reason when the interpreter cannot start or times out.
    fn python(&self, script: &Path, args: &[&str]) -> Result<(i32, String, String), String>;
    /// `datg.py <args>` (stdout only, stderr dropped): `(exit code, stdout)`.
    fn datg(&self, args: &[&str]) -> (i32, String);
    /// `architect-idle.py >/dev/null`: its exit code.
    fn architect_idle(&self) -> i32;
    /// `turn-active.py <<<"$cap"`: its exit code.
    fn turn_active(&self, capture: &str) -> i32;
    /// `ps -o pri= -p <pid> 2>/dev/null`, trailing newlines removed.
    fn ps_pri(&self, pid: &str) -> String;
    /// `pgrep -f <pattern> | head -1`, trailing newlines removed.
    fn pgrep_first(&self, pattern: &str) -> String;
    /// `id -u`.
    fn uid(&self) -> u32;
}

/// The real [`Host`]: bounded child processes, the in-process ledger port
/// for `datg.py`, and the W3a-1 ports for the two idle checks.
pub(crate) struct LiveHost<'a> {
    pub(crate) checkout: Option<&'a Path>,
    pub(crate) home: &'a Path,
    pub(crate) env: &'a dyn Fn(&str) -> Option<String>,
    pub(crate) clock: &'a dyn Clock,
}

/// A child's stdout as a shell `$(...)` reads it.
fn chomp(out: &[u8]) -> String {
    String::from_utf8_lossy(out)
        .trim_end_matches('\n')
        .to_owned()
}

/// Runs `program args`; stdout, or `""` when it cannot run.
fn read_cmd(program: &str, args: &[&str]) -> String {
    let mut cmd = Command::new(program);
    cmd.args(args);
    run_bounded(cmd, HELPER_TIMEOUT).map_or_else(|_| String::new(), |f| chomp(&f.stdout))
}

impl Host for LiveHost<'_> {
    fn pid(&self) -> u32 {
        std::process::id()
    }

    fn alive(&self, pid: &str) -> bool {
        let Ok(pid) = pid.parse::<libc::pid_t>() else {
            return false;
        };
        // SAFETY: signal 0 only checks that the process can be signalled;
        // bash's `kill -0` fails on EPERM too, so only 0 is alive.
        unsafe { libc::kill(pid, 0) == 0 }
    }

    fn python(&self, script: &Path, args: &[&str]) -> Result<(i32, String, String), String> {
        // The poller's interpreter setting (`ARCHITECT_PYTHON`), else python3.
        let py = (self.env)("ARCHITECT_PYTHON")
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "python3".to_owned());
        let mut cmd = Command::new(py);
        cmd.arg(script).args(args);
        let f = run_bounded(cmd, HELPER_TIMEOUT).map_err(|e| format!("{e:?}"))?;
        let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
        Ok((
            f.status.code().unwrap_or(1),
            text(&f.stdout),
            text(&f.stderr),
        ))
    }

    fn datg(&self, args: &[&str]) -> (i32, String) {
        let argv: Vec<String> = std::iter::once("datg")
            .chain(args.iter().copied())
            .map(str::to_owned)
            .collect();
        let out = crate::il::run(
            &argv,
            &String::new,
            &crate::il::Env::from_process(),
            self.clock,
        );
        (out.code, out.stdout)
    }

    fn architect_idle(&self) -> i32 {
        let Some(root) = self.checkout else {
            return 1;
        };
        let dir = match crate::install_paths::config_dir(self.home, self.env) {
            Ok(c) => crate::self_ctx::default_dir(&c.path, &root.to_string_lossy()),
            Err(_) => return 1,
        };
        match newest_transcript(&dir) {
            Ok(Some(p)) => check(&p, self.clock.now_unix()).map_or(1, |(code, _)| code),
            Ok(None) => 2,
            Err(_) => 1,
        }
    }

    fn turn_active(&self, capture: &str) -> i32 {
        // `<<<` adds one newline; the W3a-1 port's reading (0 running, 10 idle).
        if parse_pane(&format!("{capture}\n")).turn_active {
            0
        } else {
            10
        }
    }

    fn ps_pri(&self, pid: &str) -> String {
        read_cmd("ps", &["-o", "pri=", "-p", pid])
    }

    fn pgrep_first(&self, pattern: &str) -> String {
        let all = read_cmd("pgrep", &["-f", pattern]);
        all.split('\n').next().unwrap_or_default().to_owned()
    }

    fn uid(&self) -> u32 {
        // SAFETY: getuid has no preconditions and cannot fail.
        unsafe { libc::getuid() }
    }
}

/// An [`RcTmux`] over a [`SessionTmux`] for reads and a [`PaneSender`] for
/// every other verb; `-S <socket>` goes into the argv the script would run.
pub(crate) struct Bridge<'a> {
    pub(crate) reads: &'a dyn SessionTmux,
    pub(crate) sender: &'a dyn PaneSender,
    /// The socket of the scripts' own tmux calls ([`Via::Raw`]).
    pub(crate) raw: Option<String>,
    /// The socket of `rc-lib.sh` and `input-state.py` ([`Via::Lib`]).
    pub(crate) lib: Option<String>,
}

impl Bridge<'_> {
    /// `args` after `-S <socket>` for `via`, when that path has one.
    pub(crate) fn argv<'s>(&'s self, via: Via, args: &[&'s str]) -> Vec<&'s str> {
        let sock = match via {
            Via::Raw => self.raw.as_deref(),
            Via::Lib => self.lib.as_deref(),
        };
        let mut full: Vec<&str> = sock.map_or_else(Vec::new, |s| vec!["-S", s]);
        full.extend_from_slice(args);
        full
    }

    /// One call on `via`: a read, or keys through the sender.
    pub(crate) fn call(&self, via: Via, args: &[&str]) -> Result<(i32, Vec<u8>), SessionError> {
        let full = self.argv(via, args);
        if is_read_verb(verb_of(&full)) {
            self.reads.read(&full)
        } else {
            self.sender.send(&full).map(|c| (c, Vec::new()))
        }
    }

    /// A read's stdout as `$(...)` reads it.
    pub(crate) fn text(&self, via: Via, args: &[&str]) -> Result<String, SessionError> {
        Ok(chomp(&self.call(via, args)?.1))
    }
}

impl RcTmux for Bridge<'_> {
    fn tmux(&self, via: Via, args: &[&str]) -> Result<(i32, Vec<u8>), RcError> {
        self.call(via, args).map_err(|e| match e {
            SessionError::Tmux { verb, detail } => RcError::Tmux { verb, detail },
        })
    }
}

/// `<checkout>/scripts/<name>`.
pub(crate) fn script(root: &Path, name: &str) -> PathBuf {
    root.join("scripts").join(name)
}
