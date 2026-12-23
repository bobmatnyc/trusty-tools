//! Bounded, non-interactive git for skill sources (#10184).
//!
//! Why: session prep syncs sources inline, so a git call that prompts on the
//! terminal or stalls on a dead remote would hang every session spawn.
//! What: [`SourceGitBackend`] runs each git invocation with prompts off for
//! git, ssh and credential helpers, an ssh connect timeout, an HTTP low-speed
//! abort, stdin closed, and a hard wall-clock deadline after which it kills
//! the one `git` process it spawned. A timeout is an ordinary git error.
//! Test: `a_stalled_git_call_is_killed_at_the_deadline`,
//! `source_git_env_is_non_interactive`, `sync_via_a_local_bare_repo`.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use crate::provisioner::workspace::{GitBackend, ProvisionError};

/// Hard deadline for one git invocation made by a skill-source sync.
pub const GIT_DEADLINE: Duration = Duration::from_secs(120);
/// How often the deadline loop checks whether git exited.
const POLL: Duration = Duration::from_millis(25);

/// Environment every skill-source git call runs with.
///
/// What: `GIT_TERMINAL_PROMPT=0` and an empty `GIT_ASKPASS` (which also
/// overrides `core.askPass` and `SSH_ASKPASS`) stop git asking for a
/// credential; `BatchMode` stops ssh asking for a password, passphrase or
/// host-key confirmation and `ConnectTimeout` bounds its connect; the HTTP
/// low-speed pair aborts a transfer under 1 KiB/s for 30 s;
/// `GCM_INTERACTIVE=never` keeps Git Credential Manager from opening a
/// window; `GIT_ALLOW_PROTOCOL` keeps the validated transports only.
/// Test: `source_git_env_is_non_interactive`.
pub fn source_git_env() -> Vec<(&'static str, &'static str)> {
    vec![
        ("GIT_TERMINAL_PROMPT", "0"),
        ("GIT_ASKPASS", ""),
        ("SSH_ASKPASS_REQUIRE", "never"),
        ("GCM_INTERACTIVE", "never"),
        (
            "GIT_SSH_COMMAND",
            "ssh -o BatchMode=yes -o ConnectTimeout=20",
        ),
        ("GIT_HTTP_LOW_SPEED_LIMIT", "1024"),
        ("GIT_HTTP_LOW_SPEED_TIME", "30"),
        ("GIT_ALLOW_PROTOCOL", "https:ssh:file"),
    ]
}

/// The git backend every skill-source sync uses.
///
/// Why: the shared [`crate::provisioner::workspace::RealGitBackend`] has no
/// deadline, and its callers (catalog sync) want none.
/// What: shallow clone, fetch-and-reset, origin URL and `HEAD` lookups, each
/// run through [`SourceGitBackend::run`].
/// Test: `a_stalled_git_call_is_killed_at_the_deadline`,
/// `sync_via_a_local_bare_repo`.
#[derive(Debug, Clone)]
pub struct SourceGitBackend {
    deadline: Duration,
}

impl SourceGitBackend {
    /// A backend whose every git invocation is killed after `deadline`.
    pub fn new(deadline: Duration) -> Self {
        Self { deadline }
    }

    /// Run `git <args>` under the deadline; `Ok(stdout)` on a zero exit.
    ///
    /// What: stdout and stderr drain on their own threads, so a full pipe
    /// cannot stall git and a grandchild (ssh, a remote helper) that keeps a
    /// pipe open cannot stall this call. At the deadline the spawned `git`
    /// process, and only that process, is killed and reaped.
    /// Test: `a_stalled_git_call_is_killed_at_the_deadline`.
    fn run(&self, args: &[&str], cwd: Option<&Path>) -> Result<String, ProvisionError> {
        let what = args.first().copied().unwrap_or("git");
        let mut cmd: Command = trusty_common::git::command();
        cmd.envs(source_git_env())
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(dir) = cwd {
            cmd.current_dir(dir);
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| ProvisionError::Git(format!("git {what} exec failed: {e}")))?;
        let stdout = drain(child.stdout.take());
        let stderr = drain(child.stderr.take());
        let start = Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if start.elapsed() >= self.deadline {
                // #10184: kill only the pid this call spawned, then reap it.
                let _ = child.kill();
                let _ = child.wait();
                return Err(ProvisionError::Git(format!(
                    "git {what} timed out after {}s and was stopped",
                    self.deadline.as_secs()
                )));
            }
            std::thread::sleep(POLL);
        };
        let grace = self.deadline.saturating_sub(start.elapsed()).max(POLL);
        if status.success() {
            return stdout.recv_timeout(grace).map_err(|_| {
                ProvisionError::Git(format!("git {what} output stayed open past the deadline"))
            });
        }
        let err = stderr.recv_timeout(grace).unwrap_or_default();
        Err(ProvisionError::Git(format!(
            "git {what} failed: {}",
            err.trim()
        )))
    }
}

/// Read a child pipe to its end on a detached thread.
fn drain<R: Read + Send + 'static>(pipe: Option<R>) -> mpsc::Receiver<String> {
    let (tx, rx) = mpsc::channel();
    if let Some(mut pipe) = pipe {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = pipe.read_to_end(&mut buf);
            let _ = tx.send(String::from_utf8_lossy(&buf).into_owned());
        });
    }
    rx
}

impl GitBackend for SourceGitBackend {
    fn clone_repo(&self, url: &str, git_ref: &str, dir: &Path) -> Result<(), ProvisionError> {
        let dir_s = dir.to_string_lossy();
        let mut args = vec!["clone", "--depth", "1"];
        if !git_ref.trim().is_empty() {
            args.extend(["--branch", git_ref]);
        }
        args.extend(["--", url, &dir_s]);
        self.run(&args, dir.parent()).map(drop)
    }

    fn is_git_repo(&self, dir: &Path) -> bool {
        let dot_git = dir.join(".git");
        dot_git.is_dir() || dot_git.is_file()
    }

    fn remote_url(&self, dir: &Path) -> Result<String, ProvisionError> {
        let dir_s = dir.to_string_lossy();
        self.run(&["-C", &dir_s, "remote", "get-url", "origin"], None)
            .map(|s| s.trim().to_owned())
    }

    fn fetch_and_reset(&self, dir: &Path, git_ref: &str) -> Result<(), ProvisionError> {
        let dir_s = dir.to_string_lossy();
        self.run(
            &["-C", &dir_s, "fetch", "--depth", "1", "origin", git_ref],
            None,
        )?;
        self.run(&["-C", &dir_s, "reset", "--hard", "FETCH_HEAD"], None)
            .map(drop)
    }

    fn head_commit(&self, dir: &Path) -> Result<String, ProvisionError> {
        let dir_s = dir.to_string_lossy();
        self.run(&["-C", &dir_s, "rev-parse", "HEAD"], None)
            .map(|s| s.trim().to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::source_git_env;

    #[test]
    fn source_git_env_is_non_interactive() {
        let env: std::collections::HashMap<_, _> = source_git_env().into_iter().collect();
        assert_eq!(env["GIT_TERMINAL_PROMPT"], "0");
        assert_eq!(
            env["GIT_ASKPASS"], "",
            "an empty askpass disables every prompt helper"
        );
        let ssh = env["GIT_SSH_COMMAND"];
        assert!(
            ssh.contains("BatchMode=yes") && ssh.contains("ConnectTimeout="),
            "{ssh}"
        );
        assert!(env.contains_key("GIT_HTTP_LOW_SPEED_LIMIT"));
        assert!(env.contains_key("GIT_HTTP_LOW_SPEED_TIME"));
    }
}
