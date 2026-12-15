//! A binder killed between spawn and bind leaves no unbound Architect
//! `claude` (#12308, acceptance criterion 2).
//!
//! Why: in #12308 the typing caller (the binder) died after it typed the shim
//! line and before its bind, so the Architect `claude` ran with no launch
//! record and `tm fleet status` showed it UNBOUND. The fix makes the shim
//! record the `claude` at spawn. This proves it across real processes: the
//! shim is the built `tm`, run in a real tmux pane, and the binder is a
//! separate process that this test kills.
//! What: a scratch home holds a granted Architect launch spec whose "claude"
//! is `/bin/sh` (it writes its pid, then holds). A private tmux server
//! (`-L <unique>`, `-f /dev/null`) runs one uniquely named session whose
//! environment is confined to the scratch home. The binder child types the
//! shim line into that pane and then waits, as a binder waits to bind. Once
//! the "claude" has spawned, the test kills the binder by its own `Child`
//! handle, so no bind ever runs. The surviving "claude" must still be bound:
//! its launch record and sidecar name the pane's session.
//! Teardown kills only this test's session, on this test's socket, after
//! listing the socket. Nothing else is signalled.
//! Test: this file IS the test (mounted in the `integration` target).

use std::os::unix::process::ExitStatusExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use trusty_mpm::core::architect_session::architect_session_name;
use trusty_mpm::core::session_profile::{SessionProfile, launch_env};
use trusty_mpm::runtime::launch_spec::LaunchSpec;

use crate::common;

/// How long the stub "claude" stays alive: past every wait below, and short
/// enough that it exits on its own if teardown cannot reach it.
// #12308: outlives the 120s WAIT, so a slow record never reads as a dead claude
const CLAUDE_HOLD_SECS: u32 = 150;

/// How long the binder waits after typing, standing in for its wait to bind.
/// The test kills it long before this ends.
// #12308: outlives the 120s spawn WAIT, so the kill always finds the binder alive
const BINDER_HOLD_SECS: u32 = 180;

/// Bound on each wait: the shim spawning, and the record landing.
// #12308: a run took 50s on a loaded host (first launch of a freshly built tm)
const WAIT: Duration = Duration::from_secs(120);

/// One scratch install with its own tmux server and session.
struct Fixture {
    dir: tempfile::TempDir,
    socket: String,
    session: String,
    binder: Option<Child>,
}

impl Fixture {
    fn new() -> Self {
        // Short, under /tmp: the tmux socket path must fit `sun_path`.
        let dir = tempfile::Builder::new()
            .prefix("tm-test-12308-")
            .tempdir_in("/tmp")
            .expect("scratch dir");
        let nonce = format!(
            "{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .subsec_nanos()
        );
        let f = Self {
            dir,
            socket: format!("tm12308-{nonce}"),
            session: format!(
                "{}12308-{nonce}",
                trusty_common::session_naming::RESERVED_TEST_PREFIX
            ),
            binder: None,
        };
        for sub in ["home", "specs", "out"] {
            std::fs::create_dir_all(f.path(sub)).expect("scratch subdir");
        }
        std::fs::create_dir_all(f.project()).expect("project dir");
        f
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.dir.path().join(rel)
    }

    fn home(&self) -> PathBuf {
        self.path("home")
    }

    /// The `~/.trusty-mpm` the shim resolves under the scratch `$HOME`.
    fn root(&self) -> PathBuf {
        trusty_mpm::core::config_base::framework_root_under(&self.home())
    }

    fn project(&self) -> PathBuf {
        self.home().join("architect")
    }

    /// The file the stub "claude" writes its own pid (`$$`) to.
    fn pid_file(&self) -> PathBuf {
        self.path("out/pid")
    }

    fn spawned_pid(&self) -> Option<u32> {
        std::fs::read_to_string(self.pid_file())
            .ok()?
            .trim()
            .parse()
            .ok()
    }

    /// A granted, Architect-stamped spec whose program is the stub "claude",
    /// as `tm fleet relaunch` issues one before it types the line.
    fn granted_spec(&self) -> PathBuf {
        let spec = LaunchSpec {
            session_id: String::new(),
            launch_id: "aaaabbbbccccddddeeeeffff00012308".to_owned(),
            cwd: self.project(),
            program: "/bin/sh".to_owned(),
            args: vec![
                "-c".to_owned(),
                format!(
                    "echo $$ > '{}'; exec sleep {CLAUDE_HOLD_SECS}",
                    self.pid_file().display()
                ),
            ],
            env_unset: Vec::new(),
            env_set: vec![launch_env(SessionProfile::Architect)],
        };
        let path = spec.write_in(&self.path("specs")).expect("write spec");
        trusty_mpm::runtime::architect_grant::issue(&self.root(), &spec).expect("grant");
        path
    }

    /// `tmux -f /dev/null -L <socket>`, environment cleared to `PATH` and
    /// this binary's private `TMUX_TMPDIR`.
    fn tmux(&self) -> Command {
        let mut cmd = Command::new("tmux");
        cmd.env_clear();
        for key in ["PATH", "TMUX_TMPDIR"] {
            if let Some(value) = std::env::var_os(key) {
                cmd.env(key, value);
            }
        }
        cmd.args(["-f", "/dev/null", "-L", &self.socket]);
        cmd
    }

    fn tmux_run(&self, args: &[&str]) -> Output {
        self.tmux()
            .args(args)
            .stdin(Stdio::null())
            .output()
            .expect("run tmux")
    }

    /// Start the private server with this test's one session. The server's
    /// environment, which the pane inherits, is confined to the scratch home.
    /// Returns `false` when no `tmux` binary is on `PATH`.
    fn start_session(&self) -> bool {
        let mut cmd = self.tmux();
        common::isolate_spawned_tm(&mut cmd, &self.home());
        cmd.env("SHELL", "/bin/sh").args([
            "new-session",
            "-d",
            "-s",
            &self.session,
            "-x",
            "200",
            "-y",
            "50",
            "/bin/sh",
        ]);
        // #13384: tmux absent (NotFound) is a skip, not a failure; any other error still panics
        let out = match cmd.stdin(Stdio::null()).output() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return false,
            other => other.expect("tmux new-session"),
        };
        assert!(out.status.success(), "tmux new-session: {}", text(&out));
        true
    }

    /// Spawn the binder: it types the shim line into the pane, then holds
    /// where a binder waits for the `claude` to bind it.
    fn spawn_binder(&mut self, line: &str) {
        // #12308: the exact `=<session>:` target is rendered in the shell line
        // itself, so the #8443 gate sees the helper beside each `-t`.
        let script = format!(
            "tmux -f /dev/null -L \"$1\" send-keys -t '{target}' -l \"$2\" && \
             tmux -f /dev/null -L \"$1\" send-keys -t '{target}' Enter && \
             exec sleep {BINDER_HOLD_SECS}",
            target = trusty_common::tmux::exact_window_target(&self.session),
        );
        let mut cmd = Command::new("/bin/sh");
        cmd.env_clear();
        for key in ["PATH", "TMUX_TMPDIR"] {
            if let Some(value) = std::env::var_os(key) {
                cmd.env(key, value);
            }
        }
        let child = cmd
            .args(["-c", &script, "binder", &self.socket, line])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn the binder");
        self.binder = Some(child);
    }

    /// The pane's text, for a failure message.
    fn pane(&self) -> String {
        let target = trusty_common::tmux::exact_window_target(&self.session);
        text(&self.tmux_run(&["capture-pane", "-p", "-t", &target]))
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        // The binder is this test's own child: kill it by its handle only.
        if let Some(mut binder) = self.binder.take() {
            let _ = binder.kill();
            let _ = binder.wait();
        }
        // List this test's socket first; kill only this test's session there.
        // #13384: never panic here; a tmux spawn error while unwinding aborts the target
        let Ok(listed) = self
            .tmux()
            .args(["list-sessions", "-F", "#{session_name}"])
            .stdin(Stdio::null())
            .output()
        else {
            return;
        };
        let ours = String::from_utf8_lossy(&listed.stdout)
            .lines()
            .any(|name| name == self.session);
        if ours {
            let target = trusty_common::tmux::exact_session_target(&self.session);
            let _ = self
                .tmux()
                .args(["kill-session", "-t", &target])
                .stdin(Stdio::null())
                .output();
        }
    }
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// `.architect` records and `.architect-session` sidecars under `root`.
fn records_and_sidecars(root: &Path) -> (usize, usize) {
    let Ok(entries) = std::fs::read_dir(root.join("architect-launch")) else {
        return (0, 0);
    };
    let names: Vec<String> = entries
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    let count = |ext: &str| names.iter().filter(|n| n.ends_with(ext)).count();
    (count(".architect"), count(".architect-session"))
}

/// #12308 AC2: the binder is killed after the shim spawned the Architect
/// `claude` and before any bind; the `claude` that survives is bound to the
/// pane's session by the shim's own record.
#[test]
fn a_binder_killed_between_spawn_and_bind_leaves_no_unbound_architect_12308() {
    let mut f = Fixture::new();
    let spec = f.granted_spec();
    // #13384: skip with a reason where tmux is absent, as the #8878 Architect send-keys test does
    if !f.start_session() {
        eprintln!("tmux not available (NotFound on PATH); skipping #12308 binder-kill test");
        return;
    }
    let line = trusty_mpm::runtime::cli_launch::pane_line(common::tm_bin(), &spec);
    f.spawn_binder(&line);

    // Spawn: the stub "claude" has written its pid.
    let deadline = Instant::now() + WAIT;
    let pid = loop {
        if let Some(pid) = f.spawned_pid() {
            break pid;
        }
        assert!(
            Instant::now() < deadline,
            "the shim spawned no claude within {WAIT:?}; pane:\n{}",
            f.pane()
        );
        std::thread::sleep(Duration::from_millis(25));
    };

    // Kill the binder before it binds: by its own Child handle, nothing else.
    let mut binder = f.binder.take().expect("the binder");
    binder.kill().expect("kill the binder");
    let status = binder.wait().expect("reap the binder");
    assert_eq!(
        status.signal(),
        Some(libc::SIGKILL),
        "the binder ended before the kill ({status:?}), so it was not killed mid-launch"
    );

    // The surviving claude is bound: its record names the pane's session.
    let root = f.root();
    let deadline = Instant::now() + WAIT;
    loop {
        match architect_session_name(&root, pid) {
            Ok(session) => {
                assert_eq!(session, f.session, "the record names another session");
                break;
            }
            Err(why) => assert!(
                Instant::now() < deadline,
                "claude {pid} is still unbound {WAIT:?} after the binder died ({why:?}); \
                 pane:\n{}",
                f.pane()
            ),
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    // SAFETY: signal 0 only probes whether the pid exists.
    let alive = unsafe { libc::kill(pid as libc::pid_t, 0) } == 0;
    assert!(
        alive,
        "claude {pid} did not survive; the test proves nothing"
    );
    assert_eq!(
        records_and_sidecars(&root),
        (1, 1),
        "one record and one sidecar, for the one claude"
    );
}
