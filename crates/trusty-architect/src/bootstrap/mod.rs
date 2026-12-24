//! The port of the Architect bootstrap scripts (#12290 W3b-1): `hydrate.py`,
//! `init.sh`, `doctor.sh` and `architect-start.sh`.
//!
//! Why: the Architect's first-use setup and its "what changed" report move
//! to Rust before the Python cutover; the scripts stay until then.
//! What: [`hydrate`] is the fleet report (`trusty-architect-il-jobs hydrate`);
//! [`init`], [`doctor`] and [`start`] are the checkout setup, the
//! post-install check and the poller start (`trusty-architect-session init |
//! doctor | architect-start`). [`run_child`] runs one child the way the
//! scripts' `subprocess.run` and shell calls do.
//!
//! Departures from the scripts, each marked `// #12290:` at its site:
//! - hydrate: a report whose `datg acts` read failed, whose `datg fresh`
//!   check gave no answer, or whose `log.jsonl` exists but cannot be read
//!   shows a `!!` line in the markdown (the script keeps the first in
//!   `--json` only and drops the other two), and the log case is a `note`;
//! - hydrate: `dashboard-db list items` that exits non-zero is
//!   `dashboard read failed (exit N)` (the script reads its stdout anyway);
//! - hydrate: a `tmux list-sessions` that cannot run is named in the PM
//!   header and as `pms_error` (the script reports 0 live sessions);
//! - hydrate: `DATG_CMD`, `DASHBOARD_DB_CMD` and `ARCHITECT_MCP_CMD` replace
//!   the sibling scripts; the first two default to the Rust ports, the third
//!   to `python3 <checkout>/scripts/architect-mcp.py`; with no checkout, or
//!   with neither `INSTRUCTIONS_TRANSCRIPTS` nor `HOME` for `--since auto`,
//!   it refuses (the script runs from its own directory and reads the
//!   password database);
//! - hydrate: an exception the script does not catch is one `hydrate:
//!   error:` line, exit 1 (the script prints a traceback);
//! - doctor: `DATG_CMD` replaces `python3 scripts/datg.py` and defaults to the
//!   Rust port;
//! - architect-start (#12433: ported to the bundled copy, which stops on a
//!   failed poller start too): an `rc-restore.sh` that fails or cannot run
//!   makes the command exit 1 after the rest of its output (the script exits
//!   0); a `start-fleet-poll.sh` that cannot run is one `architect-start:`
//!   line where bash prints its own error;
//! - init, doctor (#13749, owner ruling Dca A: default off): init sets
//!   `env.TRUSTY_MPM_PM_UNRESTRICTED` only on `--guard-lift` or
//!   `ARCHITECT_GUARD_LIFT=1`, never removes or changes it otherwise, and
//!   accepts `--start` and `--guard-lift` in any position; doctor reports the
//!   lift as `INFO     guard lift: lifted|off` after the `statusLine` check and
//!   never fails on it. This follows the bundled `init.sh` and `doctor.sh`
//!   (`python/trusty-architect/scripts` at e67be70476); the frozen scripts the
//!   goldens were recorded from lift by default and fail doctor without the
//!   key, so the goldens are corrected for this point only
//!   (`tests/fixtures/bootstrap/dca_a.py`). An `env` that is not an object
//!   still stops init without the lift (the bundled script checks it only
//!   under the lift);
//! - init: the settings merge error is one `init:` line naming the file (the
//!   script prints a Python traceback); both exit 1 and leave the settings
//!   file as it was;
//! - init, doctor, architect-start: the checkout is the one at or above the
//!   working directory (the scripts use their own location); none refuses;
//! - init, doctor, architect-start: each `tmux` call is bounded by
//!   [`crate::tmux::TMUX_TIMEOUT`] and doctor's `datg acts` read by hydrate's
//!   8 s bound; an overrun reads as tmux not running or a `FAIL` line (the
//!   scripts wait forever);
//! - init, doctor: the supervisor grant is read from `<config dir>/.trusty-mpm/
//!   config.toml` ([`grant_config`]), so `TRUSTY_MPM_CONFIG_DIR` and
//!   `install.toml` move it as they move tm's (the scripts read under `$HOME`).
//!
//! Test: `tests/hydrate_parity.rs`, `tests/bootstrap_parity.rs` (the frozen
//! scripts' goldens; architect-start's from the bundled copy, #12433), `tests/hydrate_fail_closed.rs` and `tests/bootstrap_fail_closed.rs`.

pub mod doctor;
pub mod hydrate;
pub mod init;
pub mod start;

use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

/// A finished child: Python's `returncode` and its decoded streams.
#[derive(Debug, Clone)]
pub(crate) struct Ran {
    /// The exit code, or minus the signal number.
    pub(crate) code: i32,
    /// Standard output, invalid UTF-8 replaced.
    pub(crate) stdout: String,
    /// Standard error, invalid UTF-8 replaced.
    pub(crate) stderr: String,
}

/// Why a child gave no [`Ran`]: the Python exception class and its text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ChildError {
    /// `FileNotFoundError`, `PermissionError`, `OSError` or `TimeoutExpired`.
    pub(crate) class: &'static str,
    /// `str(e)`.
    pub(crate) text: String,
}

/// Why: every child of the four scripts runs with a known environment,
/// working directory and (for hydrate) deadline.
/// What: runs `argv` with exactly `environ`, in `cwd` when given; `timeout`
/// bounds it as `subprocess.run(timeout=...)` does, `None` waits as a shell
/// does. A child that cannot start or overruns is a [`ChildError`].
/// Test: `hydrate_goldens_replay_against_the_port`, `start_fails_when_the_poller_does_not_start`,
/// `run_child_times_out_and_reaps_the_child`, `run_child_names_a_child_that_cannot_start`.
pub(crate) fn run_child(
    argv: &[String],
    cwd: Option<&Path>,
    environ: &[(String, String)],
    timeout: Option<Duration>,
) -> Result<Ran, ChildError> {
    let Some(prog) = argv.first() else {
        return Err(ChildError {
            class: "IndexError",
            text: "list index out of range".into(),
        });
    };
    let mut c = Command::new(prog);
    c.args(&argv[1..]).env_clear().envs(environ.iter().cloned());
    if let Some(d) = cwd {
        c.current_dir(d);
    }
    let os = |e: std::io::Error| ChildError {
        class: crate::writers::os_class(&e),
        text: crate::writers::errno_text(&e, prog),
    };
    let (status, out, err) = match timeout {
        Some(t) => match crate::process::run_bounded(c, t) {
            Ok(f) => (f.status, f.stdout, f.stderr),
            Err(crate::process::RunFailure::Timeout) => {
                return Err(ChildError {
                    class: "TimeoutExpired",
                    text: format!("timed out after {} seconds", t.as_secs()),
                });
            }
            Err(crate::process::RunFailure::Spawn(e) | crate::process::RunFailure::Wait(e)) => {
                return Err(os(e));
            }
        },
        None => {
            let o = c.stdin(Stdio::null()).output().map_err(os)?;
            (o.status, o.stdout, o.stderr)
        }
    };
    Ok(Ran {
        code: status
            .code()
            .unwrap_or_else(|| -status.signal().unwrap_or(0)),
        stdout: String::from_utf8_lossy(&out).into_owned(),
        stderr: String::from_utf8_lossy(&err).into_owned(),
    })
}

/// A command variable `shlex`-split, else `default`; an unsplittable value is an error line.
pub(crate) fn command_var(
    env: &dyn Fn(&str) -> Option<String>,
    prog: &str,
    name: &str,
    default: &[String],
) -> Result<Vec<String>, String> {
    match env(name).filter(|v| !v.is_empty()) {
        Some(v) => crate::secondary::shell::split(&v).map_err(|e| format!("{prog}: {name}: {e}\n")),
        None => Ok(default.to_vec()),
    }
}

/// Builds an [`crate::spec_drift::Outcome`].
pub(crate) fn done(stdout: String, stderr: String, code: i32) -> crate::spec_drift::Outcome {
    crate::spec_drift::Outcome {
        stdout,
        stderr,
        code,
    }
}

/// What the three checkout scripts read.
pub struct Deps<'a> {
    /// The environment (`HOME`, `DATG_CMD`).
    pub env: &'a dyn Fn(&str) -> Option<String>,
    /// The whole environment, passed to every child.
    pub environ: &'a [(String, String)],
    /// The Architect checkout (the scripts' `ROOT`).
    pub checkout: Option<&'a Path>,
    /// The datg command when `DATG_CMD` is unset (the il port).
    pub datg: Vec<String>,
}

/// The checkout, or the refusal to print.
/// #12290: no checkout at or above the working directory refuses (the scripts use their own location).
pub(crate) fn root<'a>(d: &Deps<'a>, prog: &str) -> Result<&'a Path, crate::spec_drift::Outcome> {
    d.checkout
        .ok_or_else(|| crate::writers::no_checkout(prog, ""))
}

/// `grep -qs PATTERN FILE`: a line matches the basic regex `pattern`, read as
/// literal text with `.` matching any character (a checkout path has no other
/// regex character); a file that cannot be read never matches.
pub(crate) fn grep_qs(file: &Path, pattern: &str) -> bool {
    let Ok(bytes) = std::fs::read(file) else {
        return false;
    };
    let text = String::from_utf8_lossy(&bytes);
    let pat: Vec<char> = pattern.chars().collect();
    text.split('\n').any(|line| {
        let c: Vec<char> = line.chars().collect();
        pat.is_empty()
            || c.windows(pat.len())
                .any(|w| w.iter().zip(&pat).all(|(x, p)| *p == '.' || x == p))
    })
}

/// The tm config file holding the supervisor grant: `<config dir>/.trusty-mpm/
/// config.toml`, the config dir from [`crate::install_paths::config_dir`].
///
/// Why: tm reads the grant under its resolved config dir, so `init` and
/// `doctor` must look in the same file (path-literal gate, #11821).
/// What: `None` without `HOME` or when the config dir does not resolve (a
/// relative env value, a broken `install.toml`; traced at debug level), which
/// the callers read as "no grant". With neither override the path is
/// `$HOME/.trusty-mpm/config.toml`, the scripts' path.
/// Test: `grant_config_is_the_scripts_path_and_follows_the_config_dir`,
/// `grant_config_is_none_when_the_config_dir_does_not_resolve`.
pub(crate) fn grant_config(env: &dyn Fn(&str) -> Option<String>) -> Option<std::path::PathBuf> {
    let base = env("HOME")?;
    match crate::install_paths::config_dir(Path::new(&base), env) {
        Ok(dir) => Some(dir.path.join(".trusty-mpm").join("config.toml")),
        Err(e) => {
            tracing::debug!(error = %e, "tm config dir did not resolve");
            None
        }
    }
}

/// Why: a hung tmux server must not hang `init`, `doctor` or `architect-start`.
/// What: `tmux ARGS` with the scripts' environment, bounded by
/// [`crate::tmux::TMUX_TIMEOUT`]; `None` when tmux cannot run or overruns.
/// Test: `doctor_bounds_a_hung_tmux_and_datg`.
pub(crate) fn tmux(environ: &[(String, String)], args: &[&str]) -> Option<Ran> {
    let mut argv = vec!["tmux".to_owned()];
    argv.extend(args.iter().map(|a| (*a).to_owned()));
    // #12290: bounded like every other tmux call in the crate (the scripts wait forever).
    run_child(&argv, None, environ, Some(crate::tmux::TMUX_TIMEOUT)).ok()
}

/// Why: `trusty-architect-il` takes the program name first, so a bare sibling
/// path fails with its usage line (#13693; #12294 fixed the dashboard sync the same way).
/// What: the default `datg` argv for a binary at `exe`: the sibling
/// `trusty-architect-il` followed by `datg`; empty when `exe` has no parent.
/// `DATG_CMD` overrides still replace this whole argv at the consumer.
/// Test: `il_datg_default_names_the_datg_program`.
pub fn il_datg_default(exe: Option<&Path>) -> Vec<String> {
    exe.and_then(Path::parent).map_or_else(Vec::new, |d| {
        vec![
            d.join("trusty-architect-il").to_string_lossy().into_owned(),
            "datg".to_owned(),
        ]
    })
}

#[cfg(test)]
mod tests {
    use super::{grant_config, il_datg_default, run_child};
    use std::time::{Duration, Instant};

    fn path_env() -> Vec<(String, String)> {
        vec![("PATH".to_owned(), "/usr/bin:/bin".to_owned())]
    }

    /// Why: #12290: `run_child`'s timeout arm had no test.
    /// What: a stub that writes its pid and execs `sleep 30`, bounded at 300 ms
    /// (longer bounds when the kill beats the pid write): `TimeoutExpired`
    /// comes back no sooner than the bound, and the pid is gone (reaped: an
    /// unreaped zombie still answers `kill(pid, 0)`).
    /// Test: this test.
    #[test]
    fn run_child_times_out_and_reaps_the_child() -> Result<(), Box<dyn std::error::Error>> {
        // #13065: a loaded host can SIGKILL the stub before `echo $$`; run_child has
        // reaped it on return, so the pid file is final and a longer bound retries.
        let mut pid = None;
        for ms in [300, 1_000, 3_000, 10_000] {
            pid = timed_out_child_pid(Duration::from_millis(ms))?;
            if pid.is_some() {
                break;
            }
        }
        let pid = pid.ok_or("the stub never wrote its pid before any bound (300 ms to 10 s)")?;
        // SAFETY: signal 0 only probes; a reaped pid is ESRCH.
        let alive = unsafe { libc::kill(pid, 0) } == 0;
        assert!(!alive, "child {pid} was left running or unreaped");
        Ok(())
    }

    /// Why: the reap probe needs the stub's pid, which only a stub that ran past
    /// `echo $$` before the bound can report (#13065, same as #12355).
    /// What: runs a stub that writes its pid and execs `sleep 30` under `timeout`,
    /// asserts `TimeoutExpired` within the bound, and returns the pid it wrote,
    /// or `None` when the kill came first (file absent or empty).
    /// Test: `run_child_times_out_and_reaps_the_child`.
    fn timed_out_child_pid(timeout: Duration) -> Result<Option<i32>, Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let pid_file = dir.path().join("pid");
        let script = format!("echo $$ > '{}'; exec sleep 30", pid_file.display());
        let argv = ["/bin/sh".to_owned(), "-c".to_owned(), script];
        let start = Instant::now();
        let result = run_child(&argv, None, &path_env(), Some(timeout));
        let elapsed = start.elapsed();
        let err = match result {
            Err(e) => e,
            Ok(r) => return Err(format!("the child finished: {r:?}").into()),
        };
        assert_eq!(err.class, "TimeoutExpired", "{err:?}");
        assert!(err.text.starts_with("timed out after "), "{err:?}");
        assert!(elapsed >= timeout, "returned before the bound: {elapsed:?}");
        // See #12290: wall-clock upper bound is a hang guard; host load stretched 2s
        assert!(elapsed < timeout + Duration::from_secs(10), "{elapsed:?}");
        // The child is reaped, so the file holds its final content.
        match std::fs::read_to_string(&pid_file) {
            Ok(text) if text.trim().is_empty() => Ok(None),
            Ok(text) => Ok(Some(text.trim().parse()?)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// Why: #12290: a missing binary or an empty argv must be a `ChildError`, never a panic.
    /// What: a path that does not exist, unbounded and bounded, is
    /// `FileNotFoundError` with Python's text; an empty argv is `IndexError`.
    /// Test: this test.
    #[test]
    fn run_child_names_a_child_that_cannot_start() {
        let dir = tempfile::tempdir().expect("tempdir");
        let missing = dir.path().join("no-such-binary");
        let missing = missing.to_string_lossy().into_owned();
        for timeout in [None, Some(Duration::from_secs(5))] {
            let err = run_child(std::slice::from_ref(&missing), None, &path_env(), timeout)
                .expect_err("a missing binary cannot start");
            assert_eq!(err.class, "FileNotFoundError", "{timeout:?}");
            assert_eq!(
                err.text,
                format!("[Errno 2] No such file or directory: '{missing}'"),
                "{timeout:?}"
            );
        }
        let err = run_child(&[], None, &path_env(), None).expect_err("an empty argv");
        assert_eq!(
            (err.class, err.text.as_str()),
            ("IndexError", "list index out of range")
        );
    }

    /// Why: #12290 (PR #12428 note): the `Err` arm of `grant_config` had no test.
    /// What: a relative `TRUSTY_MPM_CONFIG_DIR`, then a broken `install.toml`
    /// under `HOME`: both resolve to no grant file, which the callers read as
    /// "no grant".
    /// Test: this test.
    #[test]
    fn grant_config_is_none_when_the_config_dir_does_not_resolve() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let base = tmp.path().to_string_lossy().into_owned();
        let relative = |k: &str| match k {
            "HOME" => Some(base.clone()),
            "TRUSTY_MPM_CONFIG_DIR" => Some("rel/dir".to_owned()),
            _ => None,
        };
        assert_eq!(grant_config(&relative), None);
        let file = crate::install_paths::install_file_path(tmp.path());
        std::fs::create_dir_all(file.parent().expect("parent")).expect("mkdir");
        std::fs::write(&file, "config_dir = \"/x\nnot toml\n").expect("write install.toml");
        let home_only = |k: &str| (k == "HOME").then(|| base.clone());
        assert_eq!(grant_config(&home_only), None);
    }

    #[test]
    fn grant_config_is_the_scripts_path_and_follows_the_config_dir() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let base = tmp.path().to_string_lossy().into_owned();
        let plain = |k: &str| (k == "HOME").then(|| base.clone());
        assert_eq!(
            grant_config(&plain),
            Some(tmp.path().join(".trusty-mpm/config.toml"))
        );
        let moved = |k: &str| match k {
            "HOME" => Some(base.clone()),
            "TRUSTY_MPM_CONFIG_DIR" => Some("/elsewhere".to_owned()),
            _ => None,
        };
        assert_eq!(
            grant_config(&moved),
            Some(std::path::PathBuf::from(
                "/elsewhere/.trusty-mpm/config.toml"
            ))
        );
        assert_eq!(grant_config(&|_: &str| None), None);
    }

    /// #13693: the il-jobs and session defaults name the `datg` program.
    #[test]
    fn il_datg_default_names_the_datg_program() {
        let exe = std::path::Path::new("/b/trusty-architect-session");
        assert_eq!(
            il_datg_default(Some(exe)),
            ["/b/trusty-architect-il", "datg"]
        );
        assert!(il_datg_default(None).is_empty());
    }
}
