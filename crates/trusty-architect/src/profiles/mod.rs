//! CLI auth profiles per tool, owner and project: the port of `cli_profiles.py` and `cli-profile.py` (#12285).
//!
//! Why: the Architect runs each project CLI (gh, neon, vercel, gcloud, aws)
//! under the account its project or owner maps to, without reading a
//! credential; logins stay user-run.
//! What: [`Profiles`] is the table file; [`identify`] / [`resolve`] pick the
//! profile per tool (project, then owner, then the tool default);
//! [`status`] runs the read-only checks; [`SnapshotCache`] is the dashboard
//! body; [`cli::run`] is the script's command line. Every child process goes
//! through the [`Runner`] seam. The projects roots and `$HOME` are caller
//! inputs, never constants (#12277).
//! Test: `tests/profiles_parity.rs`.

pub mod cli;
mod data;
pub(crate) mod odict;
mod resolve;
mod status;

use std::process::Command;
use std::time::Duration;

pub use data::{Profiles, Selector, expand_user};
pub use resolve::{Ident, Pick, identify, remote_owner, resolve};
pub use status::{CHECK_TIMEOUT, Row, SnapshotArgs, SnapshotCache, check_profile, status};

use crate::process::{RunFailure, run_bounded};

/// A usage or data error (fixed text, never a credential), or an OS error.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProfileError {
    /// `ProfileError`: the CLI prints `cli-profile: <text>` and exits 2.
    #[error("{0}")]
    Usage(String),
    /// An uncaught `OSError`: its text, exit 1.
    #[error("{0}")]
    Os(String),
}

/// What one bounded child run produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunReply {
    /// It exited (a signal reads as `-signal`, as Python's `returncode`).
    Done {
        /// Exit code.
        code: i32,
        /// Standard output.
        stdout: String,
        /// Standard error.
        stderr: String,
    },
    /// The binary is not installed (`FileNotFoundError`).
    NotFound,
    /// The bound passed; the child was killed (`TimeoutExpired`).
    TimedOut,
    /// It could not start for another reason.
    Failed(String),
}

/// The process seam: every git call and auth check runs through one.
pub trait Runner: Sync {
    /// Runs `argv` with `env` as the whole environment (`None`: inherit), bounded by `timeout`.
    fn run(&self, argv: &[String], env: Option<&[(String, String)]>, timeout: Duration)
    -> RunReply;
}

/// The real runner: [`run_bounded`], stdin closed.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemRunner;

impl Runner for SystemRunner {
    fn run(
        &self,
        argv: &[String],
        env: Option<&[(String, String)]>,
        timeout: Duration,
    ) -> RunReply {
        let Some((prog, args)) = argv.split_first() else {
            return RunReply::Failed("empty argv".to_owned());
        };
        let mut cmd = Command::new(prog);
        cmd.args(args);
        if let Some(env) = env {
            cmd.env_clear().envs(env.iter().map(|(k, v)| (k, v)));
        }
        match run_bounded(cmd, timeout) {
            Ok(f) => {
                use std::os::unix::process::ExitStatusExt;
                let code = f
                    .status
                    .code()
                    .or_else(|| f.status.signal().map(|s| -s))
                    .unwrap_or(-1);
                RunReply::Done {
                    code,
                    stdout: String::from_utf8_lossy(&f.stdout).into_owned(),
                    stderr: String::from_utf8_lossy(&f.stderr).into_owned(),
                }
            }
            Err(RunFailure::Spawn(e)) if e.kind() == std::io::ErrorKind::NotFound => {
                RunReply::NotFound
            }
            Err(RunFailure::Timeout) => RunReply::TimedOut,
            Err(RunFailure::Spawn(e) | RunFailure::Wait(e)) => RunReply::Failed(e.to_string()),
        }
    }
}
