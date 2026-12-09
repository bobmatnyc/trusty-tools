//! The secrets client: the port of `db-ro.py` and `secret-run.py` (#12295 W3f-1).
//!
//! Why: the Architect queries a project database and runs measurement
//! scripts that need a credential without ever reading the credential
//! itself; the value lives only in a child process's environment.
//! What: [`dbro`] is `db-ro.py` (one read-only statement through `psql`,
//! `whereis`, and `exec` under a read-only URL); [`secret_run`] is
//! `secret-run.py` (one command with secrets in its environment, output
//! scrubbed). Every child process goes through the [`Proc`] seam.
//!
//! Departures (each also in the README and the changelog fragment):
//! - SECURITY (#12295, HOLD D78): the port never reads the Keychain. The
//!   script's `secrets` source ran `tm secrets list` and
//!   `security find-generic-password`; the port runs the command named by
//!   `ARCHITECT_SECRET_CMD` as `<cmd> <project path> <key>` and reads the
//!   value from its stdout. Unset, the `secrets` source refuses (exit 2).
//!   The command's stderr is never forwarded, so a value it prints there
//!   cannot reach the caller. [`secret_command`].
//! - A process that fails to start for a reason other than "not found"
//!   refuses with exit 2 and a fixed text, where the script raised a
//!   traceback.
//! - See [`dbro`] and [`secret_run`] for the per-script departures.
//!
//! Test: `tests/dbro_parity.rs`, `tests/dbro_fail_closed.rs`,
//! `tests/secret_run_parity.rs`, `tests/secret_run_fail_closed.rs`.

pub mod dbro;
mod dbro_guard;
mod dbro_source;
mod dbro_url;
mod proc;
pub mod secret_run;

use std::path::{Path, PathBuf};
use std::time::Duration;

pub use proc::{Call, Proc, Reply, SystemProc};

/// The env var naming the secret backend command (HOLD D78).
pub const SECRET_CMD: &str = "ARCHITECT_SECRET_CMD";

/// How long the secret backend command may run (the script's `TIMEOUT_S`).
pub const SECRET_TIMEOUT: Duration = Duration::from_secs(60);

/// What one run reads from its surroundings.
pub struct Options<'a> {
    /// The process environment, handed to every child.
    pub environ: Vec<(String, String)>,
    /// The working directory (`os.getcwd()`).
    pub cwd: PathBuf,
    /// The Architect checkout, when found (the CLI profile table lives under it).
    pub checkout: Option<PathBuf>,
    /// The process seam.
    pub proc: &'a dyn Proc,
}

impl Options<'_> {
    /// One environment variable, `None` when unset.
    pub(crate) fn env(&self, k: &str) -> Option<&str> {
        self.environ
            .iter()
            .find(|(n, _)| n == k)
            .map(|(_, v)| v.as_str())
    }

    /// `os.path.realpath(p)` against [`Options::cwd`]; a path that does not
    /// resolve stays absolute and unresolved, as the non-strict realpath does.
    pub(crate) fn realpath(&self, p: &str) -> PathBuf {
        let abs = self.cwd.join(p);
        abs.canonicalize().unwrap_or(abs)
    }
}

/// Why: HOLD D78 bars the port from reading the Keychain; the value must come
/// from an operator-named command instead, and never be echoed.
/// What: runs `ARCHITECT_SECRET_CMD` (shell-split) with `<project> <key>`
/// appended, bounded by [`SECRET_TIMEOUT`]. `Ok(value)` is its
/// trimmed stdout (possibly empty); `Err` is a fixed text naming the key
/// only, never the command's output.
/// Test: `secret_command_failure_names_the_key_only`,
/// `dbro_secrets_source_refuses_without_the_command`.
pub(crate) fn secret_command(
    opts: &Options<'_>,
    project: &Path,
    key: &str,
) -> Result<String, String> {
    // #12295: HOLD D78, the Keychain path is replaced by an operator command.
    let raw = opts
        .env(SECRET_CMD)
        .filter(|v| !v.is_empty())
        .ok_or_else(|| {
            format!("the secrets source needs {SECRET_CMD} (the port reads no Keychain)")
        })?;
    let mut argv = crate::secondary::shell::split(raw).map_err(|e| format!("{SECRET_CMD}: {e}"))?;
    if argv.is_empty() {
        return Err(format!("{SECRET_CMD} is empty"));
    }
    argv.push(project.to_string_lossy().into_owned());
    argv.push(key.to_owned());
    let call = Call {
        argv: &argv,
        cwd: None,
        env: &opts.environ,
        input: None,
        null_stdin: true,
        group: false,
        timeout: SECRET_TIMEOUT,
    };
    match opts.proc.run(&call) {
        Reply::Done {
            code: 0, stdout, ..
        } => Ok(crate::pystr::strip(&stdout).to_owned()),
        Reply::Done { code, .. } => Err(format!(
            "the secret command failed for key {key} (exit {code})"
        )),
        Reply::NotFound => Err(format!("{SECRET_CMD}: {} not found", argv[0])),
        Reply::TimedOut { .. } => Err(format!("the secret command timed out for key {key}")),
        Reply::Failed(_) | Reply::NotExecutable => {
            Err(format!("{SECRET_CMD}: {} could not start", argv[0]))
        }
    }
}
