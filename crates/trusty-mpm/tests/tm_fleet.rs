//! `tm fleet init|status` through the built binary (#8436), and `tm fleet
//! project` against a fixture `TRUSTY_MPM_ROOT` (#10895).
//!
//! Why: the unit tests in `commands::fleet::tests` never start a session. Only
//! the binary proves that `init` starts `tm-architect` detached with the
//! supervisor stamp, and that `status` exits 1 until it does.
//! What: each test owns a scratch HOME and its own tmux server directory
//! (`TMUX_TMPDIR`, with `TMUX_SOCKET` removed), and puts a fake `claude` and
//! a fake `launchctl` (#11961) first on `PATH`, in the pane's login shell
//! too, each run once before `tm` sees it (#12442); the server is
//! killed when the test ends, or by a watchdog when the test process is
//! hard-killed (#11631). Nothing reaches the operator's home or tmux.
//! Test: `cargo test -p trusty-mpm --test integration tm_fleet::`.

use std::ffi::OsStr;
// #11631: `process_group` for the FleetEnv watchdog.
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use trusty_common::install_paths::MPM_DIR_NAME;

use crate::common;

// #11061: the fake `claude` process, shared with the `tm` unit tests.
#[path = "common/fake_claude.rs"]
pub(crate) mod fake_claude;

/// A scratch home, a private tmux server directory and a fake `claude`.
/// #14511: shared with `tm_fleet_architect_restart_14511`.
pub(crate) struct FleetEnv {
    // #11631: declared first, so the watchdog is reaped before the dirs go.
    _watchdog: Watchdog,
    pub(crate) home: tempfile::TempDir,
    pub(crate) tmux_dir: tempfile::TempDir,
    pub(crate) bin: tempfile::TempDir,
}

/// Ends a [`FleetEnv`]'s tmux server and scratch dirs when the test process
/// dies without running `Drop` (#11631).
///
/// Why: a SIGKILL of the test process skips `Drop`; the tmux server, reparented
/// to init, kept the Architect poller running for hours.
/// What: a `sh` in its own process group reads its stdin, a pipe whose only
/// write end this process holds (std opens it close-on-exec). Any death of
/// this process closes the pipe; the `sh` then runs `kill-server` on the
/// environment's socket and removes the three dirs. `Drop` kills the `sh`
/// first, so a normal test end leaves the cleanup to `FleetEnv`'s own `Drop`.
/// Test: `a_killed_fleet_test_leaves_no_tmux_server_11631`.
struct Watchdog {
    sh: std::process::Child,
    // Held, never written: dropping it on process death is the signal.
    _pipe: std::process::ChildStdin,
}

impl Watchdog {
    fn spawn(tmux_dir: &Path, dirs: [&Path; 3]) -> Self {
        let mut sh = Command::new("/bin/sh")
            .arg("-c")
            .arg(
                "read _ignored; tmux -S \"$TMUX_TMPDIR/tmux-$(id -u)/default\" kill-server \
                 >/dev/null 2>&1; rm -rf \"$1\" \"$2\" \"$3\"",
            )
            .arg("fleet-watchdog")
            .args(dirs)
            .env("TMUX_TMPDIR", tmux_dir)
            .env_remove("TMUX")
            .env_remove("TMUX_SOCKET")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            // #11631: a process-group kill of the test must not take it too.
            .process_group(0)
            .spawn()
            .expect("spawn the fleet watchdog");
        let pipe = sh.stdin.take().expect("watchdog stdin");
        Self { sh, _pipe: pipe }
    }
}

impl Drop for Watchdog {
    fn drop(&mut self) {
        let _ = self.sh.kill();
        let _ = self.sh.wait();
    }
}

impl FleetEnv {
    pub(crate) fn new() -> Self {
        let home = tempfile::tempdir().expect("scratch home");
        // Short path: tmux refuses a socket path over `sun_path` (104 bytes).
        let tmux_dir = tempfile::Builder::new()
            .prefix("tmf")
            .tempdir_in("/tmp")
            .expect("tmux dir");
        Self::with_dirs(home, tmux_dir)
    }

    /// The environment on a `home` and tmux directory the caller laid out
    /// (#14511: a sandbox daemon needs the tmux directory in its data dir).
    pub(crate) fn with_dirs(home: tempfile::TempDir, tmux_dir: tempfile::TempDir) -> Self {
        let bin = tempfile::tempdir().expect("fake bin dir");
        let claude = bin.path().join("claude");
        // #8878 ruling A: `tm fleet init` finds its claude by process name, so
        // the fake execs a process whose name contains `claude`. #11061: not
        // a `/bin/sleep` symlink, which a multicall `sleep` exits at once.
        let sleeper = fake_claude::sleeper(bin.path());
        // #8981: each start appends its argv, one line per launch. While the
        // RESUME_FAILS marker exists, a `--resume` start dies after 1 s, as
        // a `claude` that cannot load its conversation does. #9092: each start
        // also appends its PID, which `exec` keeps.
        // #10459: `--version` prints the CLAUDE_VERSION file, else a version
        // the Architect gate accepts, and exits 1 while VERSION_FAILS exists.
        let sleeper = sleeper.display().to_string();
        let (secs, args) = (fake_claude::SECS_ENV, fake_claude::argv().join(" "));
        // See #10248
        trusty_common::exec_stub::write_executable(
            &claude,
            format!(
                "#!/bin/sh\nif [ \"$1\" = --version ]; then [ -e {fails:?} ] && exit 1; \
                 cat {version:?} 2>/dev/null || echo '2.1.312 (Claude Code)'; exit 0; fi\n\
                 echo \"$$ $*\" >> {:?}\necho \"$*\" >> {:?}\ns=\ncase \" $* \" in \
                 *\" --resume \"*) [ -e {:?} ] && s=1;; esac\nexport {secs}=${{s:-600}}\n\
                 exec {sleeper:?} {args}\n",
                bin.path().join(PID_LOG).display().to_string(),
                bin.path().join(ARGV_LOG).display().to_string(),
                bin.path().join(RESUME_FAILS).display().to_string(),
                fails = bin.path().join(VERSION_FAILS).display().to_string(),
                version = bin.path().join(CLAUDE_VERSION).display().to_string(),
            ),
        )
        .expect("fake claude");
        // #11961: a `launchctl` that logs its argv and reaches no launchd.
        // `print` answers 0 ("loaded"), so a missing guard goes on to a
        // logged `kickstart`; `probe` is the harness's own PATH check.
        trusty_common::exec_stub::write_executable(
            &bin.path().join("launchctl"),
            format!(
                "#!/bin/sh\necho \"$*\" >> {:?}\ncase \"$1\" in print|kickstart|probe) exit 0;; \
                 esac\nexit 1\n",
                bin.path().join(LAUNCHCTL_LOG).display().to_string(),
            ),
        )
        .expect("fake launchctl");
        warm(&claude, &["--version"]);
        warm(&bin.path().join("launchctl"), &["warm"]);
        pin_pane_path(home.path(), bin.path());
        // #11631: Drop alone left the server running after a hard kill.
        let watchdog = Watchdog::spawn(tmux_dir.path(), [home.path(), tmux_dir.path(), bin.path()]);
        Self {
            _watchdog: watchdog,
            home,
            tmux_dir,
            bin,
        }
    }

    /// `tm <args>` confined to this environment.
    pub(crate) fn tm(&self, args: &[&str]) -> Output {
        self.tm_with_socket(args, None)
    }

    /// `tm <args>`, dialling the daemon at `socket` when one is given.
    pub(crate) fn tm_with_socket(&self, args: &[&str], socket: Option<&Path>) -> Output {
        self.tm_in_session(args, socket, &[])
    }

    /// `tm <args>` with one more environment variable set.
    pub(crate) fn tm_with_env(&self, args: &[&str], key: &str, value: &Path) -> Output {
        let mut cmd = self.operator_command();
        cmd.env(key, value);
        self.confine(cmd, args)
    }

    /// `tm <args>` dialling `socket`, with each of `markers` set (#10033).
    fn tm_in_session(
        &self,
        args: &[&str],
        socket: Option<&Path>,
        markers: &[(&str, &OsStr)],
    ) -> Output {
        let mut cmd = self.operator_command();
        if let Some(socket) = socket {
            cmd.env("TRUSTY_MPM_SOCKET", socket);
        }
        for (key, value) in markers {
            cmd.env(key, value);
        }
        self.confine(cmd, args)
    }

    /// A `tm` command with an operator shell's environment.
    ///
    /// #10033: `tm fleet relaunch` refuses inside a Claude Code session, and
    /// this suite may itself run under one; drop the markers it would inherit.
    fn operator_command(&self) -> Command {
        let mut cmd = common::tm_command_in(self.home.path());
        for key in trusty_mpm::core::claude_env_scrub::INHERITED_SESSION_MARKERS {
            cmd.env_remove(key);
        }
        cmd
    }

    /// Run `cmd` with `args` on this environment's tmux server and `PATH`.
    fn confine(&self, mut cmd: Command, args: &[&str]) -> Output {
        let path = self.path();
        cmd.args(args)
            .env("TMUX_TMPDIR", self.tmux_dir.path())
            // #8436 P4 fix: the fleet scripts read TMUX_SOCKET, which would
            // take their tmux off the private server above.
            .env_remove("TMUX_SOCKET")
            // #5784: the scratch HOME trips the host-state guard; the private
            // TMUX_TMPDIR above is what keeps tmux off the operator's server.
            .env("TRUSTY_MPM_ALLOW_HOST_STATE", "1")
            .env("PATH", path)
            // #10612: an Architect launch needs a stable hook exe; CI has no `tm`.
            .env(
                trusty_mpm::core::standalone::hooks::TEST_HOOK_EXE_ENV,
                "/usr/local/bin/tm",
            )
            .output()
            .expect("spawn tm")
    }

    pub(crate) fn dir(&self) -> PathBuf {
        self.home.path().join("arch")
    }

    /// The `PATH` every confined `tm` runs with: the fake `bin` dir first.
    pub(crate) fn path(&self) -> String {
        format!(
            "{}:{}",
            self.bin.path().display(),
            std::env::var("PATH").unwrap_or_default()
        )
    }

    /// #11961: the fake `launchctl` is what `tm`'s `PATH` resolves, and it
    /// never ran `kickstart`.
    ///
    /// The probe runs `launchctl` through [`Self::path`], so a stub that is
    /// missing or shadowed leaves no `probe` line and fails here, instead of
    /// passing on an empty log.
    fn assert_no_kickstart(&self) {
        let probe = Command::new("sh")
            .args(["-c", "launchctl probe"])
            .env("PATH", self.path())
            .output()
            .expect("spawn the launchctl probe");
        let log_path = self.bin.path().join(LAUNCHCTL_LOG);
        let log = std::fs::read_to_string(&log_path)
            .unwrap_or_else(|e| panic!("no fake launchctl log at {}: {e}", log_path.display()));
        assert!(
            probe.status.success() && log.lines().any(|l| l == "probe"),
            "the fake launchctl is not first on PATH: {log}"
        );
        assert!(
            !log.lines().any(|l| l.starts_with("kickstart")),
            "tm ran launchctl kickstart: {log}"
        );
    }

    /// The fake `claude`'s argv, one entry per Architect launch (a `--model`
    /// line; tm's `claude --version` probes are skipped), waiting up to 10 s
    /// for launch `n` (1-based) to appear.
    pub(crate) fn launches(&self, n: usize) -> Vec<Vec<String>> {
        let log = self.bin.path().join(ARGV_LOG);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let lines: Vec<Vec<String>> = std::fs::read_to_string(&log)
                .unwrap_or_default()
                .lines()
                .map(|line| line.split_whitespace().map(str::to_owned).collect())
                .filter(|argv: &Vec<String>| argv.iter().any(|a| a == "--model"))
                .collect();
            if lines.len() >= n || std::time::Instant::now() >= deadline {
                return lines;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }

    /// Claude Code's transcript for the conversation `argv` started with
    /// `--session-id`, under the Architect's config dir, in the folder named
    /// for the directory it ran in. Returns the id.
    pub(crate) fn write_transcript(&self, argv: &[String]) -> Option<String> {
        let id = flag_value(argv, "--session-id")?;
        let canonical = std::fs::canonicalize(self.dir()).expect("architect dir");
        let folder: String = canonical
            .to_string_lossy()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        let projects =
            trusty_mpm::core::trusty_tools_config::managed_claude_config_dir_at(self.home.path())
                .join("projects")
                .join(folder);
        std::fs::create_dir_all(&projects).expect("project folder");
        std::fs::write(projects.join(format!("{id}.jsonl")), "{}\n").expect("transcript");
        Some(id.to_owned())
    }

    /// The Architect's conversation record under the scratch home.
    pub(crate) fn conversation_record(&self) -> PathBuf {
        self.home
            .path()
            .join(".trusty-mpm/architect-launch/last.architect-conversation")
    }

    /// Whether tmux session `name` runs on this environment's private server.
    pub(crate) fn has_session(&self, name: &str) -> bool {
        Command::new("tmux")
            .args([
                "has-session",
                "-t",
                &trusty_common::tmux::exact_session_target(name),
            ])
            .env("TMUX_TMPDIR", self.tmux_dir.path())
            .env_remove("TMUX")
            .env_remove("TMUX_SOCKET")
            .status()
            .is_ok_and(|s| s.success())
    }

    /// Put a `tmux` first on `tm`'s `PATH` that runs the real one, except
    /// that it fails a `#{pane_pid}` read while [`PANE_UNREADABLE`] exists,
    /// a `kill-session` while [`KILL_FAILS`] exists (#8981 round 2), and a
    /// `show-environment` of the launch shim's note while [`NOTE_UNREADABLE`]
    /// exists, and the shim's write of that note (a `set-environment` without
    /// `-u`) while [`NOTE_UNWRITTEN`] exists (#12378).
    fn wrap_tmux(&self) {
        let real = trusty_common::bin_resolve::resolve_binary("tmux").expect("tmux on PATH");
        let marker = |name: &str| self.bin.path().join(name).display().to_string();
        let script = format!(
            "#!/bin/sh\nshow=\nset=\nunset=\nfor arg in \"$@\"; do\n  case \"$arg\" in\n    \
             '#{{pane_pid}}') [ -e {pane:?} ] && {{ echo 'pane unreadable' >&2; exit 1; }};;\n    \
             kill-session) [ -e {kill:?} ] && {{ echo 'kill refused' >&2; exit 1; }};;\n    \
             show-environment) show=1;;\n    set-environment) set=1;;\n    -u) unset=1;;\n    \
             TM_ARCHITECT_RECORD_FAILED) [ -n \"$show\" ] && [ -e {note:?} ] && \
             {{ echo 'note unreadable' >&2; exit 1; }}; [ -n \"$set\" ] && [ -z \"$unset\" ] \
             && [ -e {unwritten:?} ] && {{ echo 'note unwritten' >&2; exit 1; }};;\n  \
             esac\ndone\nexec {real:?} \"$@\"\n",
            pane = marker(PANE_UNREADABLE),
            kill = marker(KILL_FAILS),
            note = marker(NOTE_UNREADABLE),
            unwritten = marker(NOTE_UNWRITTEN),
            real = real.display().to_string(),
        );
        let tmux = self.bin.path().join("tmux");
        // See #10248
        trusty_common::exec_stub::write_executable(&tmux, script).expect("tmux wrapper");
        warm(&tmux, &["-V"]);
    }

    /// Create the marker `name` in the fake `bin` dir.
    pub(crate) fn mark(&self, name: &str) {
        std::fs::write(self.bin.path().join(name), "").expect("marker");
    }

    /// `tmux kill-session` on this environment's private server.
    pub(crate) fn kill_session(&self, name: &str) {
        let status = Command::new("tmux")
            .args([
                "kill-session",
                "-t",
                &trusty_common::tmux::exact_session_target(name),
            ])
            .env("TMUX_TMPDIR", self.tmux_dir.path())
            .env_remove("TMUX")
            .env_remove("TMUX_SOCKET")
            .status()
            .expect("tmux");
        assert!(status.success(), "kill-session {name}");
    }

    /// The PIDs of the `<pid>.architect` launch records, sorted.
    fn recorded_pids(&self) -> Vec<u32> {
        let dir = self.home.path().join(MPM_DIR_NAME).join("architect-launch");
        let mut pids: Vec<u32> = std::fs::read_dir(dir)
            .map(|entries| {
                entries
                    .filter_map(|e| {
                        e.ok()?
                            .file_name()
                            .to_str()?
                            .strip_suffix(".architect")?
                            .parse()
                            .ok()
                    })
                    .collect()
            })
            .unwrap_or_default();
        pids.sort_unstable();
        pids
    }

    /// The PID of the fake `claude` started with argument `arg`, waiting up
    /// to 10 s for it to appear.
    fn claude_pid_with(&self, arg: &str) -> Option<u32> {
        let log = self.bin.path().join(PID_LOG);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let pid = std::fs::read_to_string(&log)
                .unwrap_or_default()
                .lines()
                .find(|l| l.split_whitespace().any(|w| w == arg))
                .and_then(|l| l.split_whitespace().next()?.parse().ok());
            if pid.is_some() || std::time::Instant::now() >= deadline {
                return pid;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }

    /// Type `line` and Enter into tmux session `name`'s pane.
    fn send_line(&self, name: &str, line: &str) {
        let status = Command::new("tmux")
            .args([
                "send-keys",
                "-t",
                &trusty_common::tmux::exact_window_target(name),
                line,
                "Enter",
            ])
            .env("TMUX_TMPDIR", self.tmux_dir.path())
            .env_remove("TMUX")
            .env_remove("TMUX_SOCKET")
            .status()
            .expect("tmux");
        assert!(status.success(), "send-keys {name}");
    }

    /// `tm fleet status --json` for the Architect directory.
    pub(crate) fn status_json(&self) -> serde_json::Value {
        json(&self.tm(&["fleet", "status", "--json", "--dir", dir_arg(&self.dir())]))
    }
}

/// Run a freshly written stub once, before any `tm` time limit applies.
///
/// Why: #12442 — macOS checks a new executable file on its first exec. Under
/// load that check took up to ~37 s for a two-line script, against `tm`'s 5 s
/// `claude --version` probe and 10 s pane wait; a second exec took ~15 ms.
/// What: runs `path` with `args` and drops the output; only the first-exec
/// check is wanted. A spawn error panics.
pub(crate) fn warm(path: &Path, args: &[&str]) {
    Command::new(path)
        .args(args)
        .output()
        .unwrap_or_else(|e| panic!("warm {}: {e}", path.display()));
}

/// Put `bin` first on the `PATH` of a login shell under `home`.
///
/// Why: #12442 — a tmux pane runs a login shell, and on macOS its system
/// profile (`path_helper`) moves `/etc/paths` and `/etc/paths.d` (Homebrew)
/// ahead of the inherited `PATH`. The pane's launch shim then ran the host
/// `tmux`, not the fake one, so the #12378 note-write fault never fired.
/// What: writes `~/.zprofile` (zsh) and `~/.profile` (sh, bash), read after
/// the system profile, each prepending `bin`.
fn pin_pane_path(home: &Path, bin: &Path) {
    let line = format!(
        "PATH={:?}:\"$PATH\"; export PATH\n",
        bin.display().to_string()
    );
    for profile in [".zprofile", ".profile"] {
        std::fs::write(home.join(profile), &line).expect("scratch login profile");
    }
}

/// SIGTERM `pid` and wait up to 10 s for it to go.
pub(crate) fn kill_and_wait(pid: u32) {
    let _ = Command::new("kill").arg(pid.to_string()).status();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while trusty_mpm::core::process::is_process_alive(pid) && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert!(
        !trusty_mpm::core::process::is_process_alive(pid),
        "pid {pid} survived SIGTERM"
    );
}

/// The `--` flag names of one launch's argv, without the conversation flag.
pub(crate) fn launch_flags(argv: &[String]) -> Vec<&str> {
    let mut flags: Vec<&str> = argv
        .iter()
        .map(String::as_str)
        .filter(|a| a.starts_with("--") && !matches!(*a, "--resume" | "--session-id"))
        .collect();
    flags.sort_unstable();
    flags
}

/// The file, in the fake `bin` dir, where the fake `claude` logs its argv.
const ARGV_LOG: &str = "claude-argv.log";

/// The file, in the fake `bin` dir, where the fake `launchctl` logs its argv (#11961).
const LAUNCHCTL_LOG: &str = "launchctl-argv.log";

/// The file, in the fake `bin` dir, where the fake `claude` logs its PID and
/// argv, one line per start.
const PID_LOG: &str = "claude-pid.log";

/// The marker, in the fake `bin` dir, that makes a `--resume` start fail.
pub(crate) const RESUME_FAILS: &str = "resume-fails";

/// The marker that makes [`FleetEnv::wrap_tmux`]'s tmux fail a pane pid read.
const PANE_UNREADABLE: &str = "pane-unreadable";

/// The file whose text the fake `claude --version` prints (#10459).
const CLAUDE_VERSION: &str = "claude-version";

/// The marker that makes the fake `claude --version` exit 1 (#10459).
const VERSION_FAILS: &str = "version-fails";

/// The marker that makes [`FleetEnv::wrap_tmux`]'s tmux fail a kill-session.
const KILL_FAILS: &str = "kill-fails";

/// The marker that makes [`FleetEnv::wrap_tmux`]'s tmux fail a read of the
/// launch shim's record note (#12378).
const NOTE_UNREADABLE: &str = "note-unreadable";

/// The marker that makes [`FleetEnv::wrap_tmux`]'s tmux fail the launch
/// shim's write of its record note (#12378).
const NOTE_UNWRITTEN: &str = "note-unwritten";

/// The value after `flag` in one launch's argv.
pub(crate) fn flag_value<'a>(argv: &'a [String], flag: &str) -> Option<&'a str> {
    argv.windows(2)
        .find(|w| w[0] == flag)
        .map(|w| w[1].as_str())
}

impl Drop for FleetEnv {
    fn drop(&mut self) {
        let _ = Command::new("tmux")
            .arg("kill-server")
            .env("TMUX_TMPDIR", self.tmux_dir.path())
            .env_remove("TMUX")
            .env_remove("TMUX_SOCKET")
            .output();
    }
}

/// Where [`fleet_env_holder_helper_11631`] writes its tmux dir (#11631).
const HOLDER_OUT_ENV: &str = "TM_TEST_11631_HOLDER_OUT";

/// `tmux -S <dir's default socket> <args>`, with no inherited server.
fn tmux_cmd(tmux_dir: &Path, args: &[&str]) -> Command {
    let uid = Command::new("id").arg("-u").output().expect("id -u");
    let uid = String::from_utf8_lossy(&uid.stdout).trim().to_owned();
    let socket = tmux_dir.join(format!("tmux-{uid}")).join("default");
    let mut cmd = Command::new("tmux");
    cmd.arg("-S")
        .arg(socket)
        .args(args)
        .env_remove("TMUX")
        .env_remove("TMUX_SOCKET")
        .stderr(std::process::Stdio::null());
    cmd
}

/// [`tmux_cmd`]'s exit status, stdout discarded.
fn tmux_on_socket(tmux_dir: &Path, args: &[&str]) -> std::process::ExitStatus {
    tmux_cmd(tmux_dir, args)
        .stdout(std::process::Stdio::null())
        .status()
        .expect("run tmux")
}

/// The pid of the tmux server on `tmux_dir`'s socket (#11631).
fn tmux_server_pid(tmux_dir: &Path) -> libc::pid_t {
    // See #8443: display-message is pane-typed, so the target is `=name:`.
    let target = trusty_common::tmux::exact_window_target("hold-11631");
    let out = tmux_cmd(
        tmux_dir,
        &["display-message", "-p", "-t", &target, "#{pid}"],
    )
    .output()
    .expect("run tmux display-message");
    let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    let pid: libc::pid_t = text
        .parse()
        .unwrap_or_else(|e| panic!("tmux server pid {text:?} ({}): {e}", out.status));
    assert!(pid > 1, "tmux server pid {pid}");
    pid
}

/// Whether `pid` names a process; only `ESRCH` reads as gone (#11631).
fn pid_exists(pid: libc::pid_t) -> bool {
    // SAFETY: signal 0 only probes whether the pid exists.
    let rc = unsafe { libc::kill(pid, 0) };
    rc == 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

/// The process [`a_killed_fleet_test_leaves_no_tmux_server_11631`] SIGKILLs:
/// holds a [`FleetEnv`] with a live tmux server until it is killed. A no-op
/// unless that test set [`HOLDER_OUT_ENV`].
#[test]
#[ignore = "a child-process helper; a no-op when run directly"]
fn fleet_env_holder_helper_11631() {
    let Some(out) = std::env::var_os(HOLDER_OUT_ENV).map(PathBuf::from) else {
        return;
    };
    let env = FleetEnv::new();
    let started = Command::new("tmux")
        .args(["new-session", "-d", "-s", "hold-11631", "sleep 600"])
        .env("TMUX_TMPDIR", env.tmux_dir.path())
        .env_remove("TMUX")
        .env_remove("TMUX_SOCKET")
        .status()
        .expect("run tmux");
    assert!(started.success(), "tmux new-session hold-11631");
    let tmp = out.with_extension("tmp");
    std::fs::write(&tmp, env.tmux_dir.path().as_os_str().as_encoded_bytes()).expect("out");
    std::fs::rename(&tmp, &out).expect("publish out");
    loop {
        std::thread::sleep(std::time::Duration::from_secs(3600));
    }
}

/// Kills and reaps its child on drop, panic included (#11631).
struct Reaped(std::process::Child);

impl Drop for Reaped {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// #11631: a test process SIGKILLed while it holds a [`FleetEnv`] leaves no
/// tmux server on that environment's socket and no tmux dir. Red before
/// #11631, whose only cleanup was `Drop`, which a SIGKILL skips.
#[test]
fn a_killed_fleet_test_leaves_no_tmux_server_11631() {
    let scratch = tempfile::tempdir().expect("scratch");
    let out = scratch.path().join("holder-tmux-dir");
    let module = module_path!().split_once("::").map_or("", |(_, rest)| rest);
    // #11631: a panic before the SIGKILL below must still end the holder, or
    // its tmux server and watchdog outlive the test.
    let mut holder = Reaped(
        Command::new(std::env::current_exe().expect("test binary"))
            .arg("--exact")
            .arg(format!("{module}::fleet_env_holder_helper_11631"))
            .args(["--ignored", "--test-threads=1", "-q"])
            .env(HOLDER_OUT_ENV, &out)
            .stdout(std::process::Stdio::null())
            .spawn()
            .expect("spawn the FleetEnv holder"),
    );
    // Wait on the holder's own state: its marker, or its exit.
    while !out.exists() {
        if let Some(status) = holder.0.try_wait().expect("holder status") {
            panic!("the holder exited {status} before it held a FleetEnv");
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    let tmux_dir = PathBuf::from(std::fs::read_to_string(&out).expect("holder tmux dir"));
    assert!(
        tmux_on_socket(&tmux_dir, &["has-session"]).success(),
        "the holder's server is not up"
    );
    // #11631: the watchdog removes the socket even when kill-server fails, so
    // only the server's own pid shows it is gone.
    let server = tmux_server_pid(&tmux_dir);

    holder.0.kill().expect("SIGKILL the holder");
    let _ = holder.0.wait();

    // The watchdog's cleanup is a fixed short script; 30 s bounds a hung one.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let mut alive = true;
    while std::time::Instant::now() < deadline {
        alive = pid_exists(server)
            || tmux_on_socket(&tmux_dir, &["has-session"]).success()
            || tmux_dir.exists();
        if !alive {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    if alive {
        // Leave nothing behind on the red path either; the server by exact pid.
        let _ = tmux_on_socket(&tmux_dir, &["kill-server"]);
        if pid_exists(server) {
            // SAFETY: SIGKILL to the one pid this test read from its own server.
            unsafe { libc::kill(server, libc::SIGKILL) };
        }
        let _ = std::fs::remove_dir_all(&tmux_dir);
    }
    assert!(
        !alive,
        "tmux server pid {server} or {tmux_dir:?} outlived the SIGKILL"
    );
}

pub(crate) fn text(out: &Output) -> String {
    format!(
        "status {:?}\nstdout:\n{}\nstderr:\n{}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn json(out: &Output) -> serde_json::Value {
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{e}: {}", text(out)))
}

pub(crate) fn dir_arg(dir: &Path) -> &str {
    dir.to_str().expect("utf-8 scratch path")
}

#[test]
fn fleet_status_exits_nonzero_before_init() {
    let env = FleetEnv::new();
    let out = env.tm(&["fleet", "status", "--dir", dir_arg(&env.dir())]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("MISSING"),
        "{}",
        text(&out)
    );

    let out = env.tm(&["fleet", "status", "--json", "--dir", dir_arg(&env.dir())]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    assert_eq!(json(&out)["complete"], false, "{}", text(&out));
}

#[test]
fn fleet_init_launches_the_architect_and_status_is_complete() {
    let env = FleetEnv::new();
    let dir = env.dir();
    let out = env.tm(&["fleet", "init", "--dir", dir_arg(&dir)]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("started tmux session tm-architect"),
        "{}",
        text(&out)
    );
    // #8878 ruling A: the launch recorded the claude it started, and only it.
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("bound to claude pid"),
        "{}",
        text(&out)
    );
    // #8942: the scratch HOME has no daemon socket, so the bound Architect is
    // not registered — a warning, and init still exits 0.
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("NOT registered with the daemon"),
        "{}",
        text(&out)
    );
    let root = env.home.path().join(MPM_DIR_NAME);
    let records: Vec<_> = std::fs::read_dir(root.join("architect-launch"))
        .expect("the launch record directory")
        .map(|entry| entry.expect("entry").path())
        // #8878 R1: the `<pid>.architect-session` name sidecar sits beside the record.
        .filter(|path| path.extension().is_some_and(|ext| ext == "architect"))
        .collect();
    assert_eq!(records.len(), 1, "{records:?}");
    let pid: u32 = records[0]
        .file_stem()
        .and_then(|stem| stem.to_str())
        .and_then(|stem| stem.parse().ok())
        .expect("a `<pid>.architect` record");
    let record = trusty_mpm::core::architect_launch::ARCHITECT_RECORDS
        .read(&root, pid)
        .expect("the record reads")
        .expect("the record exists");
    assert_eq!(record.pid, pid);
    assert!(trusty_mpm::core::process::process_name_is_claude(pid));
    assert_eq!(
        trusty_mpm::core::architect_launch::architect_session_name(&root, pid).as_deref(),
        Ok("tm-architect")
    );

    // #8436 P4: the launch also starts the poller, whose ROOT is the
    // Architect directory: it writes its log under `<dir>/inbox/`.
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("started poller session tm-architect-poll"),
        "{}",
        text(&out)
    );
    let log = dir.join("inbox/poll.log");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !log.exists() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert!(log.exists(), "the poller wrote no {}", log.display());

    let out = env.tm(&["fleet", "status", "--json", "--dir", dir_arg(&dir)]);
    assert!(out.status.success(), "{}", text(&out));
    let report = json(&out);
    assert_eq!(report["complete"], true, "{}", text(&out));
    assert_eq!(report["session"], "tm-architect");
    assert_eq!(report["binding"]["ok"], true, "{}", text(&out));

    let out = env.tm(&["fleet", "init", "--dir", dir_arg(&dir)]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("Nothing changed"),
        "{}",
        text(&out)
    );
}

/// #8981 regression: a relaunch resumes the prior Architect conversation
/// with no daemon session record — the scratch HOME runs no daemon, which is
/// the state after record a8a726e2 was deleted — and every launch carries
/// `--remote-control`. Then a corrupt conversation record starts fresh and
/// the summary says why.
#[test]
fn fleet_init_resumes_the_prior_conversation_after_the_record_is_gone() {
    let env = FleetEnv::new();
    let dir = env.dir();
    let out = env.tm(&["fleet", "init", "--dir", dir_arg(&dir)]);
    assert!(out.status.success(), "{}", text(&out));
    let first = env.launches(1).first().cloned().unwrap_or_default();
    env.write_transcript(&first);

    env.kill_session("tm-architect");
    let out = env.tm(&["fleet", "init", "--dir", dir_arg(&dir)]);
    assert!(out.status.success(), "{}", text(&out));
    let launches = env.launches(2);
    let second = launches.get(1).cloned().unwrap_or_default();
    let resumed = flag_value(&second, "--resume");
    assert!(
        resumed.is_some(),
        "the relaunch started a fresh conversation: {second:?}\n{}",
        text(&out)
    );
    assert_eq!(
        resumed,
        flag_value(&first, "--session-id"),
        "the relaunch resumed another conversation than the first launch started"
    );
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("resuming conversation"),
        "{}",
        text(&out)
    );
    for argv in [&first, &second] {
        // #9025: the Remote Control session is named after the tmux session.
        assert_eq!(
            argv.get(argv.len().saturating_sub(2)..),
            Some(&["--remote-control".to_owned(), "tm-architect".to_owned()][..]),
            "{argv:?}"
        );
    }

    // Error arm: a corrupt record is set aside, said on stdout and stderr.
    std::fs::write(env.conversation_record(), "{not json").expect("corrupt record");
    env.kill_session("tm-architect");
    let out = env.tm(&["fleet", "init", "--dir", dir_arg(&dir)]);
    assert!(out.status.success(), "{}", text(&out));
    let third = env.launches(3).get(2).cloned().unwrap_or_default();
    assert_eq!(flag_value(&third, "--resume"), None, "{third:?}");
    let fresh = flag_value(&third, "--session-id").expect("a new conversation id");
    assert_ne!(Some(fresh), resumed, "{third:?}");
    for stream in [&out.stdout, &out.stderr] {
        let stream = String::from_utf8_lossy(stream);
        assert!(
            stream.contains("the prior one was not resumed"),
            "{}",
            text(&out)
        );
        assert!(stream.contains("is corrupt"), "{}", text(&out));
    }
}

/// #8981 critic HIGH regression: a resume whose `claude` dies at once fails
/// the run, kills the session it made and clears the conversation record, so
/// the next `tm fleet init` starts a new conversation instead of retrying
/// the dead one on every run.
#[test]
fn fleet_init_clears_the_conversation_record_when_the_resume_fails() {
    let env = FleetEnv::new();
    let dir = env.dir();
    let out = env.tm(&["fleet", "init", "--dir", dir_arg(&dir)]);
    assert!(out.status.success(), "{}", text(&out));
    let first = env.launches(1).first().cloned().unwrap_or_default();
    let id = env.write_transcript(&first).expect("a fresh --session-id");
    assert!(
        env.conversation_record().is_file(),
        "the fresh id is recorded"
    );

    env.kill_session("tm-architect");
    std::fs::write(env.bin.path().join(RESUME_FAILS), "").expect("marker");
    let out = env.tm(&["fleet", "init", "--dir", dir_arg(&dir)]);
    let second = env.launches(2).get(1).cloned().unwrap_or_default();
    assert_eq!(
        flag_value(&second, "--resume"),
        Some(id.as_str()),
        "{second:?}"
    );
    assert!(
        !out.status.success(),
        "a failed resume is a failed run: {}",
        text(&out)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains(&format!(
            "resuming the Architect's conversation {id} failed"
        )),
        "{}",
        text(&out)
    );
    let record = env.conversation_record();
    assert!(
        stderr.contains(&format!("cleared {}", record.display())),
        "the failure names the cleared record: {}",
        text(&out)
    );
    assert!(!record.exists(), "the dead conversation is still recorded");
    assert!(
        !env.has_session("tm-architect"),
        "the failed session was left"
    );

    // The next run starts fresh, even with the resume still failing.
    let out = env.tm(&["fleet", "init", "--dir", dir_arg(&dir)]);
    assert!(out.status.success(), "{}", text(&out));
    let third = env.launches(3).get(2).cloned().unwrap_or_default();
    assert_eq!(flag_value(&third, "--resume"), None, "{third:?}");
    let fresh = flag_value(&third, "--session-id").expect("a new conversation id");
    assert_ne!(fresh, id, "{third:?}");
}

/// #8981 round 2, critic MEDIUM: when tmux cannot say which process runs in
/// the resumed Architect's pane, nothing proves the resume failed, so the
/// session and the conversation record are kept, with a warning naming both.
#[test]
fn fleet_init_keeps_the_resumed_architect_when_its_pane_cannot_be_read() {
    let env = FleetEnv::new();
    env.wrap_tmux();
    let dir = env.dir();
    let out = env.tm(&["fleet", "init", "--dir", dir_arg(&dir)]);
    assert!(out.status.success(), "{}", text(&out));
    let first = env.launches(1).first().cloned().unwrap_or_default();
    let id = env.write_transcript(&first).expect("a fresh --session-id");

    env.kill_session("tm-architect");
    env.mark(PANE_UNREADABLE);
    let out = env.tm(&["fleet", "init", "--dir", dir_arg(&dir)]);
    let second = env.launches(2).get(1).cloned().unwrap_or_default();
    assert_eq!(
        flag_value(&second, "--resume"),
        Some(id.as_str()),
        "{second:?}"
    );
    assert!(
        out.status.success(),
        "an unreadable pane is not a failed resume: {}",
        text(&out)
    );
    let record = env.conversation_record();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("could not tell whether the resumed `claude`")
            && stderr.contains("tmux session tm-architect")
            && stderr.contains(&record.display().to_string()),
        "the warning names the session and the record: {}",
        text(&out)
    );
    assert!(record.is_file(), "the conversation record was cleared");
    assert!(env.has_session("tm-architect"), "the session was killed");
}

/// #8981 round 2, critic LOW: a failed resume whose session tmux will not
/// kill says so, with the command to run, instead of "killed".
#[test]
fn fleet_init_says_so_when_the_failed_resume_session_cannot_be_killed() {
    let env = FleetEnv::new();
    env.wrap_tmux();
    let dir = env.dir();
    let out = env.tm(&["fleet", "init", "--dir", dir_arg(&dir)]);
    assert!(out.status.success(), "{}", text(&out));
    let first = env.launches(1).first().cloned().unwrap_or_default();
    env.write_transcript(&first).expect("a fresh --session-id");

    env.kill_session("tm-architect");
    env.mark(RESUME_FAILS);
    env.mark(KILL_FAILS);
    let out = env.tm(&["fleet", "init", "--dir", dir_arg(&dir)]);
    assert!(
        !out.status.success(),
        "a failed resume is a failed run: {}",
        text(&out)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains(
            "could NOT kill tmux session tm-architect; run `tmux kill-session -t =tm-architect`"
        ),
        "{}",
        text(&out)
    );
    assert!(!stderr.contains("killed tmux session"), "{}", text(&out));
    assert!(
        !env.conversation_record().exists(),
        "the dead conversation is still recorded"
    );
}

/// A stand-in daemon on a unix socket that records each Architect
/// registration and answers it as the daemon does for a bound Architect.
/// #12839: it also serves the managed list the name claim reads, and a
/// resume route that refuses a live protected record by the daemon's rule.
struct FakeDaemon {
    socket: PathBuf,
    requests: Shared<serde_json::Value>,
    /// The records `mpm.managed.list` answers with.
    managed: Shared<serde_json::Value>,
    /// Every method called, in order.
    calls: Shared<String>,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

/// A list the fake daemon and its test share.
type Shared<T> = std::sync::Arc<std::sync::Mutex<Vec<T>>>;

/// The fake daemon's methods: `mpm.managed.register_supervisor`, and
/// (#12839) `mpm.managed.list`, `mpm.sessions.list` and `mpm.managed.resume`.
struct Registrar {
    requests: Shared<serde_json::Value>,
    managed: Shared<serde_json::Value>,
    calls: Shared<String>,
}

impl Registrar {
    /// The daemon's resume of record `params.id`: a live record of a
    /// protected kind is refused with the daemon's own rule and text
    /// (`refuse_protected`, a 409); any other comes back `active`.
    fn resume(
        &self,
        params: &serde_json::Value,
    ) -> Result<serde_json::Value, trusty_common::uds::server::RpcError> {
        use trusty_mpm::session_manager::architect::{ProtectedVerb, refusal, refuses_verbs};
        use trusty_mpm::session_manager::{ManagedSessionState, SessionKind};
        let id = params["id"].as_str().unwrap_or_default();
        let managed = self.managed.lock().expect("managed").clone();
        let Some(record) = managed.iter().find(|r| r["id"] == id) else {
            return Err(trusty_common::uds::server::RpcError::new(
                -32004,
                format!("no session {id}"),
            ));
        };
        let kind: SessionKind =
            serde_json::from_value(record["kind"].clone()).unwrap_or(SessionKind::Ordinary);
        let state = ManagedSessionState::from_wire(record["state"].as_str().unwrap_or_default())
            .expect("a known state");
        let name = record["name"].as_str().unwrap_or_default();
        if refuses_verbs(kind, &state) {
            return Err(trusty_common::uds::server::RpcError::new(
                -32009,
                refusal(name, kind, ProtectedVerb::Resume),
            ));
        }
        let mut resumed = record.clone();
        resumed["state"] = "active".into();
        Ok(resumed)
    }
}

#[async_trait::async_trait]
impl trusty_common::uds::server::RpcFallback for Registrar {
    async fn call(
        &self,
        method: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, trusty_common::uds::server::RpcError> {
        use trusty_mpm::session_manager::{
            ArchitectRegistration, RegisteredSession, RegistrationReport, SessionKind,
        };
        const METHODS: [&str; 4] = [
            "mpm.managed.register_supervisor",
            "mpm.managed.list",
            "mpm.sessions.list",
            "mpm.managed.resume",
        ];
        self.calls.lock().expect("calls").push(method.to_owned());
        match method {
            "mpm.managed.list" => {
                let managed = self.managed.lock().expect("managed").clone();
                return Ok(serde_json::json!({ "sessions": managed }));
            }
            "mpm.sessions.list" => return Ok(serde_json::json!({ "sessions": [] })),
            "mpm.managed.resume" => return self.resume(&params),
            "mpm.managed.register_supervisor" => {}
            _ => {
                return Err(trusty_common::uds::server::RpcError::method_not_found(
                    method, &METHODS,
                ));
            }
        }
        self.requests.lock().expect("requests").push(params.clone());
        let reg: ArchitectRegistration = serde_json::from_value(params)
            .map_err(|e| trusty_common::uds::server::RpcError::invalid_params(e.to_string()))?;
        let row = |name: &str, kind| RegisteredSession {
            id: format!("id-{name}"),
            tmux_name: name.to_owned(),
            kind,
        };
        let mut registered = vec![row(&reg.session, SessionKind::Architect)];
        for helper in [&reg.poll_session, &reg.collector_session]
            .into_iter()
            .flatten()
        {
            registered.push(row(helper, SessionKind::ArchitectAux));
        }
        let report = RegistrationReport {
            registered,
            ..Default::default()
        };
        serde_json::to_value(report)
            .map_err(|e| trusty_common::uds::server::RpcError::internal(e.to_string()))
    }
}

impl FakeDaemon {
    /// Serve at `socket` on a runtime of its own, until dropped.
    fn start(socket: PathBuf) -> Self {
        let requests: Shared<serde_json::Value> = std::sync::Arc::default();
        let managed: Shared<serde_json::Value> = std::sync::Arc::default();
        let calls: Shared<String> = std::sync::Arc::default();
        let registrar = Registrar {
            requests: std::sync::Arc::clone(&requests),
            managed: std::sync::Arc::clone(&managed),
            calls: std::sync::Arc::clone(&calls),
        };
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let (ready_tx, ready) = std::sync::mpsc::channel();
        let bind_at = socket.clone();
        let thread = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime");
            rt.block_on(async move {
                let listener = trusty_common::uds::bind_hardened(&bind_at).expect("bind");
                ready_tx.send(()).expect("ready");
                let router = std::sync::Arc::new(
                    trusty_common::uds::server::RpcRouter::new().fallback(registrar),
                );
                trusty_common::uds::server::serve_until(
                    &listener,
                    router,
                    trusty_common::uds::server::RpcServeOptions::default(),
                    async {
                        let _ = stopped.await;
                    },
                )
                .await;
            });
        });
        ready.recv().expect("the fake daemon bound its socket");
        Self {
            socket,
            requests,
            managed,
            calls,
            stop: Some(stop),
            thread: Some(thread),
        }
    }

    /// The registrations received, in order.
    fn requests(&self) -> Vec<serde_json::Value> {
        self.requests.lock().expect("requests").clone()
    }

    /// Serve `records` from `mpm.managed.list` from now on (#12839).
    fn set_managed(&self, records: Vec<serde_json::Value>) {
        *self.managed.lock().expect("managed") = records;
    }

    /// Every method called so far, in order (#12839).
    fn calls(&self) -> Vec<String> {
        self.calls.lock().expect("calls").clone()
    }
}

impl Drop for FakeDaemon {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// #8981 / #8942 live FAIL: a relaunch registers the Architect and both of
/// its helpers, so `tm ls` lists the `architect` row and the
/// `architect-helper` rows again (the daemon side and the tags are pinned by
/// `a_relaunch_registers_the_architect_and_both_helpers` and
/// `session_table_pins_and_tags_the_architect_row`).
#[test]
fn fleet_init_registers_the_architect_on_a_relaunch() {
    let env = FleetEnv::new();
    let dir = env.dir();
    let daemon = FakeDaemon::start(env.tmux_dir.path().join("d.sock"));
    let out = env.tm_with_socket(
        &["fleet", "init", "--dir", dir_arg(&dir)],
        Some(&daemon.socket),
    );
    assert!(out.status.success(), "{}", text(&out));
    let first = env.launches(1).first().cloned().unwrap_or_default();
    env.write_transcript(&first);

    env.kill_session("tm-architect");
    let out = env.tm_with_socket(
        &["fleet", "init", "--dir", dir_arg(&dir)],
        Some(&daemon.socket),
    );
    assert!(out.status.success(), "{}", text(&out));
    let second = env.launches(2).get(1).cloned().unwrap_or_default();
    assert!(
        flag_value(&second, "--resume").is_some(),
        "not a relaunch: {second:?}"
    );

    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains(
            "registered tm-architect with the daemon as the Architect (record id-tm-architect; \
             helpers: tm-architect-poll, tm-architect-collector)"
        ),
        "{}",
        text(&out)
    );
    let requests = daemon.requests();
    assert_eq!(
        requests.len(),
        2,
        "one registration per launch: {requests:?}"
    );
    let canonical = std::fs::canonicalize(&dir).expect("architect dir");
    let relaunch = &requests[1];
    assert_eq!(relaunch["session"], "tm-architect", "{relaunch}");
    assert_eq!(relaunch["poll_session"], "tm-architect-poll", "{relaunch}");
    assert_eq!(
        relaunch["collector_session"], "tm-architect-collector",
        "{relaunch}"
    );
    let sent = relaunch["dir"].as_str().map(std::fs::canonicalize);
    assert!(
        sent.is_some_and(|d| d.ok() == Some(canonical.clone())),
        "{relaunch}"
    );
}

/// #8878 R1: `--session` names the Architect's session, its poller
/// (`<name>-poll`) and the launch record, and `status` without the flag
/// finds all three; no `tm-architect` session is started.
#[test]
fn fleet_init_with_a_session_override_names_every_session() {
    let env = FleetEnv::new();
    let dir = env.dir();
    let out = env.tm(&[
        "fleet",
        "init",
        "--session",
        "tm-sup-x",
        "--dir",
        dir_arg(&dir),
    ]);
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(out.status.success(), "{}", text(&out));
    for want in [
        "started tmux session tm-sup-x on",
        "bound to claude pid",
        "started poller session tm-sup-x-poll",
        "`[supervisor] session = \"tm-sup-x\"`",
    ] {
        assert!(stdout.contains(want), "{want}: {}", text(&out));
    }
    let has = |name: &str| {
        Command::new("tmux")
            .args([
                "has-session",
                "-t",
                &trusty_common::tmux::exact_session_target(name),
            ])
            .env("TMUX_TMPDIR", env.tmux_dir.path())
            .env_remove("TMUX")
            .env_remove("TMUX_SOCKET")
            .status()
            .expect("tmux")
            .success()
    };
    assert!(has("tm-sup-x") && has("tm-sup-x-poll"));
    assert!(!has("tm-architect") && !has("tm-architect-poll"));

    let root = env.home.path().join(MPM_DIR_NAME);
    let pid: u32 = std::fs::read_dir(root.join("architect-launch"))
        .expect("record dir")
        .filter_map(|e| {
            e.ok()?
                .path()
                .file_name()?
                .to_str()?
                .strip_suffix(".architect")?
                .parse()
                .ok()
        })
        .next()
        .expect("a launch record");
    assert_eq!(
        trusty_mpm::core::architect_launch::architect_session_name(&root, pid).as_deref(),
        Ok("tm-sup-x")
    );

    let out = env.tm(&["fleet", "status", "--json", "--dir", dir_arg(&dir)]);
    assert!(out.status.success(), "{}", text(&out));
    let report = json(&out);
    assert_eq!(report["session"], "tm-sup-x", "{}", text(&out));
    assert_eq!(report["binding"]["ok"], true, "{}", text(&out));

    // Item 6: a re-run against the running session in the same directory.
    let out = env.tm(&["fleet", "init", "--dir", dir_arg(&dir)]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("Nothing changed"),
        "{}",
        text(&out)
    );
}

/// #8878 R1 item 2: an invalid `--session` refuses before any write.
#[test]
fn fleet_init_refuses_an_invalid_session_name_before_writing() {
    let env = FleetEnv::new();
    for bad in ["tm:arch", "tm arch", ""] {
        let out = env.tm(&[
            "fleet",
            "init",
            "--session",
            bad,
            "--dir",
            dir_arg(&env.dir()),
        ]);
        assert!(!out.status.success(), "{bad:?}: {}", text(&out));
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("invalid --session"),
            "{}",
            text(&out)
        );
        assert!(!env.dir().exists(), "{bad:?}: {}", text(&out));
        assert!(
            !env.home
                .path()
                .join(MPM_DIR_NAME)
                .join("config.toml")
                .exists()
        );
    }
}

/// #10459 (DOC-86 §5): `tm fleet init` refuses the Architect on a Claude Code
/// older than v2.1.295, and on a version it cannot read or parse, before it
/// writes the project's hooks or starts a session.
#[test]
fn fleet_init_refuses_an_old_claude_code() {
    for (setup, cause) in [
        (Some("2.1.294 (Claude Code)\n"), "older than v2.1.295"),
        (Some("Claude Code\n"), "printed no version"),
        (None, "cannot read the Claude Code version"),
    ] {
        let env = FleetEnv::new();
        match setup {
            Some(version) => {
                std::fs::write(env.bin.path().join(CLAUDE_VERSION), version).unwrap();
            }
            None => env.mark(VERSION_FAILS),
        }
        let dir = env.dir();
        let out = env.tm(&["fleet", "init", "--dir", dir_arg(&dir)]);
        assert!(!out.status.success(), "{cause}: {}", text(&out));
        assert!(text(&out).contains(cause), "{cause}: {}", text(&out));
        assert!(!env.has_session("tm-architect"), "{cause}: {}", text(&out));
        assert!(
            !dir.join(".claude/settings.json").exists(),
            "{cause}: hooks were written before the refusal"
        );
    }
}

/// #8436 P4, fail closed: a poller that does not start is a FAILED step and
/// exit 1, never an ok report. Two arms: the start script fails, and it exits
/// 0 without starting a session. An edited script is kept, so each arm plants
/// its own.
#[test]
fn fleet_init_fails_closed_when_the_poller_does_not_start() {
    for (script, cause) in [
        (
            "echo 'no poller for you' >&2\nexit 7\n",
            "no poller for you",
        ),
        ("exit 0\n", "tm-architect-poll is not running"),
    ] {
        let env = FleetEnv::new();
        let dir = env.dir();
        std::fs::create_dir_all(dir.join("scripts")).unwrap();
        std::fs::write(dir.join("scripts/start-fleet-poll.sh"), script).unwrap();
        let out = env.tm(&["fleet", "init", "--dir", dir_arg(&dir)]);
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert_eq!(out.status.code(), Some(1), "{}", text(&out));
        assert!(
            stdout.contains("FAILED     poller start:"),
            "{}",
            text(&out)
        );
        assert!(stdout.contains(cause), "{}", text(&out));
        assert!(!stdout.contains("Architect set up"), "{}", text(&out));
        assert_eq!(
            std::fs::read_to_string(dir.join("scripts/start-fleet-poll.sh")).unwrap(),
            script,
            "the edited script was overwritten"
        );
    }
}

/// #8436 P4 fix: a poller whose pane is dead (a crashed `python3` under
/// `remain-on-exit on`) is a FAILED step, both right after the start and on a
/// later run that finds the session in this directory.
#[test]
fn fleet_init_fails_when_the_poller_pane_is_dead() {
    let env = FleetEnv::new();
    let dir = env.dir();
    std::fs::create_dir_all(dir.join("scripts")).unwrap();
    let script = "tmux new-session -d -s \"$ARCHITECT_POLL_SESSION\" -c \"$PWD\" \
                  'sleep 0.2; exit 3' \\; set-option -w remain-on-exit on\n";
    std::fs::write(dir.join("scripts/start-fleet-poll.sh"), script).unwrap();
    for run in ["first", "second"] {
        let out = env.tm(&["fleet", "init", "--dir", dir_arg(&dir)]);
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert_eq!(out.status.code(), Some(1), "{run} run: {}", text(&out));
        assert!(stdout.contains("FAILED"), "{run} run: {}", text(&out));
        assert!(stdout.contains("pane is dead"), "{run} run: {}", text(&out));
        assert!(!stdout.contains("Architect set up"), "{}", text(&out));
    }
}

/// A read-only launch record directory under `root`, restored on drop.
///
/// #11270: the shim's grant lives in `architect-launch/launch-grants`, so a
/// file in place of the record directory now fails the grant before
/// `claude` starts. A writable grant directory under a read-only record
/// directory fails only the record write, after `claude` starts.
struct ReadOnlyRecords(PathBuf);

impl ReadOnlyRecords {
    fn new(root: &Path) -> Self {
        use std::os::unix::fs::PermissionsExt as _;
        let records = root.join("architect-launch");
        std::fs::create_dir_all(records.join("launch-grants")).unwrap();
        std::fs::set_permissions(&records, std::fs::Permissions::from_mode(0o500)).unwrap();
        // #12513: a writable directory (e.g. run as root) would let the record
        // write succeed and fail the caller on an unrelated assertion.
        let probe = records.join("write-probe");
        assert!(
            std::fs::write(&probe, "").is_err(),
            "{} accepts writes at mode 0500; run the test as a non-root user",
            records.display()
        );
        Self(records)
    }
}

impl Drop for ReadOnlyRecords {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o700));
    }
}

/// #10448 Fail-Open Check: a launch record that cannot be written fails
/// `init` with the record path and the OS error, and kills the session, so no
/// Architect runs unbound. It was a warning and exit 0, and the unbound
/// Architect ran on. A read-only launch record directory makes the write fail.
#[test]
fn fleet_init_fails_and_stops_the_architect_when_its_record_cannot_be_written() {
    let env = FleetEnv::new();
    let dir = env.dir();
    let root = env.home.path().join(MPM_DIR_NAME);
    let _records = ReadOnlyRecords::new(&root);
    let out = env.tm(&["fleet", "init", "--dir", dir_arg(&dir)]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("the Architect was started but NOT bound"),
        "{}",
        text(&out)
    );
    assert!(
        stderr.contains("cannot write the Architect launch record")
            && stderr.contains(&format!("{}/", root.join("architect-launch").display()))
            && stderr.contains("os error"),
        "{}",
        text(&out)
    );
    assert!(
        stderr.contains("killed tmux session tm-architect, so no Architect runs unbound"),
        "{}",
        text(&out)
    );
    assert!(
        !env.has_session("tm-architect"),
        "the unbound session runs on"
    );
    assert!(!env.has_session("tm-architect-poll"), "the poller started");
    // #10783: take the PID tm bound from its own error, not the fake's PID
    // log — the kill can land before the fake `claude` appends its line.
    let pid: u32 = stderr
        .split("for claude pid ")
        .nth(1)
        .and_then(|rest| rest.split(':').next()?.trim().parse().ok())
        .unwrap_or_else(|| panic!("the fake claude started: {}", text(&out)));
    wait_gone(pid);
}

/// #12378 Fail-Open Check: when the shim stops its unrecorded `claude` and
/// its note cannot be read, `init` finds no `claude`, cannot rule out the
/// shim's failure, and exits 1. It warned and exited 0.
#[test]
fn fleet_init_fails_when_no_claude_appears_and_the_shim_note_cannot_be_read_12378() {
    assert_unrecorded_init_fails(
        NOTE_UNREADABLE,
        &[
            "the launch shim's record note could not be read",
            "note unreadable",
        ],
    );
}

/// #12378 Fail-Open Check: when the shim stops its unrecorded `claude` and
/// cannot write its note, `init` finds no `claude`, no note and no live shim
/// launch record, and exits 1. It warned and exited 0.
#[test]
fn fleet_init_fails_when_no_claude_appears_and_the_shim_never_wrote_its_note_12378() {
    assert_unrecorded_init_fails(
        NOTE_UNWRITTEN,
        &["no live process holds the launch shim's record for tm-architect"],
    );
}

/// `init` with a read-only launch record directory and `marker` set on the
/// wrapped tmux exits 1, its stderr holds each of `needles`, and nothing of
/// the Architect runs afterwards (#12378).
///
/// What: the shim's record write fails on the read-only directory, and
/// [`PANE_UNREADABLE`] makes `init`'s pane probe find no `claude` at once.
/// #12513: without it, `init` could find the shim's `claude` before the shim
/// stopped it and fail on its own record write instead (always on macOS).
fn assert_unrecorded_init_fails(marker: &str, needles: &[&str]) {
    let env = FleetEnv::new();
    let dir = env.dir();
    let _records = ReadOnlyRecords::new(&env.home.path().join(MPM_DIR_NAME));
    env.wrap_tmux();
    env.mark(PANE_UNREADABLE);
    env.mark(marker);
    let out = env.tm(&["fleet", "init", "--dir", dir_arg(&dir)]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("the Architect was started but NOT bound")
            && needles.iter().all(|n| stderr.contains(n)),
        "{}",
        text(&out)
    );
    assert!(!env.has_session("tm-architect"), "{}", text(&out));
    assert!(!env.has_session("tm-architect-poll"), "the poller started");
    for pid in launch_pids(&env) {
        wait_gone(pid);
    }
}

/// #11270: a launch grant that cannot be written fails `init` before the
/// `claude` line is typed, and kills the session it created, so no Architect
/// runs ungranted or unbound. A file in place of the grant directory makes
/// the grant write fail; the record directory itself stays writable.
#[test]
fn fleet_init_fails_and_stops_the_architect_when_its_grant_cannot_be_written_11270() {
    let env = FleetEnv::new();
    let dir = env.dir();
    let records = env.home.path().join(MPM_DIR_NAME).join("architect-launch");
    std::fs::create_dir_all(&records).unwrap();
    std::fs::write(records.join("launch-grants"), "not a directory\n").unwrap();
    let out = env.tm(&["fleet", "init", "--dir", dir_arg(&dir)]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("the Architect launch could not be granted")
            && stderr.contains("the Architect launch grant could not be written"),
        "{}",
        text(&out)
    );
    assert!(
        !env.has_session("tm-architect"),
        "the ungranted session runs on: {}",
        text(&out)
    );
    assert!(!env.has_session("tm-architect-poll"), "the poller started");
    let pids = launch_pids(&env);
    for &pid in &pids {
        wait_gone(pid);
    }
    assert!(pids.is_empty(), "claude started without a grant: {pids:?}");
}

/// #8436: `--dir` goes through the same preflight as the default, so the
/// binary refuses `$HOME` and writes no grant.
#[test]
fn fleet_init_refuses_the_home_directory_before_writing() {
    let env = FleetEnv::new();
    let home = env.home.path();
    let out = env.tm(&["fleet", "init", "--no-launch", "--dir", dir_arg(home)]);
    assert!(!out.status.success(), "{}", text(&out));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("it is your home directory"),
        "{}",
        text(&out)
    );
    assert!(
        !home.join(MPM_DIR_NAME).join("config.toml").exists(),
        "the grant was written: {}",
        text(&out)
    );
    assert!(!home.join(".trusty-mpm.toml").exists(), "{}", text(&out));
}

/// #9092 ruling D6f: `relaunch` stops the bound `claude`, starts a new one
/// with the flags `init` used, records it in place of the old one, and
/// re-registers the Architect.
#[test]
fn fleet_relaunch_restarts_the_architect_and_rebinds_it() {
    let env = FleetEnv::new();
    let dir = env.dir();
    let daemon = FakeDaemon::start(env.tmux_dir.path().join("d.sock"));
    let init = ["fleet", "init", "--dir", dir_arg(&dir)];
    let out = env.tm_with_socket(&init, Some(&daemon.socket));
    assert!(out.status.success(), "{}", text(&out));
    let first = env.launches(1).first().cloned().unwrap_or_default();
    let conversation = env.write_transcript(&first).expect("a fresh --session-id");
    let [old] = env.recorded_pids()[..] else {
        panic!("one launch record: {:?}", env.recorded_pids());
    };

    let relaunch = ["fleet", "relaunch", "--dir", dir_arg(&dir)];
    let out = env.tm_with_socket(&relaunch, Some(&daemon.socket));
    assert!(out.status.success(), "{}", text(&out));
    let stdout = String::from_utf8_lossy(&out.stdout);
    for want in [
        format!("stopped the bound `claude` pid {old} in tmux session tm-architect"),
        format!("removed the replaced launch record of claude pid {old}"),
        "registered tm-architect with the daemon as the Architect".to_owned(),
        "Architect relaunched in tmux session tm-architect".to_owned(),
    ] {
        assert!(stdout.contains(&want), "{want}: {}", text(&out));
    }

    let second = env.launches(2).get(1).cloned().unwrap_or_default();
    assert_eq!(flag_value(&second, "--resume"), Some(conversation.as_str()));
    assert_eq!(launch_flags(&second), launch_flags(&first), "{second:?}");
    assert_eq!(
        flag_value(&second, "--model"),
        flag_value(&first, "--model")
    );
    let [new] = env.recorded_pids()[..] else {
        panic!("one launch record: {:?}", env.recorded_pids());
    };
    assert_ne!(new, old);
    assert!(
        stdout.contains(&format!("bound to claude pid {new}")),
        "{}",
        text(&out)
    );
    assert!(!trusty_mpm::core::process::process_name_is_claude(old));
    assert_eq!(env.status_json()["binding"]["ok"], true);
    assert_eq!(daemon.requests().len(), 2, "init and relaunch register");
}

/// #9025: `tm fleet init` names the session, and its Remote Control
/// session, after the tmux session it starts — an overridden name included.
#[test]
fn fleet_init_names_the_remote_session_after_its_tmux_session() {
    let env = FleetEnv::new();
    let dir = env.dir();
    let init = [
        "fleet",
        "init",
        "--session",
        "tm-sup-r",
        "--dir",
        dir_arg(&dir),
    ];
    let out = env.tm(&init);
    assert!(out.status.success(), "{}", text(&out));
    let argv = env.launches(1).first().cloned().unwrap_or_default();
    assert_eq!(flag_value(&argv, "--name"), Some("tm-sup-r"), "{argv:?}");
    assert_eq!(
        flag_value(&argv, "--remote-control"),
        Some("tm-sup-r"),
        "{argv:?}"
    );
}

/// #9025: `tm fleet relaunch` starts the new `claude` under the tmux
/// session's name too.
#[test]
fn fleet_relaunch_names_the_remote_session_after_its_tmux_session() {
    let env = FleetEnv::new();
    let dir = env.dir();
    let daemon = FakeDaemon::start(env.tmux_dir.path().join("d.sock"));
    let init = ["fleet", "init", "--dir", dir_arg(&dir)];
    let out = env.tm_with_socket(&init, Some(&daemon.socket));
    assert!(out.status.success(), "{}", text(&out));
    let relaunch = ["fleet", "relaunch", "--dir", dir_arg(&dir)];
    let out = env.tm_with_socket(&relaunch, Some(&daemon.socket));
    assert!(out.status.success(), "{}", text(&out));
    let second = env.launches(2).get(1).cloned().unwrap_or_default();
    assert_eq!(
        flag_value(&second, "--name"),
        Some("tm-architect"),
        "{second:?}"
    );
    assert_eq!(
        flag_value(&second, "--remote-control"),
        Some("tm-architect"),
        "{second:?}"
    );
}

/// #10033 owner ruling D8a: inside a Claude Code session `relaunch` refuses
/// before it reads anything, so the bound `claude` keeps running and no new
/// one starts. The marker value is never printed.
#[test]
fn fleet_relaunch_refuses_inside_a_claude_code_session() {
    let env = FleetEnv::new();
    let dir = env.dir();
    let daemon = FakeDaemon::start(env.tmux_dir.path().join("d.sock"));
    let init = ["fleet", "init", "--dir", dir_arg(&dir)];
    let out = env.tm_with_socket(&init, Some(&daemon.socket));
    assert!(out.status.success(), "{}", text(&out));
    let [old] = env.recorded_pids()[..] else {
        panic!("one launch record: {:?}", env.recorded_pids());
    };

    let relaunch = ["fleet", "relaunch", "--dir", dir_arg(&dir)];
    let markers = [
        ("CLAUDECODE", OsStr::new("1")),
        ("CLAUDE_CODE_SESSION_ID", OsStr::new("d8a-session-value")),
    ];
    let out = env.tm_in_session(&relaunch, Some(&daemon.socket), &markers);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("inside a Claude Code session")
            && stderr.contains("`CLAUDECODE` is set")
            && stderr.contains("`CLAUDE_CODE_SESSION_ID` is set"),
        "{}",
        text(&out)
    );
    assert!(!stderr.contains("d8a-session-value"), "{}", text(&out));
    assert!(!String::from_utf8_lossy(&out.stdout).contains("stopped"));
    assert_eq!(env.recorded_pids(), vec![old]);
    assert!(trusty_mpm::core::process::process_name_is_claude(old));
    assert_eq!(env.launches(1).len(), 1, "a second claude was started");
    assert_eq!(daemon.requests().len(), 1, "only init registers");
}

/// #10033: a marker tm cannot read refuses too (fail closed), naming why.
#[test]
fn fleet_relaunch_refuses_an_unreadable_session_marker() {
    use std::os::unix::ffi::OsStrExt;
    let env = FleetEnv::new();
    let dir = env.dir();
    std::fs::create_dir_all(&dir).unwrap();
    let relaunch = ["fleet", "relaunch", "--dir", dir_arg(&dir)];
    let markers = [("CLAUDE_PID", OsStr::from_bytes(b"\xff\xfe"))];
    let out = env.tm_in_session(&relaunch, None, &markers);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("`CLAUDE_PID` is set but its value is not UTF-8"),
        "{}",
        text(&out)
    );
    // Refused before the directory is read: no PM-profile refusal.
    assert!(
        !stderr.contains("would run the PM profile"),
        "{}",
        text(&out)
    );
}

/// #9092: the reported state — a bare `tm` replaced the Architect's `claude`
/// with one no record names — is unbound; `relaunch` binds it again and
/// removes the dead launch's records.
#[test]
fn fleet_relaunch_rebinds_a_replaced_claude() {
    let env = FleetEnv::new();
    let dir = env.dir();
    let out = env.tm(&["fleet", "init", "--dir", dir_arg(&dir)]);
    assert!(out.status.success(), "{}", text(&out));
    let [launched] = env.recorded_pids()[..] else {
        panic!("one launch record: {:?}", env.recorded_pids());
    };
    kill_and_wait(launched);
    let fake = env.bin.path().join("claude").display().to_string();
    env.send_line("tm-architect", &format!("{fake} --replaced"));
    let replaced = env
        .claude_pid_with("--replaced")
        .expect("the replacing claude");
    assert_eq!(env.status_json()["binding"]["ok"], false, "the #9092 state");

    let out = env.tm(&["fleet", "relaunch", "--dir", dir_arg(&dir)]);
    assert!(out.status.success(), "{}", text(&out));
    let stdout = String::from_utf8_lossy(&out.stdout);
    for want in [
        format!("stopped the unbound `claude` pid {replaced}"),
        format!("removed the replaced launch record of claude pid {launched}"),
    ] {
        assert!(stdout.contains(&want), "{want}: {}", text(&out));
    }
    let [new] = env.recorded_pids()[..] else {
        panic!("one launch record: {:?}", env.recorded_pids());
    };
    assert!(new != launched && new != replaced, "{new}");
    assert!(!trusty_mpm::core::process::process_name_is_claude(replaced));
    assert_eq!(env.status_json()["binding"]["ok"], true);
}

/// #9092: with no launch record at all (the recovery case), `relaunch`
/// still restarts and records the Architect.
#[test]
fn fleet_relaunch_binds_when_no_prior_record_exists() {
    let env = FleetEnv::new();
    let dir = env.dir();
    let out = env.tm(&["fleet", "init", "--dir", dir_arg(&dir)]);
    assert!(out.status.success(), "{}", text(&out));
    std::fs::remove_dir_all(env.home.path().join(MPM_DIR_NAME).join("architect-launch")).unwrap();
    assert_eq!(env.status_json()["binding"]["ok"], false);

    let out = env.tm(&["fleet", "relaunch", "--dir", dir_arg(&dir)]);
    assert!(out.status.success(), "{}", text(&out));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("stopped the unbound `claude` pid"),
        "{}",
        text(&out)
    );
    assert!(!stdout.contains("removed the replaced"), "{}", text(&out));
    assert_eq!(env.recorded_pids().len(), 1, "{:?}", env.recorded_pids());
    assert_eq!(env.status_json()["binding"]["ok"], true);
}

/// #10357: a reboot leaves neither session; `init` starts the Architect and
/// its poller and registers both, and a second `init` starts no second poller.
#[test]
fn fleet_init_restores_the_poller_after_a_reboot() {
    let env = FleetEnv::new();
    let dir = env.dir();
    let daemon = FakeDaemon::start(env.tmux_dir.path().join("d.sock"));
    let init = ["fleet", "init", "--dir", dir_arg(&dir)];
    let out = env.tm_with_socket(&init, Some(&daemon.socket));
    assert!(out.status.success(), "{}", text(&out));

    env.kill_session("tm-architect");
    env.kill_session("tm-architect-poll");
    let out = env.tm_with_socket(&init, Some(&daemon.socket));
    assert!(out.status.success(), "{}", text(&out));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("started poller session tm-architect-poll"),
        "{}",
        text(&out)
    );
    assert!(env.has_session("tm-architect-poll"));
    let requests = daemon.requests();
    assert_eq!(
        requests[1]["poll_session"], "tm-architect-poll",
        "{requests:?}"
    );

    let out = env.tm_with_socket(&init, Some(&daemon.socket));
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        String::from_utf8_lossy(&out.stdout)
            .contains("poller session tm-architect-poll is running"),
        "{}",
        text(&out)
    );
}

/// #10357 regression: the poller died with the reboot while the Architect
/// came back; `relaunch` binds the Architect and restarts its poller once, so
/// the registration that follows records the `tm-architect-poll` helper.
#[test]
fn fleet_relaunch_restores_a_missing_poller() {
    let env = FleetEnv::new();
    let dir = env.dir();
    let out = env.tm(&["fleet", "init", "--dir", dir_arg(&dir)]);
    assert!(out.status.success(), "{}", text(&out));
    env.kill_session("tm-architect-poll");

    let relaunch = ["fleet", "relaunch", "--dir", dir_arg(&dir)];
    let out = env.tm(&relaunch);
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("started poller session tm-architect-poll"),
        "{}",
        text(&out)
    );
    assert!(env.has_session("tm-architect-poll"), "{}", text(&out));

    let out = env.tm(&relaunch);
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        String::from_utf8_lossy(&out.stdout)
            .contains("poller session tm-architect-poll is running"),
        "{}",
        text(&out)
    );
}

/// #12839 (ruling D86): an absent session resumes only a stopped record the
/// daemon names; with no daemon to read that record from, `relaunch` exits 1
/// naming `tm fleet init`, and writes nothing.
#[test]
fn fleet_relaunch_refuses_without_a_session() {
    let env = FleetEnv::new();
    let dir = env.dir();
    let out = env.tm(&["fleet", "init", "--no-launch", "--dir", dir_arg(&dir)]);
    assert!(out.status.success(), "{}", text(&out));

    let out = env.tm(&["fleet", "relaunch", "--dir", dir_arg(&dir)]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("no tmux session tm-architect runs")
            && stderr.contains("its stopped record cannot be read")
            && stderr.contains("tm fleet init"),
        "{}",
        text(&out)
    );
    assert!(env.recorded_pids().is_empty());
    assert!(!env.has_session("tm-architect"));
    let argv = std::fs::read_to_string(env.bin.path().join(ARGV_LOG)).unwrap_or_default();
    assert!(!argv.contains("--model"), "a claude was started: {argv}");
}

/// #12839 (ruling D86): after a reboot no `tm-architect` session or poller
/// runs and the daemon holds the Architect's record `stopped`. `relaunch`
/// starts the Architect on the conversation it had, restarts its poller and
/// registers that same record. The daemon's resume route, which refuses a
/// live `supervisor` record, is never asked.
#[test]
fn fleet_relaunch_starts_a_stopped_architect_and_registers_its_record_12839() {
    use trusty_mpm::session_manager::ManagedSessionId;
    use trusty_mpm::session_manager::architect_floor::ARCHITECT_ROLE;
    let env = FleetEnv::new();
    let dir = env.dir();
    let daemon = FakeDaemon::start(env.tmux_dir.path().join("d.sock"));
    let init = ["fleet", "init", "--dir", dir_arg(&dir)];
    let out = env.tm_with_socket(&init, Some(&daemon.socket));
    assert!(out.status.success(), "{}", text(&out));
    let first = env.launches(1).first().cloned().unwrap_or_default();
    let conversation = env.write_transcript(&first).expect("a fresh --session-id");

    // The reboot: no Architect, no poller; the daemon's record is stopped.
    env.kill_session("tm-architect");
    if env.has_session("tm-architect-poll") {
        env.kill_session("tm-architect-poll");
    }
    let canonical = std::fs::canonicalize(&dir).expect("architect dir");
    let id = ManagedSessionId::for_architect(&canonical, ARCHITECT_ROLE).to_string();
    daemon.set_managed(vec![serde_json::json!({
        "id": id, "name": "tm-architect", "state": "stopped", "kind": "supervisor",
        "workspace_path": canonical, "cwd": canonical,
    })]);

    let relaunch = ["fleet", "relaunch", "--dir", dir_arg(&dir)];
    let out = env.tm_with_socket(&relaunch, Some(&daemon.socket));
    assert!(out.status.success(), "{}", text(&out));
    let stdout = String::from_utf8_lossy(&out.stdout);
    for want in [
        format!("created it for the stopped Architect record {id}"),
        "started poller session tm-architect-poll".to_owned(),
        "registered tm-architect with the daemon as the Architect".to_owned(),
        "Architect relaunched in tmux session tm-architect".to_owned(),
    ] {
        assert!(stdout.contains(&want), "{want}: {}", text(&out));
    }
    assert!(env.has_session("tm-architect") && env.has_session("tm-architect-poll"));
    let second = env.launches(2).get(1).cloned().unwrap_or_default();
    assert_eq!(flag_value(&second, "--resume"), Some(conversation.as_str()));
    assert_eq!(launch_flags(&second), launch_flags(&first), "{second:?}");
    assert_eq!(env.status_json()["binding"]["ok"], true);

    let calls = daemon.calls();
    assert!(
        !calls.iter().any(|c| c == "mpm.managed.resume"),
        "asked the daemon to resume: {calls:?}"
    );
    let requests = daemon.requests();
    assert_eq!(
        requests.len(),
        2,
        "init and relaunch register: {requests:?}"
    );
    // The daemon upserts a registration under the Architect id of its dir.
    let sent = requests[1]["dir"].as_str().map(std::fs::canonicalize);
    let sent = sent.and_then(Result::ok).expect("the registration's dir");
    assert_eq!(
        ManagedSessionId::for_architect(&sent, ARCHITECT_ROLE).to_string(),
        id
    );
}

/// #9092: a directory that would run the PM profile is refused before tmux
/// is read.
#[test]
fn fleet_relaunch_refuses_a_pm_dir() {
    let env = FleetEnv::new();
    let dir = env.dir();
    std::fs::create_dir_all(&dir).unwrap();
    let out = env.tm(&["fleet", "relaunch", "--dir", dir_arg(&dir)]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("would run the PM profile"),
        "{}",
        text(&out)
    );
    assert!(env.recorded_pids().is_empty());
}

/// #9092 failure path: a new `claude` that cannot be recorded is exit 1, and
/// `status` reads it as unbound. #10448: the new `claude` is stopped. A
/// read-only launch record directory makes the record fail.
#[test]
fn fleet_relaunch_exits_1_when_the_new_claude_cannot_be_recorded() {
    let env = FleetEnv::new();
    let dir = env.dir();
    let out = env.tm(&["fleet", "init", "--dir", dir_arg(&dir)]);
    assert!(out.status.success(), "{}", text(&out));
    let old = only_record(&env);
    let records = env.home.path().join(MPM_DIR_NAME).join("architect-launch");
    std::fs::remove_dir_all(&records).unwrap();
    let _records = ReadOnlyRecords::new(&env.home.path().join(MPM_DIR_NAME));

    let out = env.tm(&["fleet", "relaunch", "--dir", dir_arg(&dir)]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    // #10448: the error names the record and the OS error, and the new
    // `claude` is stopped instead of running unbound.
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("is NOT bound"), "{}", text(&out));
    assert!(
        stderr.contains(&format!("{}/", records.display())) && stderr.contains("os error"),
        "{}",
        text(&out)
    );
    // #12442: take the stopped PID from tm's own error, not the fake's PID
    // log — the shim SIGTERMs its unrecorded child at spawn, which can land
    // before the fake `claude` appends its line (as #10783 for `init`).
    let stopped = ", so no Architect runs unbound";
    let new: u32 = stderr
        .split(stopped)
        .next()
        .filter(|head| head.len() < stderr.len())
        .and_then(|head| {
            head.rsplit("stopped claude pid ")
                .next()?
                .trim()
                .parse()
                .ok()
        })
        .unwrap_or_else(|| panic!("no stopped new claude: {}", text(&out)));
    assert_ne!(
        new,
        old,
        "the old claude was named as the new: {}",
        text(&out)
    );
    assert!(
        stderr.contains(&format!("stopped claude pid {old} in tmux session")),
        "{}",
        text(&out)
    );
    wait_gone(new);
    wait_gone(old);
    assert!(
        env.has_session("tm-architect"),
        "relaunch keeps the session"
    );
    let status = env.status_json();
    assert_eq!(status["binding"]["ok"], false);
    assert_eq!(status["complete"], false);
}

/// The PIDs of the fake `claude`'s Architect launches, in start order.
pub(crate) fn launch_pids(env: &FleetEnv) -> Vec<u32> {
    std::fs::read_to_string(env.bin.path().join(PID_LOG))
        .unwrap_or_default()
        .lines()
        .filter(|l| l.split_whitespace().any(|w| w == "--model"))
        .filter_map(|l| l.split_whitespace().next()?.parse().ok())
        .collect()
}

/// Wait up to 10 s for `pid` to exit; panics when it still runs.
pub(crate) fn wait_gone(pid: u32) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while trusty_mpm::core::process::is_process_alive(pid) && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert!(
        !trusty_mpm::core::process::is_process_alive(pid),
        "claude pid {pid} still runs"
    );
}

/// The one launch record's PID; panics unless there is exactly one.
fn only_record(env: &FleetEnv) -> u32 {
    let [pid] = env.recorded_pids()[..] else {
        panic!("one launch record: {:?}", env.recorded_pids());
    };
    pid
}

/// The `--model` lines in the fake `claude`'s argv log: one per launch.
fn launch_count(env: &FleetEnv) -> usize {
    std::fs::read_to_string(env.bin.path().join(ARGV_LOG))
        .unwrap_or_default()
        .lines()
        .filter(|l| l.split_whitespace().any(|w| w == "--model"))
        .count()
}

/// #9092 critic HIGH: a split Architect session's active pane is not the
/// Architect's, so `relaunch` refuses before it signals or types anything.
#[test]
fn fleet_relaunch_refuses_a_split_architect_session() {
    let env = FleetEnv::new();
    let dir = env.dir();
    let out = env.tm(&["fleet", "init", "--dir", dir_arg(&dir)]);
    assert!(out.status.success(), "{}", text(&out));
    let old = only_record(&env);
    let split = Command::new("tmux")
        .args([
            "split-window",
            "-t",
            &trusty_common::tmux::exact_window_target("tm-architect"),
        ])
        .env("TMUX_TMPDIR", env.tmux_dir.path())
        .env_remove("TMUX")
        .env_remove("TMUX_SOCKET")
        .status()
        .expect("tmux");
    assert!(split.success(), "split-window");

    let out = env.tm(&["fleet", "relaunch", "--dir", dir_arg(&dir)]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("has 2 panes"),
        "{}",
        text(&out)
    );
    assert!(
        trusty_mpm::core::process::process_name_is_claude(old),
        "the Architect was stopped"
    );
    assert_eq!(launch_count(&env), 1, "a claude was started");
    assert_eq!(only_record(&env), old);
}

/// #9092 critic HIGH: a launch that cannot be prepared — here the prompt
/// file cannot be written, since `TMPDIR` names a file — refuses before the
/// running Architect is stopped.
#[test]
fn fleet_relaunch_stops_nothing_when_the_launch_cannot_be_prepared() {
    let env = FleetEnv::new();
    let dir = env.dir();
    let out = env.tm(&["fleet", "init", "--dir", dir_arg(&dir)]);
    assert!(out.status.success(), "{}", text(&out));
    let old = only_record(&env);
    let not_a_dir = env.home.path().join("tmp-is-a-file");
    std::fs::write(&not_a_dir, "").unwrap();

    let relaunch = ["fleet", "relaunch", "--dir", dir_arg(&dir)];
    let out = env.tm_with_env(&relaunch, "TMPDIR", &not_a_dir);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("nothing was stopped"),
        "{}",
        text(&out)
    );
    assert!(
        trusty_mpm::core::process::process_name_is_claude(old),
        "the Architect was stopped"
    );
    assert_eq!(launch_count(&env), 1, "a claude was started");
    assert_eq!(env.status_json()["binding"]["ok"], true);
}

/// #9092 critic MEDIUM: a relaunched resume that dies keeps the session,
/// clears the conversation record and names `tm fleet relaunch`, which then
/// starts a new conversation in the same session.
#[test]
fn fleet_relaunch_keeps_the_session_when_the_resume_fails() {
    let env = FleetEnv::new();
    let dir = env.dir();
    let out = env.tm(&["fleet", "init", "--dir", dir_arg(&dir)]);
    assert!(out.status.success(), "{}", text(&out));
    let first = env.launches(1).first().cloned().unwrap_or_default();
    let id = env.write_transcript(&first).expect("a fresh --session-id");
    let old = only_record(&env);
    env.mark(RESUME_FAILS);

    let relaunch = ["fleet", "relaunch", "--dir", dir_arg(&dir)];
    let out = env.tm(&relaunch);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    let stderr = String::from_utf8_lossy(&out.stderr);
    for want in [
        format!("stopped claude pid {old} in tmux session tm-architect"),
        format!("resuming the Architect's conversation {id} failed"),
        "kept tmux session tm-architect".to_owned(),
        "the next `tm fleet relaunch` starts a new conversation".to_owned(),
    ] {
        assert!(stderr.contains(&want), "{want}: {}", text(&out));
    }
    assert!(!stderr.contains("tm fleet init"), "{}", text(&out));
    assert!(env.has_session("tm-architect"), "the session was killed");
    assert!(!env.conversation_record().exists(), "the record was kept");

    // The hint holds: a relaunch now starts a new conversation and binds it.
    let out = env.tm(&relaunch);
    assert!(out.status.success(), "{}", text(&out));
    let third = env.launches(3).get(2).cloned().unwrap_or_default();
    assert_eq!(flag_value(&third, "--resume"), None, "{third:?}");
    assert_eq!(env.status_json()["binding"]["ok"], true);
}

// ── `tm fleet project` (#10895) ─────────────────────────────────────────────

/// A fixture managed root for `tm fleet project`: `alpha` and `beta` in the
/// registry with checkouts beside the root; `beta`'s session alias is
/// `beta-fork`, found by its path. Returns the root.
fn project_root(env: &FleetEnv) -> PathBuf {
    let base = env.home.path().join("fx");
    let root = base.join("root");
    std::fs::create_dir_all(root.join("project-registry")).expect("registry dir");
    for name in ["alpha", "beta"] {
        std::fs::create_dir_all(base.join(name)).expect("checkout");
    }
    let row = |name: &str| serde_json::json!({ "name": name, "repo_url": base.join(name), "default_branch": "main" });
    let projects =
        serde_json::json!({ "projects": { "alpha": row("alpha"), "beta": row("beta") } });
    std::fs::write(
        root.join("project-registry/projects.json"),
        serde_json::to_vec(&projects).expect("registry json"),
    )
    .expect("projects.json");
    let aliases = serde_json::json!([
        { "alias": "alpha", "path": base.join("alpha") },
        { "alias": "beta-fork", "path": base.join("beta") },
    ]);
    std::fs::write(
        root.join("project-paths.json"),
        serde_json::to_vec(&aliases).expect("alias json"),
    )
    .expect("project-paths.json");
    root
}

/// `tm fleet project <args> --dir <dir>` against the fixture root.
fn fleet_project(env: &FleetEnv, root: &Path, dir: &Path, args: &[&str]) -> Output {
    let mut all = vec!["fleet", "project"];
    all.extend_from_slice(args);
    all.extend_from_slice(&["--dir", dir_arg(dir)]);
    env.tm_with_env(&all, "TRUSTY_MPM_ROOT", root)
}

/// The keys of `<dir>/local/watch.json`.
fn watched(dir: &Path) -> Vec<String> {
    let raw = std::fs::read(dir.join("local/watch.json")).expect("watch.json");
    let file: serde_json::Value = serde_json::from_slice(&raw).expect("watch.json parses");
    assert_eq!(file["version"], 1);
    file["projects"]
        .as_array()
        .expect("projects array")
        .iter()
        .map(|e| e["key"].as_str().expect("key").to_owned())
        .collect()
}

#[test]
fn fleet_project_add_of_an_unregistered_project_writes_nothing() {
    // AC1 through the binary: no list and an empty CLAUDE.md watch set.
    let env = FleetEnv::new();
    let root = project_root(&env);
    let dir = env.dir();
    std::fs::create_dir_all(dir.join("local")).expect("architect dir");
    let out = fleet_project(&env, &root, &dir, &["add", "gamma"]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("gamma is not a registered project"),
        "{}",
        text(&out)
    );
    assert!(stderr.contains("tm projects register"), "{}", text(&out));
    assert!(!dir.join("local/watch.json").exists());
    assert!(!dir.join("local/projects").exists());
}

#[test]
fn fleet_project_list_without_a_registry_refuses_and_writes_nothing() {
    // #10895 review: a root with no `projects.json` must not use up the import.
    let env = FleetEnv::new();
    let root = env.home.path().join("wrong-root");
    let dir = env.dir();
    std::fs::create_dir_all(dir.join("local")).expect("architect dir");
    let claude = "# Fleet\n\n## Watch set\n\n- `tm-alpha`: `/x/alpha`\n";
    std::fs::write(dir.join("CLAUDE.md"), claude).expect("CLAUDE.md");
    let out = fleet_project(&env, &root, &dir, &["list"]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    let stderr = String::from_utf8_lossy(&out.stderr);
    let registry = root.join("project-registry/projects.json");
    assert!(
        stderr.contains(&registry.display().to_string()),
        "{}",
        text(&out)
    );
    assert!(stderr.contains("TRUSTY_MPM_ROOT"), "{}", text(&out));
    assert!(!dir.join("local/watch.json").exists(), "{}", text(&out));
}

#[test]
fn fleet_project_concurrent_adds_keep_both_entries() {
    // AC3 through the binary: two `tm` processes at once.
    let env = FleetEnv::new();
    let root = project_root(&env);
    let dir = env.dir();
    std::fs::create_dir_all(dir.join("local")).expect("architect dir");
    std::fs::write(
        dir.join("local/watch.json"),
        r#"{"version": 1, "projects": []}"#,
    )
    .expect("empty list");
    let outs: Vec<Output> = std::thread::scope(|s| {
        let handles: Vec<_> = ["alpha", "beta"]
            .map(|key| {
                let (env, root, dir) = (&env, &root, &dir);
                s.spawn(move || fleet_project(env, root, dir, &["add", key]))
            })
            .into_iter()
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().expect("add thread"))
            .collect()
    });
    for out in &outs {
        assert!(out.status.success(), "{}", text(out));
    }
    let mut keys = watched(&dir);
    keys.sort();
    assert_eq!(keys, ["alpha", "beta"]);
}

#[test]
fn fleet_project_flow_migrates_adds_refuses_removes_and_lists() {
    // AC9 (and AC2, AC5, AC6, AC7) against the built binary.
    let env = FleetEnv::new();
    let root = project_root(&env);
    let base = root.parent().expect("fixture base").to_path_buf();
    let dir = env.dir();
    std::fs::create_dir_all(dir.join("local")).expect("architect dir");
    let claude = format!(
        "# Fleet\n\n## Watch set\n\nOne line each.\n\n\
         - `tm-<project>`: `<absolute project path>`\n\
         - `tm-alpha`: `{}` — keep it green\n\
         - `tm-gamma`: `/nowhere/gamma`\n\n## Cadence\n",
        base.join("alpha").display()
    );
    std::fs::write(dir.join("CLAUDE.md"), &claude).expect("CLAUDE.md");

    // The first command imports the hand-written list and leaves CLAUDE.md.
    let out = fleet_project(&env, &root, &dir, &["list", "--json"]);
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(
        json(&out).as_array().map(Vec::len),
        Some(1),
        "{}",
        text(&out)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("skipped") && stderr.contains("tm-gamma"),
        "{}",
        text(&out)
    );
    assert!(!stderr.contains("<project>"), "{}", text(&out));
    assert_eq!(
        std::fs::read_to_string(dir.join("CLAUDE.md")).unwrap(),
        claude
    );
    assert_eq!(watched(&dir), ["alpha"]);

    // A second command imports nothing.
    let out = fleet_project(&env, &root, &dir, &["list"]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(out.stderr.is_empty(), "{}", text(&out));

    // Add two projects: beta by its directory, alpha to write its record.
    let beta_dir = base.join("beta");
    let out = fleet_project(&env, &root, &dir, &["add", dir_arg(&beta_dir)]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("added beta"),
        "{}",
        text(&out)
    );
    let out = fleet_project(&env, &root, &dir, &["add", "alpha"]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        dir.join("local/projects/alpha.md").exists(),
        "{}",
        text(&out)
    );
    let out = fleet_project(&env, &root, &dir, &["add", "alpha"]);
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "unchanged: alpha is already watched\n"
    );

    // Refuse one unregistered project, and an unlisted remove; nothing changes.
    let before = std::fs::read(dir.join("local/watch.json")).unwrap();
    let out = fleet_project(&env, &root, &dir, &["add", "gamma"]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    let out = fleet_project(&env, &root, &dir, &["remove", "gamma"]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    assert_eq!(std::fs::read(dir.join("local/watch.json")).unwrap(), before);

    // Remove one: the record is kept and marked.
    let out = fleet_project(&env, &root, &dir, &["remove", "alpha"]);
    assert!(out.status.success(), "{}", text(&out));
    let record = std::fs::read_to_string(dir.join("local/projects/alpha.md")).unwrap();
    assert!(record.contains("\n- Watch: removed 20"), "{record}");
    assert_eq!(watched(&dir), ["beta"]);

    // The list matches.
    let out = fleet_project(&env, &root, &dir, &["list", "--json"]);
    assert!(out.status.success(), "{}", text(&out));
    let rows = json(&out);
    assert_eq!(
        rows,
        serde_json::json!([{
            "key": "beta",
            "path": beta_dir.display().to_string(),
            "path_exists": true,
            "registered": true,
            "session_alias": "beta-fork",
            "alias_mismatch": true,
            "live_sessions": 0,
            "record_present": true,
        }]),
        "{}",
        text(&out)
    );

    // Emptied, the list stays empty: no second import.
    let out = fleet_project(&env, &root, &dir, &["remove", "beta"]);
    assert!(out.status.success(), "{}", text(&out));
    let out = fleet_project(&env, &root, &dir, &["list", "--json"]);
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(json(&out), serde_json::json!([]), "{}", text(&out));
    assert!(out.stderr.is_empty(), "{}", text(&out));
}

#[test]
fn fleet_init_seeds_the_watch_list_from_live_sessions() {
    // #11012 AC6: `init` seeds the list from the live `tm-*` sessions on the
    // private server, `list --json` shows it, and a second `init` leaves it.
    let env = FleetEnv::new();
    let root = project_root(&env);
    let dir = env.dir();
    for (name, cwd) in [("tm-alpha", "/tmp"), ("tm-stray", "/tmp")] {
        let started = Command::new("tmux")
            .args(["new-session", "-d", "-s", name, "-c", cwd, "sleep 600"])
            .env("TMUX_TMPDIR", env.tmux_dir.path())
            .env_remove("TMUX")
            .env_remove("TMUX_SOCKET")
            .status()
            .expect("run tmux");
        assert!(started.success(), "tmux new-session {name}");
    }
    let init = ["fleet", "init", "--no-launch", "--dir", dir_arg(&dir)];
    let out = env.tm_with_env(&init, "TRUSTY_MPM_ROOT", &root);
    assert!(out.status.success(), "{}", text(&out));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("tmux session tm-stray not watched"),
        "{stdout}"
    );
    assert_eq!(watched(&dir), ["alpha"]);
    let out = fleet_project(&env, &root, &dir, &["list", "--json"]);
    assert!(out.status.success(), "{}", text(&out));
    let keys: Vec<serde_json::Value> = json(&out)
        .as_array()
        .expect("rows")
        .iter()
        .map(|row| row["key"].clone())
        .collect();
    assert_eq!(keys, [serde_json::json!("alpha")], "{}", text(&out));
    let before = std::fs::read(dir.join("local/watch.json")).expect("watch.json");
    let out = env.tm_with_env(&init, "TRUSTY_MPM_ROOT", &root);
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("init leaves it as is"),
        "{}",
        text(&out)
    );
    assert_eq!(std::fs::read(dir.join("local/watch.json")).unwrap(), before);
}

// --- #11364: `tm architect up` against the private tmux server ---

/// `tm architect up --no-attach --dir <dir>`.
fn up(env: &FleetEnv, dir: &Path) -> Output {
    env.tm(&["architect", "up", "--no-attach", "--dir", dir_arg(dir)])
}

/// #11364: from no session, `up` starts a bound Architect; a second `up`
/// launches nothing more.
#[test]
fn architect_up_starts_a_bound_architect_and_a_second_up_is_a_no_op() {
    let env = FleetEnv::new();
    let dir = env.dir();
    let out = up(&env, &dir);
    assert!(out.status.success(), "{}", text(&out));
    assert!(env.has_session("tm-architect"), "{}", text(&out));
    assert_eq!(env.recorded_pids().len(), 1, "{}", text(&out));
    let out = up(&env, &dir);
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        text(&out).contains("the Architect runs bound"),
        "{}",
        text(&out)
    );
    assert_eq!(env.launches(2).len(), 1, "a second up launched again");
    env.assert_no_kickstart();
}

/// #11961: `up` under a scratch HOME never reaches the login user's launchd
/// job: the dashboard restart is a reported skip and no `kickstart` runs.
#[test]
fn architect_up_in_a_scratch_home_skips_the_dashboard_restart_11961() {
    let env = FleetEnv::new();
    let out = up(&env, &env.dir());
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        text(&out).contains("dashboard restart: skipped, because"),
        "{}",
        text(&out)
    );
    env.assert_no_kickstart();
}

/// #11364 closure: two concurrent `up` calls leave one session and one launch.
#[test]
fn architect_up_racing_a_second_up_yields_one_architect() {
    let env = FleetEnv::new();
    let dir = env.dir();
    std::fs::create_dir_all(&dir).expect("dir");
    let outs: Vec<Output> = std::thread::scope(|s| {
        let a = s.spawn(|| up(&env, &dir));
        let b = s.spawn(|| up(&env, &dir));
        vec![a.join().expect("a"), b.join().expect("b")]
    });
    for out in &outs {
        assert!(out.status.success(), "{}", text(out));
    }
    assert_eq!(env.launches(2).len(), 1, "two launches: {}", text(&outs[1]));
    assert_eq!(env.recorded_pids().len(), 1);
    env.assert_no_kickstart();
}

/// #11364: a pane at a shell gets a bound `claude`.
#[test]
fn architect_up_launches_bound_into_a_pane_at_a_shell() {
    let env = FleetEnv::new();
    let dir = env.dir();
    assert!(up(&env, &dir).status.success());
    let [first] = env.recorded_pids()[..] else {
        panic!("one record: {:?}", env.recorded_pids());
    };
    kill_and_wait(first);
    let out = up(&env, &dir);
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(env.launches(2).len(), 2, "{}", text(&out));
    assert_eq!(env.status_json()["binding"]["ok"], true, "{}", text(&out));
    env.assert_no_kickstart();
}

/// #11364 closure: a live unbound `claude` is reported and never killed.
#[test]
fn architect_up_reports_and_never_kills_an_unbound_claude() {
    let env = FleetEnv::new();
    let dir = env.dir();
    assert!(up(&env, &dir).status.success());
    let [first] = env.recorded_pids()[..] else {
        panic!("one record: {:?}", env.recorded_pids());
    };
    kill_and_wait(first);
    let fake = env.bin.path().join("claude").display().to_string();
    env.send_line("tm-architect", &format!("{fake} --replaced"));
    let replaced = env.claude_pid_with("--replaced").expect("replacing claude");
    let out = up(&env, &dir);
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        text(&out).contains("unbound: guard exemptions are off"),
        "{}",
        text(&out)
    );
    assert!(
        trusty_mpm::core::process::is_process_alive(replaced),
        "up killed it"
    );
    env.assert_no_kickstart();
}

/// #11364 closure: from inside Claude Code, `up` neither starts nor stops `claude`.
#[test]
fn architect_up_inside_claude_code_starts_nothing() {
    let env = FleetEnv::new();
    let dir = env.dir();
    let args = ["architect", "up", "--no-attach", "--dir", dir_arg(&dir)];
    let out = env.tm_in_session(&args, None, &[("CLAUDECODE", OsStr::new("1"))]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    assert!(!env.has_session("tm-architect"), "{}", text(&out));
    env.assert_no_kickstart();
}

// --- #11365: `tm architect restart` gates against the private tmux server ---

/// Writes the Architect's Intent Ledger under `dir/local/il`, written at
/// `written` epoch seconds, plus a stamp when `changed` is given.
fn write_il(dir: &Path, written: u64, changed: Option<u64>) {
    let d = dir.join("local/il/.trusty-mpm/datg");
    std::fs::create_dir_all(&d).expect("datg dir");
    let state = serde_json::json!({
        "code": "ar", "v": 3, "next": {}, "items": [], "tasks": [],
        "goals": [{"id": "ar-G01", "status": "active"}],
        "session": {"written_at": "2026-10-21T10:00Z", "written_epoch": written,
            "task": "ship the restart verb", "next": "run the gates", "owed": [], "crons": []}
    });
    std::fs::write(d.join("state.json"), state.to_string()).expect("state");
    if let Some(c) = changed {
        std::fs::write(d.join("stamp.json"), format!("{{\"changed_epoch\": {c}}}")).expect("stamp");
    }
}

/// #11365 closure: a stale IL exits 4 and the running `claude` survives.
#[test]
fn architect_restart_with_a_stale_checkpoint_exits_4_and_stops_nothing() {
    let env = FleetEnv::new();
    let dir = env.dir();
    assert!(up(&env, &dir).status.success());
    let [pid] = env.recorded_pids()[..] else {
        panic!("one record: {:?}", env.recorded_pids());
    };
    write_il(&dir, 1_792_576_800, Some(1_792_576_900));
    // See G0b architect restart: the no-request path keeps the #11365 gate.
    let out = env.tm(&[
        "architect",
        "restart",
        "--no-checkpoint",
        "--dir",
        dir_arg(&dir),
    ]);
    assert_eq!(out.status.code(), Some(4), "{}", text(&out));
    assert!(
        trusty_mpm::core::process::is_process_alive(pid),
        "restart stopped claude"
    );
    assert!(!dir.join("inbox/restart.log").exists());
}

/// #11365 closure: a box that is not idle exits 2 and the `claude` survives.
#[test]
fn architect_restart_on_a_busy_box_exits_2_and_stops_nothing() {
    let env = FleetEnv::new();
    let dir = env.dir();
    assert!(up(&env, &dir).status.success());
    let [pid] = env.recorded_pids()[..] else {
        panic!("one record: {:?}", env.recorded_pids());
    };
    // Fresh: no stamp. The fake `claude` draws no input box, so it is never idle.
    write_il(&dir, 1_792_576_800, None);
    let out = env.tm(&["architect", "restart", "--dir", dir_arg(&dir)]);
    assert_eq!(out.status.code(), Some(2), "{}", text(&out));
    assert!(
        trusty_mpm::core::process::is_process_alive(pid),
        "restart stopped claude"
    );
    assert_eq!(env.launches(2).len(), 1, "restart launched a claude");
}

/// #12077: the Architect launch writes no sandbox policy and no role record
/// into its directory.
#[test]
fn fleet_init_writes_no_architect_sandbox_12077() {
    let env = FleetEnv::new();
    let dir = env.dir();
    let out = env.tm(&["fleet", "init", "--dir", dir_arg(&dir)]);
    assert!(out.status.success(), "{}", text(&out));
    if let Ok(raw) = std::fs::read_to_string(dir.join(".claude/settings.json")) {
        let settings: serde_json::Value = serde_json::from_str(&raw).expect("json");
        assert!(settings.get("sandbox").is_none(), "{settings}");
    }
    assert!(!dir.join(".trusty-mpm/sandbox-roles.json").exists());
}

/// #12077: a directory that already holds a sandboxed PM's role record no
/// longer refuses the Architect launch, and the record is left as it was.
#[test]
fn fleet_init_is_not_refused_over_a_pm_role_record_12077() {
    let env = FleetEnv::new();
    let dir = env.dir();
    std::fs::create_dir_all(dir.join(".trusty-mpm")).expect("mkdir");
    let record = dir.join(".trusty-mpm/sandbox-roles.json");
    let planted = r#"{"pm":{"sandbox":{"enabled":true}}}"#;
    std::fs::write(&record, planted).expect("plant a PM record");
    let out = env.tm(&["fleet", "init", "--dir", dir_arg(&dir)]);
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(std::fs::read_to_string(&record).expect("read"), planted);
}

/// A tmux server of the test's own on an explicit socket, standing in for
/// the server a caller's `$TMUX` names (#10701); killed on drop.
struct DecoyServer {
    _dir: tempfile::TempDir,
    socket: PathBuf,
}

impl DecoyServer {
    fn new() -> Self {
        // Short path: tmux refuses a socket path over `sun_path` (104 bytes).
        let dir = tempfile::Builder::new()
            .prefix("tmd")
            .tempdir_in("/tmp")
            .expect("decoy dir");
        let socket = dir.path().join("s");
        let decoy = Self { _dir: dir, socket };
        let out = decoy
            .tmux(&["-f", "/dev/null", "new-session", "-d", "-s", "decoy"])
            .output()
            .expect("spawn tmux");
        assert!(out.status.success(), "{}", text(&out));
        decoy
    }

    /// `tmux -S <socket> <args>`: this server only, never the default one.
    fn tmux(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new("tmux");
        cmd.arg("-S")
            .arg(&self.socket)
            .args(args)
            .env_remove("TMUX")
            .env_remove("TMUX_PANE");
        cmd
    }

    /// The `$TMUX` value a pane of this server carries.
    fn tmux_env(&self) -> String {
        format!("{},1,0", self.socket.display())
    }

    /// One line per window on this server: `<session> <window index>`.
    fn windows(&self) -> Vec<String> {
        let out = self
            .tmux(&[
                "list-windows",
                "-a",
                "-F",
                "#{session_name} #{window_index}",
            ])
            .output()
            .expect("spawn tmux");
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(str::to_owned)
            .collect()
    }
}

impl Drop for DecoyServer {
    fn drop(&mut self) {
        let _ = self.tmux(&["kill-server"]).output();
    }
}

/// #10701: `tm fleet init` run from a pane of another tmux server, with the
/// host-state gate lifted, creates nothing on that server. Every tmux call
/// that inherits the caller's `TMUX` or `TMUX_PANE` names the fleet's server
/// with `-L default` ahead of its command.
#[test]
fn fleet_init_never_reaches_the_server_an_inherited_tmux_names_10701() {
    let env = FleetEnv::new();
    let decoy = DecoyServer::new();
    // A `tmux` first on `PATH` that logs each call's TMUX, TMUX_PANE and argv.
    let log = env.bin.path().join("tmux-calls.log");
    let real = trusty_common::bin_resolve::resolve_binary("tmux").expect("tmux on PATH");
    trusty_common::exec_stub::write_executable(
        &env.bin.path().join("tmux"),
        format!(
            "#!/bin/sh\nprintf '%s\\t%s\\t%s\\n' \"${{TMUX:-}}\" \"${{TMUX_PANE:-}}\" \"$*\" \
             >> {log:?}\nexec {real:?} \"$@\"\n",
            log = log.display().to_string(),
            real = real.display().to_string(),
        ),
    )
    .expect("tmux logger");
    warm(&env.bin.path().join("tmux"), &["-V"]);
    let dir = env.dir();
    let tmux_env = decoy.tmux_env();
    let out = env.tm_in_session(
        &["fleet", "init", "--dir", dir_arg(&dir)],
        None,
        &[
            ("TMUX", OsStr::new(&tmux_env)),
            ("TMUX_PANE", OsStr::new("%0")),
        ],
    );
    assert_eq!(decoy.windows(), ["decoy 0"], "{}", text(&out));
    assert!(out.status.success(), "{}", text(&out));
    assert!(env.has_session("tm-architect"), "{}", text(&out));
    let calls = std::fs::read_to_string(&log).expect("the tmux call log");
    let inherited: Vec<&str> = calls
        .lines()
        .filter(|line| line.starts_with(&format!("{tmux_env}\t")))
        .collect();
    assert!(!inherited.is_empty(), "no call inherited TMUX:\n{calls}");
    for line in &inherited {
        let argv = line.splitn(3, '\t').nth(2).unwrap_or_default();
        assert!(
            argv.starts_with("-L default "),
            "a call inherited TMUX without naming the fleet server: {line}"
        );
    }
}

/// #10701: the watch-list seed reads the fleet's server, not the server an
/// inherited `$TMUX` names: a `tm-beta` session there seeds nothing.
#[test]
fn fleet_init_seeds_the_watch_list_from_the_fleet_server_10701() {
    let env = FleetEnv::new();
    let decoy = DecoyServer::new();
    let root = project_root(&env);
    let dir = env.dir();
    let started = Command::new("tmux")
        .args([
            "new-session",
            "-d",
            "-s",
            "tm-alpha",
            "-c",
            "/tmp",
            "sleep 600",
        ])
        .env("TMUX_TMPDIR", env.tmux_dir.path())
        .env_remove("TMUX")
        .env_remove("TMUX_SOCKET")
        .status()
        .expect("run tmux");
    assert!(started.success(), "tmux new-session tm-alpha");
    let out = decoy
        .tmux(&[
            "new-session",
            "-d",
            "-s",
            "tm-beta",
            "-c",
            "/tmp",
            "sleep 600",
        ])
        .output()
        .expect("spawn tmux");
    assert!(out.status.success(), "{}", text(&out));
    let tmux_env = decoy.tmux_env();
    let mut cmd = env.operator_command();
    cmd.env("TRUSTY_MPM_ROOT", &root)
        .env("TMUX", &tmux_env)
        .env("TMUX_PANE", "%0");
    let out = env.confine(
        cmd,
        &["fleet", "init", "--no-launch", "--dir", dir_arg(&dir)],
    );
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(watched(&dir), ["alpha"], "{}", text(&out));
}
