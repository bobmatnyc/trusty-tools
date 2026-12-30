//! The workspace's single entry point for constructing a `git` subprocess — #7171.
//!
//! Why: 41 detached `git maintenance run --auto` repacks hit the shared 21 GB
//! `.git` from ~25 worktrees in one incident (load 141) because every one of
//! the ~90 production `Command::new("git")` sites across trusty-common and
//! trusty-mpm ran with git's own auto-maintenance heuristics live. Git decides
//! whether to run background maintenance/gc **after any command that touches
//! the object store** (`fetch`, `commit`, `checkout`, …), so a fleet of
//! worktrees each running ordinary git commands independently triggers
//! independent maintenance runs against the ONE shared object store they all
//! point at (`.git/worktrees/*` share one `objects/` directory). This module
//! is the common-entry-point rule (`CLAUDE.md`, "Common entry point, clean
//! domain demarcation") applied to git spawns: every caller that wants a `git`
//! subprocess gets one through here, so the fix lands once instead of at each
//! of the ~90 sites.
//! What: [`command`] and [`command_in`] build a `std::process::Command`
//! (async callers: [`tokio_command`] / [`tokio_command_in`] build a
//! `tokio::process::Command`) that always carries
//! [`MAINTENANCE_DISABLE_ARGS`] as the FIRST argv entries. `-c key=value` is
//! passed on argv rather than written to a config file, so it outranks repo
//! config, global config, AND system config — a worktree cannot re-enable
//! maintenance for itself even if something writes `maintenance.auto = true`
//! into the shared `.git/config`, and no per-repo provisioning step is needed
//! for a git command that already runs through this module. Provisioning
//! (writing `maintenance.auto=false` / `gc.auto=0` into a managed checkout's
//! `.git/config`) is the separate, complementary fix in
//! `trusty-mpm::core::git_maintenance` for the ambient case — an operator
//! running git directly in a worktree, outside anything that calls this
//! module.
//! Every command also carries [`EXPLICIT_BARE_ARGS`], so git calls ignore a
//! bare repository that is found only by its directory. A caller that means
//! such a repository names it: `command_in(dir)` followed by `--git-dir=.`.
//! Test: `command_disables_maintenance_and_gc`,
//! `command_in_adds_dash_c_before_the_directory`,
//! `tokio_command_disables_maintenance_and_gc` (feature `unconditional-only`).
//!
//! [`command`]: crate::git::command
//! [`command_in`]: crate::git::command_in
//! [`tokio_command`]: crate::git::tokio_command
//! [`tokio_command_in`]: crate::git::tokio_command_in
//! [`MAINTENANCE_DISABLE_ARGS`]: crate::git::MAINTENANCE_DISABLE_ARGS
//! [`EXPLICIT_BARE_ARGS`]: crate::git::EXPLICIT_BARE_ARGS

use std::ffi::OsStr;
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

/// Upper bound on one best-effort git probe (#13137).
///
/// Why: a git child blocked on a cloud-storage folder held
/// `search.index.create` open for over 14 minutes.
/// What: 5 s, the bound [`output_bounded`]'s probe callers pass.
/// Test: `probe_timeout_is_five_seconds`.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// How often [`output_bounded`] polls the child for exit.
const POLL_INTERVAL: Duration = Duration::from_millis(10);

/// How long a killed child gets to be reaped inline before a detached thread
/// takes over the reap (#13137).
const REAP_GRACE: Duration = Duration::from_secs(1);

/// Why one bounded git probe produced no output (#13137).
#[derive(Debug, thiserror::Error)]
pub enum ProbeError {
    /// The program could not be started (missing, not executable).
    #[error("git could not be started: {0}")]
    Spawn(#[source] std::io::Error),
    /// The child outran the deadline; it was killed and reaped.
    #[error("git did not finish within {0:?} and was killed")]
    TimedOut(Duration),
    /// Polling the child failed; it was killed and reaped.
    #[error("git could not be waited on: {0}")]
    Wait(#[source] std::io::Error),
    /// A pipe could not be read to its end, so the output is unknown.
    #[error("git's output could not be read: {0}")]
    Read(#[source] std::io::Error),
}

/// Run `cmd` like [`Command::output`], but give up after `timeout`.
///
/// Why: `Command::output` waits forever. A git probe against a folder whose
/// reads block (a File Provider mount under `~/Library/CloudStorage`) hung
/// index registration with no answer (#13137). Every best-effort git probe
/// on that path goes through this one helper.
/// What: stdin is null; two threads drain stdout and stderr so a full pipe
/// cannot stall the child. The child is polled until it exits or `timeout`
/// passes. Past the deadline, or on a failed poll, the child is killed and
/// reaped: inline for up to one second, then by a detached thread that waits
/// on it, so no zombie outlives the child. A non-zero exit is `Ok` — the
/// caller reads `status`, exactly as with `Command::output`.
/// Test: `output_bounded_returns_a_finished_childs_output`,
/// `output_bounded_kills_and_reaps_a_stalled_child_13137`,
/// `derive_returns_no_identity_when_git_stalls_13137`.
///
/// # Errors
/// [`ProbeError::Spawn`] when `cmd` cannot start, [`ProbeError::TimedOut`]
/// past `timeout`, [`ProbeError::Wait`] when polling fails, and
/// [`ProbeError::Read`] when a pipe read fails.
pub fn output_bounded(mut cmd: Command, timeout: Duration) -> Result<Output, ProbeError> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(ProbeError::Spawn)?;
    let stdout = child
        .stdout
        .take()
        .map(|p| std::thread::spawn(move || read_all(p)));
    let stderr = child
        .stderr
        .take()
        .map(|p| std::thread::spawn(move || read_all(p)));
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= deadline => {
                // #13137: the readers are detached; a killed child closes its
                // pipes, so they end on their own.
                kill_and_reap(child);
                return Err(ProbeError::TimedOut(timeout));
            }
            Ok(None) => std::thread::sleep(POLL_INTERVAL),
            Err(e) => {
                kill_and_reap(child);
                return Err(ProbeError::Wait(e));
            }
        }
    };
    Ok(Output {
        status,
        stdout: join_reader(stdout)?,
        stderr: join_reader(stderr)?,
    })
}

/// Read a pipe to its end.
fn read_all(mut pipe: impl std::io::Read) -> std::io::Result<Vec<u8>> {
    let mut buf = Vec::new();
    pipe.read_to_end(&mut buf)?;
    Ok(buf)
}

/// Join one pipe reader; a reader that panicked or failed is a [`ProbeError::Read`].
fn join_reader(
    reader: Option<std::thread::JoinHandle<std::io::Result<Vec<u8>>>>,
) -> Result<Vec<u8>, ProbeError> {
    let Some(reader) = reader else {
        return Ok(Vec::new());
    };
    reader
        .join()
        .map_err(|_| ProbeError::Read(std::io::Error::other("pipe reader panicked")))?
        .map_err(ProbeError::Read)
}

/// Kill `child` and reap it, never blocking longer than [`REAP_GRACE`].
///
/// Why: a child stuck in an uninterruptible kernel read may not die at once,
/// and a plain `wait()` would re-create the hang #13137 removes. Dropping an
/// unreaped `Child` leaves a zombie.
/// What: `kill`, then poll `try_wait` for [`REAP_GRACE`]; a child still
/// unreaped after that is handed to a detached thread that `wait`s on it.
/// Test: `output_bounded_kills_and_reaps_a_stalled_child_13137`.
fn kill_and_reap(mut child: Child) {
    // A kill error means the child already exited; the reap below still runs.
    let _ = child.kill();
    let grace = Instant::now() + REAP_GRACE;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) if Instant::now() < grace => std::thread::sleep(POLL_INTERVAL),
            _ => break,
        }
    }
    tracing::warn!(
        pid = child.id(),
        "killed git probe not reaped within {REAP_GRACE:?}; reaping it on a background thread"
    );
    let _reaper = std::thread::spawn(move || {
        let _ = child.wait();
    });
}

/// `-c` argv pairs that disable git's automatic background maintenance and
/// gc for the single invocation they are attached to (#7171).
///
/// Why: `git -c key=value` wins over every config file (repo, global,
/// system), so passing these on argv is the only form that cannot be
/// silently overridden by config a worktree does not control.
/// What: `maintenance.auto=false` stops git from scheduling a background
/// `git maintenance run --auto` after this command; `gc.auto=0` stops the
/// older, still-live `git gc --auto` heuristic some git subcommands check
/// independently of the maintenance scheduler. Both are pinned — one alone
/// leaves the other heuristic live.
/// Test: `command_disables_maintenance_and_gc`.
pub const MAINTENANCE_DISABLE_ARGS: &[&str] = &["-c", "maintenance.auto=false", "-c", "gc.auto=0"];

/// `-c` argv pair that makes git ignore a bare repository it finds only by its
/// directory.
///
/// Why: tm runs git in directories that hold project content, and such a
/// directory must not choose the repository git works in.
/// What: `safe.bareRepository=explicit`. Git then uses a bare repository only
/// when `--git-dir` or `GIT_DIR` names it, and otherwise exits 128; a `.git`
/// directory is unaffected. Git knows the key from version 2.38. An older git
/// ignores it, and the option has no effect there.
/// Test: `every_constructor_requires_an_explicit_bare_repository`.
pub const EXPLICIT_BARE_ARGS: &[&str] = &["-c", "safe.bareRepository=explicit"];

/// Environment variables that point git at a repository other than `-C`'s.
///
/// Why: `git -C <dir>` obeys `GIT_DIR`/`GIT_WORK_TREE`/`GIT_COMMON_DIR` over
/// its own `-C`, and a daemon inherits whatever environment launched it, so
/// an ambient redirect makes git answer for another repository (#4118,
/// #11217). `GIT_CONFIG_COUNT` is listed because env-injected config would
/// otherwise compete with a caller's pinned `-c` args.
/// What: the names [`remove_redirects`] strips. Moved here from
/// trusty-mpm's `worktree_safety` (#11217) so the trusty-common origin read
/// can share the one list; the contents are unchanged.
/// Test: `origin_read_ignores_an_inherited_git_dir_11217`.
pub const GIT_ENV_REDIRECTS: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_CEILING_DIRECTORIES",
    "GIT_NAMESPACE",
    "GIT_CONFIG_COUNT",
];

/// Remove every [`GIT_ENV_REDIRECTS`] name from `cmd`'s child environment.
///
/// Why: #11217 — one scrub shared by trusty-mpm's hardened `git_command` and
/// [`crate::github_path`]'s origin read, rather than two copies.
/// What: `cmd.env_remove(name)` for each name; nothing else changes.
/// Test: `origin_read_ignores_an_inherited_git_dir_11217`.
pub fn remove_redirects(cmd: &mut Command) {
    for key in GIT_ENV_REDIRECTS {
        cmd.env_remove(key);
    }
}

/// Build a bare `git` [`std::process::Command`] with automatic
/// maintenance/gc disabled.
///
/// Why: the single place every synchronous git spawn in the workspace
/// should originate from (#7171) — see the module doc.
/// What: `git -c maintenance.auto=false -c gc.auto=0`, with no subcommand or
/// `-C` yet — callers append their own args (and `-C`/`current_dir` where a
/// target directory applies) exactly as they would on a plain
/// `Command::new("git")`. [`EXPLICIT_BARE_ARGS`] follow the pairs above.
/// Test: `command_disables_maintenance_and_gc`.
pub fn command() -> Command {
    command_with("git")
}

/// [`command`] for a caller-named git program.
///
/// Why: several probes take the program as a parameter so a test can pass a
/// stub; they need the same options as every other call.
/// Test: `every_constructor_requires_an_explicit_bare_repository`.
pub fn command_with(program: impl AsRef<OsStr>) -> Command {
    let mut cmd = Command::new(program);
    cmd.args(MAINTENANCE_DISABLE_ARGS).args(EXPLICIT_BARE_ARGS);
    // #10083: a socket another thread is mid-creating must not reach git.
    crate::child_fds::seal_inherited(&mut cmd);
    cmd
}

/// [`command`] plus `-C <dir>`, for the common case of a git invocation
/// scoped to one repository or worktree.
///
/// Why: nearly every call site immediately does `.arg("-C").arg(dir)`;
/// folding it in here removes one more place a future site could copy a bare
/// `Command::new("git")` instead of this module's entry point.
/// What: `git -c maintenance.auto=false -c gc.auto=0 -C <dir>`. `-C` is a
/// top-level git option, so its position relative to the `-c` pairs above
/// does not matter — both must (and here do) precede the subcommand a caller
/// appends next.
/// Test: `command_in_adds_dash_c_before_the_directory`.
pub fn command_in(dir: &Path) -> Command {
    let mut cmd = command();
    cmd.arg("-C").arg(dir);
    cmd
}

/// [`command`], as a `tokio::process::Command` for an async call site.
///
/// Why: some daemon call sites already run git under `tokio::process` (the
/// blocking cost of `std::process::Command::output()` inside an async
/// handler is what they avoid); those sites need the same maintenance-free
/// argv without going through `spawn_blocking` just to reach [`command`].
/// What: `git -c maintenance.auto=false -c gc.auto=0`, built on
/// `tokio::process::Command` — `tokio`'s `process` feature is already an
/// unconditional dependency of this crate.
/// Test: `tokio_command_disables_maintenance_and_gc`.
pub fn tokio_command() -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new("git");
    cmd.args(MAINTENANCE_DISABLE_ARGS).args(EXPLICIT_BARE_ARGS);
    // #10083: as in [`command`].
    crate::child_fds::seal_inherited_tokio(&mut cmd);
    cmd
}

/// [`tokio_command`] plus `-C <dir>` — the async counterpart to [`command_in`].
///
/// Test: `tokio_command_in_adds_dash_c_before_the_directory`.
pub fn tokio_command_in(dir: &Path) -> tokio::process::Command {
    let mut cmd = tokio_command();
    cmd.arg("-C").arg(dir);
    cmd
}

#[cfg(test)]
#[path = "git_options_tests.rs"]
mod options_tests;

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn argv(cmd: &Command) -> Vec<String> {
        cmd.get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    }

    fn tokio_argv(cmd: &tokio::process::Command) -> Vec<String> {
        cmd.as_std()
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn command_disables_maintenance_and_gc() {
        let cmd = command();
        assert_eq!(cmd.get_program(), "git");
        let args = argv(&cmd);
        assert_eq!(
            args,
            vec![
                "-c",
                "maintenance.auto=false",
                "-c",
                "gc.auto=0",
                "-c",
                "safe.bareRepository=explicit",
            ]
        );
    }

    #[test]
    fn command_in_adds_dash_c_before_the_directory() {
        let cmd = command_in(Path::new("/tmp/example-repo"));
        let args = argv(&cmd);
        assert_eq!(
            args,
            vec![
                "-c",
                "maintenance.auto=false",
                "-c",
                "gc.auto=0",
                "-c",
                "safe.bareRepository=explicit",
                "-C",
                "/tmp/example-repo",
            ]
        );
    }

    #[test]
    fn tokio_command_disables_maintenance_and_gc() {
        let cmd = tokio_command();
        assert_eq!(cmd.as_std().get_program(), "git");
        let args = tokio_argv(&cmd);
        assert_eq!(
            args,
            vec![
                "-c",
                "maintenance.auto=false",
                "-c",
                "gc.auto=0",
                "-c",
                "safe.bareRepository=explicit",
            ]
        );
    }

    #[test]
    fn tokio_command_in_adds_dash_c_before_the_directory() {
        let cmd = tokio_command_in(Path::new("/tmp/example-repo"));
        let args = tokio_argv(&cmd);
        assert_eq!(
            args,
            vec![
                "-c",
                "maintenance.auto=false",
                "-c",
                "gc.auto=0",
                "-c",
                "safe.bareRepository=explicit",
                "-C",
                "/tmp/example-repo",
            ]
        );
    }

    /// #13137: the probe bound the issue fixes is 5 s.
    #[test]
    fn probe_timeout_is_five_seconds() {
        assert_eq!(PROBE_TIMEOUT, Duration::from_secs(5));
    }

    /// #13137: a child that exits in time yields its status and both streams,
    /// a non-zero exit included.
    #[cfg(unix)]
    #[test]
    fn output_bounded_returns_a_finished_childs_output() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "printf out; printf err >&2; exit 3"]);
        let out = output_bounded(cmd, Duration::from_secs(120)).expect("sh ran");
        assert_eq!(out.status.code(), Some(3));
        assert_eq!(out.stdout, b"out");
        assert_eq!(out.stderr, b"err");
    }

    /// #13137: a stalled child is killed at the deadline and reaped, so its
    /// pid no longer answers `kill -0` (a zombie would).
    #[cfg(unix)]
    #[test]
    fn output_bounded_kills_and_reaps_a_stalled_child_13137() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let (stub, pidfile) = stall_stub(tmp.path());
        let started = Instant::now();
        let got = output_bounded(Command::new(&stub), STALL_BOUND);
        let elapsed = started.elapsed();
        assert!(
            matches!(got, Err(ProbeError::TimedOut(_))),
            "a stalled child must time out: {got:?}"
        );
        assert!(elapsed < BOUNDED_CEILING, "not bounded: {elapsed:?}");
        assert_child_gone(&pidfile);
    }

    /// The bound a stall test passes. #13137: 5 s, not 2 s, so a loaded host
    /// still runs the stub's first line before the kill (see 64348e1588).
    #[cfg(unix)]
    pub(crate) const STALL_BOUND: Duration = Duration::from_secs(5);

    /// A bounded call returns under this; an unbounded one waits out
    /// [`STALL_SLEEP_SECS`], three times longer.
    #[cfg(unix)]
    pub(crate) const BOUNDED_CEILING: Duration = Duration::from_secs(20);

    /// How long the stub stalls when nothing kills it.
    #[cfg(unix)]
    const STALL_SLEEP_SECS: u64 = 60;

    /// Write a script that records its pid, then stalls in place.
    #[cfg(unix)]
    pub(crate) fn stall_stub(dir: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
        let stub = dir.join("stalled-git.sh");
        let pidfile = dir.join("stalled-git.pid");
        // `exec` keeps the stub's pid, so killing the child kills the sleep.
        let body = format!(
            "#!/bin/sh\necho $$ > '{}'\nexec sleep {STALL_SLEEP_SECS}\n",
            pidfile.display()
        );
        crate::exec_stub::write_executable(&stub, body).expect("write stub");
        (stub, pidfile)
    }

    /// Read the pid the stub recorded, polling briefly for the file.
    ///
    /// A missing or empty pidfile means the stub was killed before its first
    /// line ran; that fails here with its own message, never as a pass (an
    /// empty pid would make `kill -0` fail and the check pass vacuously).
    #[cfg(unix)]
    pub(crate) fn read_stub_pid(pidfile: &Path) -> u32 {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let read = std::fs::read_to_string(pidfile);
            if let Some(pid) = read.as_deref().ok().and_then(|s| s.trim().parse().ok()) {
                return pid;
            }
            assert!(
                Instant::now() < deadline,
                "the stub never recorded its pid ({read:?}); it was killed before \
                 its first line ran, so the bound was too short for this host"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Assert the pid the stub recorded is neither running nor a zombie.
    #[cfg(unix)]
    pub(crate) fn assert_child_gone(pidfile: &Path) {
        let pid = read_stub_pid(pidfile).to_string();
        let pid = pid.as_str();
        let alive = Command::new("kill")
            .args(["-0", pid])
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        assert!(!alive, "stub pid {pid} is still running or unreaped");
    }

    #[test]
    fn callers_can_append_args_after_command_in() {
        let mut cmd = command_in(Path::new("/tmp/example-repo"));
        cmd.args(["status", "--porcelain"]);
        let args = argv(&cmd);
        assert_eq!(
            args,
            vec![
                "-c",
                "maintenance.auto=false",
                "-c",
                "gc.auto=0",
                "-c",
                "safe.bareRepository=explicit",
                "-C",
                "/tmp/example-repo",
                "status",
                "--porcelain",
            ]
        );
    }
}
