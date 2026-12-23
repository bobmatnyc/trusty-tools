//! The process seam of the secrets client (#12295 W3f-1).
//!
//! Why: both scripts run children with a working directory, a whole
//! environment, optional stdin text and a deadline; `secret-run.py` also puts
//! the child in its own process group and kills the group on timeout, keeping
//! the output captured so far. The crate's `run_bounded` kills only the child
//! and drops the output, so this seam carries its own runner.
//! What: [`Call`] describes one run; [`Proc::run`] returns a [`Reply`];
//! [`SystemProc`] spawns, drains stdout and stderr on threads, polls every
//! 10 ms, and on the deadline kills the child (or its group) and reaps it.
//! Test: `secret_run_timeout_kills_the_group_and_keeps_output`,
//! `dbro_goldens_replay_against_the_port`.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// One child run.
pub struct Call<'a> {
    /// The program and its arguments.
    pub argv: &'a [String],
    /// The working directory (`None`: inherit).
    pub cwd: Option<&'a Path>,
    /// The whole environment of the child.
    pub env: &'a [(String, String)],
    /// Text written to stdin, then closed.
    pub input: Option<&'a str>,
    /// Stdin is `/dev/null` (else inherited when `input` is `None`).
    pub null_stdin: bool,
    /// Run in a new process group and kill the group on timeout.
    pub group: bool,
    /// The deadline.
    pub timeout: Duration,
}

/// What one run produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reply {
    /// It exited; a signal reads as `-signal`, as Python's `returncode`.
    Done {
        /// Exit code.
        code: i32,
        /// Standard output (lossy UTF-8).
        stdout: String,
        /// Standard error (lossy UTF-8).
        stderr: String,
    },
    /// The program does not exist (`FileNotFoundError`).
    NotFound,
    /// The program is not executable (`PermissionError`).
    NotExecutable,
    /// The deadline passed; the child (or group) was killed.
    TimedOut {
        /// Output captured before the kill.
        stdout: String,
        /// Error output captured before the kill.
        stderr: String,
    },
    /// It could not start for another reason (the OS error text).
    Failed(String),
}

/// The process seam.
pub trait Proc: Sync {
    /// Runs one child as [`Call`] describes.
    fn run(&self, call: &Call<'_>) -> Reply;
}

/// The real runner.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemProc;

fn drain(pipe: Option<impl Read + Send + 'static>) -> JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut p) = pipe {
            // A read error ends the capture; the exit status decides.
            let _ = p.read_to_end(&mut buf);
        }
        buf
    })
}

fn text(h: JoinHandle<Vec<u8>>) -> String {
    String::from_utf8_lossy(&h.join().unwrap_or_default()).into_owned()
}

impl Proc for SystemProc {
    fn run(&self, call: &Call<'_>) -> Reply {
        use std::os::unix::process::{CommandExt, ExitStatusExt};
        let Some((prog, args)) = call.argv.split_first() else {
            return Reply::Failed("empty argv".to_owned());
        };
        let mut cmd = Command::new(prog);
        cmd.args(args)
            .env_clear()
            .envs(call.env.iter().map(|(k, v)| (k, v)))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd.stdin(match (call.input, call.null_stdin) {
            (Some(_), _) => Stdio::piped(),
            (None, true) => Stdio::null(),
            (None, false) => Stdio::inherit(),
        });
        if let Some(d) = call.cwd {
            cmd.current_dir(d);
        }
        if call.group {
            cmd.process_group(0);
        }
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Reply::NotFound,
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                return Reply::NotExecutable;
            }
            Err(e) => return Reply::Failed(e.to_string()),
        };
        if let (Some(t), Some(mut pipe)) = (call.input, child.stdin.take()) {
            let bytes = t.as_bytes().to_vec();
            // A child that exits early closes the pipe; the exit status decides.
            thread::spawn(move || {
                use std::io::Write;
                let _ = pipe.write_all(&bytes);
            });
        }
        let out = drain(child.stdout.take());
        let err = drain(child.stderr.take());
        // A deadline past `Instant`'s range means no deadline.
        let deadline = Instant::now().checked_add(call.timeout);
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    let code = status
                        .code()
                        .or_else(|| status.signal().map(|s| -s))
                        .unwrap_or(-1);
                    return Reply::Done {
                        code,
                        stdout: text(out),
                        stderr: text(err),
                    };
                }
                Ok(None) if deadline.is_some_and(|d| Instant::now() >= d) => {
                    if call.group {
                        // The child leads its own group (process_group(0)).
                        if let Ok(pid) = i32::try_from(child.id()) {
                            // SAFETY: killpg only sends a signal; ESRCH is harmless.
                            unsafe { libc::killpg(pid, libc::SIGKILL) };
                        }
                    }
                    let _ = child.kill();
                    let _ = child.wait();
                    if !call.group {
                        // As `subprocess.run`: kill, reap, keep no output; a
                        // grandchild holding the pipes must not block, so the
                        // readers are detached.
                        return Reply::TimedOut {
                            stdout: String::new(),
                            stderr: String::new(),
                        };
                    }
                    return Reply::TimedOut {
                        stdout: text(out),
                        stderr: text(err),
                    };
                }
                Ok(None) => thread::sleep(Duration::from_millis(10)),
                Err(e) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Reply::Failed(e.to_string());
                }
            }
        }
    }
}
