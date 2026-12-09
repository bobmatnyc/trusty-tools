//! The two writers the add and remind ports call: the `datg` ledger command and `dashboard-db` (#12029 P2i).
//!
//! Why: the frozen scripts spawn `datg.py` (`_run`), import its
//! `load_state` and `write_ops_ev`, and spawn `dashboard-db.py`. The port
//! runs `datg` from `PATH` for all three ledger calls and `dashboard-db`'s
//! code in process (architect rulings Q2, Q3). Behind a trait, the
//! error-arm tests stage each failure, and the replay scripts every answer
//! and prints every call.
//! What: [`Ledger`] (one `datg` call: argv after the program, optional
//! stdin) with [`PathDatg`] (a bounded spawn, 60 s, `datg` looked up on
//! `PATH`); [`DashDb`] with [`InProcessDb`] (`pydb::run` with
//! `DASHBOARD_ROOT` set, the same `flock` and writer class); [`err_text`]
//! (`_run`'s message), [`ledger_error`], [`load_state`] (`datg --project
//! <il> show`) and [`write_ops`] (`datg --project <il> batch`, the ops on
//! stdin as one all-or-nothing write).
//! Test: `datg_runs_from_path_end_to_end`,
//! `dashboard_add_recordings_replay_clean_against_the_port`.

use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use crate::clock::Clock;
use crate::process::{RunFailure, run_bounded_input};
use crate::pyjson_load::{PyValue, loads};
use crate::pystr::{py_repr, splitlines, strip};
use crate::pyval::dumps;

/// `_run`'s `timeout=60`.
pub const DATG_TIMEOUT: Duration = Duration::from_secs(60);

/// One finished call: exit code and raw output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Ran {
    pub(crate) rc: i32,
    pub(crate) stdout: String,
    pub(crate) stderr: String,
}

/// A ledger call that raised instead of finishing.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Fault {
    /// `datg.DatgError`: the ledger refused or its state cannot be read.
    #[error("{0}")]
    Datg(String),
    /// An `OSError`: `str(e)`.
    #[error("{0}")]
    Os(String),
    /// `subprocess.TimeoutExpired`: `str(e)`.
    #[error("{0}")]
    Timeout(String),
    /// Any other exception: `<Class>: <message>`.
    #[error("{0}")]
    Uncaught(String),
}

/// One `datg` call.
pub(crate) trait Ledger {
    /// Runs `datg <argv...>`, writing `stdin` when given.
    ///
    /// # Errors
    /// [`Fault::Os`] (spawn), [`Fault::Timeout`], or [`Fault::Uncaught`].
    fn call(&self, argv: &[String], stdin: Option<&str>) -> Result<Ran, Fault>;
}

/// `str(subprocess.TimeoutExpired(["datg", *argv], 60))`.
pub(crate) fn timeout_text(argv: &[String]) -> String {
    let list: Vec<String> = std::iter::once("datg")
        .chain(argv.iter().map(String::as_str))
        .map(py_repr)
        .collect();
    format!(
        "Command '[{}]' timed out after {} seconds",
        list.join(", "),
        DATG_TIMEOUT.as_secs()
    )
}

/// The live ledger: `datg` resolved on `PATH`.
// The dashboard server that builds it is not ported yet; the smoke test does.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) struct PathDatg {
    /// The `PATH` the lookup and the child use; `None` keeps the process's.
    pub(crate) path: Option<String>,
    /// The child's working directory.
    pub(crate) cwd: PathBuf,
}

impl Ledger for PathDatg {
    fn call(&self, argv: &[String], stdin: Option<&str>) -> Result<Ran, Fault> {
        let mut cmd = Command::new("datg");
        cmd.args(argv).current_dir(&self.cwd);
        if let Some(p) = &self.path {
            cmd.env("PATH", p);
        }
        let input = stdin.map(|s| s.as_bytes().to_vec());
        match run_bounded_input(cmd, input, DATG_TIMEOUT) {
            Ok(f) => Ok(Ran {
                rc: f.status.code().unwrap_or(1),
                stdout: crate::writers::universal_newlines(
                    String::from_utf8_lossy(&f.stdout).into_owned(),
                ),
                stderr: crate::writers::universal_newlines(
                    String::from_utf8_lossy(&f.stderr).into_owned(),
                ),
            }),
            Err(RunFailure::Spawn(e) | RunFailure::Wait(e)) => {
                Err(Fault::Os(crate::writers::errno_text(&e, "datg")))
            }
            Err(RunFailure::Timeout) => Err(Fault::Timeout(timeout_text(argv))),
        }
    }
}

/// `_run`'s message: the non-blank stderr lines not starting `warning:`,
/// joined by a space, at most 300 code points.
pub(crate) fn err_text(stderr: &str) -> String {
    let kept: Vec<&str> = splitlines(stderr)
        .into_iter()
        .filter(|l| !strip(l).is_empty() && !l.starts_with("warning:"))
        .collect();
    kept.join(" ").chars().take(300).collect()
}

/// `_datg`'s refusal text: [`err_text`] with the first `datg: ` removed, or
/// `the ledger refused the write`.
pub(crate) fn ledger_error(stderr: &str) -> String {
    let msg = err_text(stderr).replacen("datg: ", "", 1);
    if msg.is_empty() {
        "the ledger refused the write".into()
    } else {
        msg
    }
}

fn project(il: &str, verb: &str) -> Vec<String> {
    vec!["--project".into(), il.into(), verb.into()]
}

/// Why: `datg.load_state(il)`, read through the ledger command (ruling Q2).
/// What: `datg --project <il> show`; a non-zero exit is a [`Fault::Datg`]
/// with [`ledger_error`]'s text, stdout that is not JSON is
/// `datg show printed no state (<decode error>)`.
/// Test: `dashboard_add_recordings_replay_clean_against_the_port` (`cases-remind`).
///
/// # Errors
/// [`Fault`]: the ledger's refusal or the call's own failure.
pub(crate) fn load_state(l: &dyn Ledger, il: &str) -> Result<PyValue, Fault> {
    let ran = l.call(&project(il, "show"), None)?;
    if ran.rc != 0 {
        return Err(Fault::Datg(ledger_error(&ran.stderr)));
    }
    loads(&ran.stdout)
        .map_err(|e| Fault::Datg(format!("datg show printed no state ({})", e.py_str())))
}

/// Why: `datg.write_ops_ev(il, ops)`: the ops applied in one locked commit, all or nothing.
/// What: `datg --project <il> batch` with `json.dumps(ops)` on stdin.
/// Test: `snooze_is_one_batch_call`.
///
/// # Errors
/// [`Fault::Datg`] when `datg` exits non-zero, or the call's own failure.
pub(crate) fn write_ops(l: &dyn Ledger, il: &str, ops: &PyValue) -> Result<(), Fault> {
    let ran = l.call(&project(il, "batch"), Some(&dumps(ops, None, true)))?;
    if ran.rc != 0 {
        return Err(Fault::Datg(ledger_error(&ran.stderr)));
    }
    Ok(())
}

/// One `dashboard-db.py ARGS` run against the store at `root`.
pub(crate) trait DashDb {
    /// `_run(DB, args, env=dict(os.environ, DASHBOARD_ROOT=root))`.
    fn run(&self, root: &str, args: &[String]) -> Ran;
}

/// `dashboard-db`'s command line in this process (ruling Q3).
pub(crate) struct InProcessDb<'a> {
    /// The script's checkout (its schemas, config and counters).
    pub(crate) checkout: PathBuf,
    /// The working directory.
    pub(crate) cwd: PathBuf,
    /// The process environment.
    pub(crate) env: &'a dyn Fn(&str) -> Option<String>,
    /// `datetime.now`.
    pub(crate) clock: Arc<dyn Clock + Send + Sync>,
}

impl DashDb for InProcessDb<'_> {
    fn run(&self, root: &str, args: &[String]) -> Ran {
        let env = |k: &str| {
            if k == "DASHBOARD_ROOT" {
                Some(root.to_owned())
            } else {
                (self.env)(k)
            }
        };
        let o = crate::dashboard::pydb::Options {
            checkout: self.checkout.clone(),
            cwd: self.cwd.clone(),
            env: &env,
            clock: self.clock.clone(),
            datg: "datg".into(),
            kick: Arc::new(|| Ok(())),
            kick_timeout: crate::TMUX_TIMEOUT,
        };
        let out = crate::dashboard::pydb::run(args, &mut std::io::empty(), &o);
        Ran {
            rc: out.code,
            stdout: out.stdout,
            stderr: out.stderr,
        }
    }
}
