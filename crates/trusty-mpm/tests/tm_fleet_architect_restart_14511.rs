//! The Architect and its poller come back after their tmux server is lost (#14511).
//!
//! Why: with other sessions, the daemon's auto-resume switch
//! also covers the Architect, through the launch path of `tm fleet relaunch`.
//! Only the real binary, a real daemon and a real `kill-server` prove it.
//! What: each test owns one directory under `/tmp` holding a scratch HOME, a
//! sandbox data dir and, inside that, the tmux socket directory. The daemon
//! runs with `TRUSTY_SANDBOX=1`, so `core::tmux_access` admits only that
//! socket and the host-state gate keeps it off the process table. Every
//! `kill-server` names the socket with `-S`, after [`Lab::own_socket`] proved
//! it lies in the test's own directory. A host without tmux fails the tests.
//! Test: this file IS the test module.

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use trusty_common::install_paths::MPM_DIR_NAME;

use super::{
    FleetEnv, RESUME_FAILS, common, dir_arg, fake_claude, flag_value, kill_and_wait, launch_flags,
    launch_pids, text, tmux_cmd, wait_gone, warm,
};

/// The Architect's tmux session.
const ARCHITECT: &str = "tm-architect";

/// Its poller's tmux session.
const POLLER: &str = "tm-architect-poll";

/// The daemon's auto-resume interval in these tests, in seconds.
const INTERVAL_SECS: u64 = 2;

/// Long enough for several auto-resume ticks to have run.
const SEVERAL_TICKS: Duration = Duration::from_secs(5 * INTERVAL_SECS);

/// The bound of one daemon start or stop.
const DAEMON_BOUND: Duration = Duration::from_secs(60);

/// The bound of one automatic launch, which waits out a resume settle.
const LAUNCH_BOUND: Duration = Duration::from_secs(120);

/// The bound of a wait on the daemon's fixed 60 s reap tick.
const REAP_BOUND: Duration = Duration::from_secs(180);

/// A sandbox: one directory, one tmux server, one daemon.
struct Lab {
    env: FleetEnv,
    /// The daemon's `PATH`; `None` is the fake `bin` dir and this process's.
    daemon_path: Option<&'static str>,
    daemon: Option<Child>,
    // Declared last, so it goes after the server and the daemon.
    root: tempfile::TempDir,
}

impl Drop for Lab {
    fn drop(&mut self) {
        if let Some(mut child) = self.daemon.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// `<parent>/<name>`, removed on drop.
fn named_dir(parent: &Path, name: &str) -> tempfile::TempDir {
    let dir = tempfile::Builder::new()
        .prefix(name)
        .rand_bytes(0)
        .tempdir_in(parent)
        .expect("named scratch dir");
    // #9557: a sandbox refuses a tmux directory others can write to.
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).expect("chmod");
    dir
}

/// Poll `done` until it holds; panics with `report` at `bound`.
fn wait_for(bound: Duration, what: &str, report: impl Fn() -> String, done: impl Fn() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(
            started.elapsed() < bound,
            "{what}: not within {bound:?}\n{}",
            report()
        );
        std::thread::sleep(Duration::from_millis(200));
    }
}

impl Lab {
    /// A sandbox with a running daemon, the Architect set up and registered,
    /// and the auto-resume switch as `switch` (`None`: never touched).
    fn new(switch: Option<bool>) -> Self {
        trusty_common::bin_resolve::resolve_binary("tmux").expect("these tests need tmux");
        // Short path: tmux refuses a socket path over `sun_path` (104 bytes).
        let root = tempfile::Builder::new()
            .prefix("tmr")
            .tempdir_in("/tmp")
            .expect("sandbox dir");
        let data = root.path().join("data");
        std::fs::create_dir(&data).expect("data dir");
        // `core::launch_home` names a sandbox's home `<data>/../home`.
        let env = FleetEnv::with_dirs(named_dir(root.path(), "home"), named_dir(&data, "tmux"));
        // #9012: the daemon runs outside any checkout.
        common::stage_repo_content(env.home.path());
        let mut lab = Self {
            env,
            daemon_path: None,
            daemon: None,
            root,
        };
        if let Some(on) = switch {
            lab.set_switch(on);
        }
        lab.start_daemon();
        let out = lab.fleet(&["init"]);
        assert!(out.status.success(), "{}\n{}", text(&out), lab.log());
        assert_eq!(lab.env.launches(1).len(), 1, "one Architect launch");
        for name in [ARCHITECT, POLLER] {
            assert_eq!(
                lab.field(name, "state").as_deref(),
                Some("active"),
                "{name} is not registered: {}\n{}",
                text(&out),
                lab.log()
            );
        }
        lab
    }

    /// `tm fleet <args> --dir <the Architect's directory>` as an operator.
    fn fleet(&self, args: &[&str]) -> std::process::Output {
        let dir = self.env.dir();
        let mut argv = vec!["fleet"];
        argv.extend(args);
        argv.extend(["--dir", dir_arg(&dir)]);
        self.env.tm_with_socket(&argv, Some(&self.rpc_socket()))
    }

    /// Write the console's auto-resume switch, as `core::auto_resume` stores it.
    fn set_switch(&self, on: bool) {
        let root = self.env.home.path().join(MPM_DIR_NAME);
        std::fs::create_dir_all(&root).expect("framework root");
        std::fs::write(root.join("auto_resume"), format!("{on}\n")).expect("switch");
    }

    fn rpc_socket(&self) -> PathBuf {
        self.root.path().join("data/trusty-mpm/trusty-mpm.sock")
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.root.path().join("daemon.log")).unwrap_or_default()
    }

    /// Start `tm daemon` on this sandbox and wait until its socket answers.
    fn start_daemon(&mut self) {
        assert!(self.daemon.is_none(), "a daemon already runs");
        let _ = std::fs::remove_file(self.rpc_socket());
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.root.path().join("daemon.log"))
            .expect("daemon log");
        let mut cmd = Command::new(common::tm_bin());
        cmd.env_clear();
        for key in ["USER", "LOGNAME", "SHELL", "LANG"] {
            if let Some(value) = std::env::var_os(key) {
                cmd.env(key, value);
            }
        }
        let path = self
            .daemon_path
            .map_or_else(|| self.env.path(), str::to_owned);
        let child = cmd
            .current_dir(self.env.home.path())
            .env("HOME", self.env.home.path())
            .env("PATH", path)
            .env("TRUSTY_SANDBOX", "1")
            .env("TRUSTY_DATA_DIR_OVERRIDE", self.root.path().join("data"))
            .env("TMUX_TMPDIR", self.env.tmux_dir.path())
            .env("TRUSTY_MPM_SUPERVISOR_INTERVAL", INTERVAL_SECS.to_string())
            .env("TRUSTY_MPM_ORPHAN_GC", "0")
            .env("TM_SKIP_MCP_AUTO_SETUP", "1")
            .env(trusty_mpm::content::first_use::OFFLINE_ENV, "1")
            // #10612: an Architect launch needs a stable hook exe; CI has no `tm`.
            .env(
                trusty_mpm::core::standalone::hooks::TEST_HOOK_EXE_ENV,
                "/usr/local/bin/tm",
            )
            // `--force`, not `--sandbox`: that flag's closed environment list
            // has no room for the interval and the hook binary above.
            .args(["daemon", "--force"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(log)
            .spawn()
            .expect("spawn tm daemon");
        self.daemon = Some(child);
        wait_for(
            DAEMON_BOUND,
            "the daemon answers",
            || self.log(),
            || std::os::unix::net::UnixStream::connect(self.rpc_socket()).is_ok(),
        );
    }

    /// SIGTERM the daemon this test started, and reap it.
    fn stop_daemon(&mut self) {
        let mut child = self.daemon.take().expect("a running daemon");
        let _ = Command::new("kill").arg(child.id().to_string()).status();
        let started = Instant::now();
        while child.try_wait().expect("try_wait").is_none() {
            if started.elapsed() > DAEMON_BOUND {
                let _ = child.kill();
                let _ = child.wait();
                panic!("the daemon ignored SIGTERM:\n{}", self.log());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// The session manager's own directory.
    fn manager_dir(&self) -> PathBuf {
        let root = self.env.home.path().join(MPM_DIR_NAME);
        root.join("session-manager")
    }

    /// The file that remembers the automatic restart.
    fn attempt_file(&self) -> PathBuf {
        self.manager_dir().join("architect-restart.json")
    }

    /// Forget every automatic restart, as on a host whose `tm` had none.
    fn forget_attempts(&self) {
        assert!(self.daemon.is_none(), "a running daemon writes the file");
        let _ = std::fs::remove_file(self.attempt_file());
    }

    /// `tm session ls <args>` against this sandbox's daemon.
    fn listing(&self, args: &[&str]) -> String {
        let mut argv = vec!["session", "ls"];
        argv.extend(args);
        let out = self.env.tm_with_socket(&argv, Some(&self.rpc_socket()));
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    /// The stored record of tmux session `name`.
    fn record(&self, name: &str) -> Option<serde_json::Value> {
        let path = self.manager_dir().join("sessions.json");
        let store: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
        store["sessions"]
            .as_object()?
            .values()
            .find(|r| r["tmux_name"] == name && r["state"] != "deleted")
            .cloned()
    }

    /// String field `key` of [`Self::record`].
    fn field(&self, name: &str, key: &str) -> Option<String> {
        self.record(name)?[key].as_str().map(str::to_owned)
    }

    /// Wait until the Architect's record holds `value` in `key`.
    fn wait_field(&self, bound: Duration, key: &str, value: &str) {
        wait_for(
            bound,
            &format!("the Architect's record has {key} = {value}"),
            || format!("{:?}\n{}", self.record(ARCHITECT), self.log()),
            || self.field(ARCHITECT, key).as_deref() == Some(value),
        );
    }

    /// This sandbox's tmux socket, proven to lie in this test's directory.
    fn own_socket(&self) -> PathBuf {
        let uid = Command::new("id").arg("-u").output().expect("id -u");
        let uid = String::from_utf8_lossy(&uid.stdout).trim().to_owned();
        let socket = self
            .env
            .tmux_dir
            .path()
            .join(format!("tmux-{uid}"))
            .join("default");
        let real = std::fs::canonicalize(&socket)
            .unwrap_or_else(|e| panic!("no tmux socket at {}: {e}", socket.display()));
        let own = std::fs::canonicalize(self.root.path()).expect("sandbox dir");
        assert!(
            own.components().count() > 2 && real.starts_with(&own),
            "{} is not in this test's own directory {}",
            real.display(),
            own.display()
        );
        real
    }

    /// Kill this sandbox's tmux server and wait for it and every `claude` in
    /// it to go.
    fn kill_server(&self) {
        let socket = self.own_socket();
        let tmux = |args: &[&str]| {
            Command::new("tmux")
                .arg("-S")
                .arg(&socket)
                .args(args)
                .env_remove("TMUX")
                .output()
                .expect("run tmux")
        };
        let listed = tmux(&["list-sessions", "-F", "#{pid}"]);
        let listed = String::from_utf8_lossy(&listed.stdout).into_owned();
        let server: u32 = listed
            .lines()
            .next()
            .and_then(|pid| pid.trim().parse().ok())
            .unwrap_or_else(|| panic!("no tmux server pid in {listed:?}"));
        let claudes = launch_pids(&self.env);
        assert!(tmux(&["kill-server"]).status.success(), "kill-server");
        wait_gone(server);
        for pid in claudes {
            wait_gone(pid);
        }
    }

    /// Lose the tmux server while the daemon is down, then start the daemon.
    fn lose_server_across_a_daemon_restart(&mut self) {
        self.stop_daemon();
        self.kill_server();
        self.start_daemon();
    }

    /// How many Architect launches there have been so far.
    fn launch_count(&self) -> usize {
        self.env.launches(0).len()
    }

    /// Wait until the Architect and the poller both run, registered and bound.
    fn wait_restarted(&self, bound: Duration) {
        wait_for(
            bound,
            "the Architect and its poller run again",
            || format!("{:?}\n{}", self.record(ARCHITECT), self.log()),
            || {
                [ARCHITECT, POLLER].iter().all(|name| {
                    self.env.has_session(name)
                        && self.field(name, "state").as_deref() == Some("active")
                })
            },
        );
        assert_eq!(
            self.env.status_json()["binding"]["ok"],
            true,
            "{}",
            self.log()
        );
    }

    /// Several ticks later there are still `launches` launches and no session.
    fn assert_stays_down(&self, launches: usize) {
        std::thread::sleep(SEVERAL_TICKS);
        assert_eq!(self.launch_count(), launches, "{}", self.log());
        assert!(!self.env.has_session(ARCHITECT), "{}", self.log());
    }

    /// Write the first conversation's transcript, so a relaunch can resume it.
    fn saved_conversation(&self) -> String {
        let first = self.env.launches(1).first().cloned().unwrap_or_default();
        self.env.write_transcript(&first).expect("a --session-id")
    }
}

/// Acceptance criterion 1 (#14511): with the switch on, the kill of the real
/// tmux server brings back the Architect, bound and on its own conversation,
/// and its poller, and nobody acts.
#[test]
fn a_killed_tmux_server_brings_the_architect_and_poller_back_14511() {
    let lab = Lab::new(Some(true));
    let conversation = lab.saved_conversation();
    lab.kill_server();

    lab.wait_restarted(REAP_BOUND);

    let launches = lab.env.launches(2);
    assert_eq!(launches.len(), 2, "one automatic launch: {launches:?}");
    assert_eq!(
        flag_value(&launches[1], "--resume"),
        Some(conversation.as_str())
    );
    // The launch `init` uses: the lockdown and every other flag included.
    assert_eq!(launch_flags(&launches[1]), launch_flags(&launches[0]));
    std::thread::sleep(SEVERAL_TICKS);
    assert_eq!(lab.launch_count(), 2, "a second launch:\n{}", lab.log());
}

/// #14511: with the switch off nothing restarts; the console turning it on
/// later restarts the Architect, so the switch is read on every tick. The
/// server was lost while the daemon was down.
#[test]
fn the_auto_resume_switch_decides_the_architect_restart_14511() {
    let mut lab = Lab::new(Some(false));
    lab.lose_server_across_a_daemon_restart();
    lab.wait_field(DAEMON_BOUND, "state", "stopped");
    lab.assert_stays_down(1);

    lab.set_switch(true);
    lab.wait_restarted(LAUNCH_BOUND);
    assert_eq!(lab.launch_count(), 2, "{}", lab.log());
}

/// A second private tmux server, ended on drop.
struct OtherServer(PathBuf);

impl Drop for OtherServer {
    fn drop(&mut self) {
        let _ = Command::new("tmux")
            .arg("-S")
            .arg(&self.0)
            .arg("kill-server")
            .env_remove("TMUX")
            .output();
    }
}

/// #14511: an Architect `claude` that runs on another tmux server ends the
/// automatic attempt: none is started beside it, the record names its pid,
/// and its later exit starts none either.
#[test]
fn a_surviving_architect_stops_the_automatic_restart_14511() {
    let mut lab = Lab::new(Some(true));
    lab.stop_daemon();
    lab.kill_server();
    let other = OtherServer(lab.root.path().join("other.sock"));
    let started = Command::new("tmux")
        .arg("-S")
        .arg(&other.0)
        .args(["new-session", "-d", "-s", ARCHITECT, "-c"])
        .arg(lab.env.dir())
        .arg(lab.env.bin.path().join("claude-sleep"))
        .args(fake_claude::argv())
        .env(fake_claude::SECS_ENV, "600")
        .env_remove("TMUX")
        .status()
        .expect("run tmux");
    assert!(started.success(), "the other tmux server");
    let pid = Command::new("tmux")
        .arg("-S")
        .arg(&other.0)
        .args(["list-panes", "-a", "-F", "#{pane_pid}"])
        .env_remove("TMUX")
        .output()
        .expect("run tmux");
    let pid: u32 = String::from_utf8_lossy(&pid.stdout)
        .trim()
        .parse()
        .expect("the surviving claude's pid");
    let root = lab.env.home.path().join(MPM_DIR_NAME);
    let dir = std::fs::canonicalize(lab.env.dir()).expect("architect dir");
    trusty_mpm::core::architect_launch::record_architect(&root, pid, &dir).expect("launch record");

    lab.start_daemon();
    wait_for(
        LAUNCH_BOUND,
        "the record names the surviving Architect",
        || format!("{:?}\n{}", lab.record(ARCHITECT), lab.log()),
        || {
            lab.field(ARCHITECT, "task")
                .is_some_and(|task| task.contains(&format!("(pid {pid})")))
        },
    );
    assert_eq!(lab.launch_count(), 1, "{}", lab.log());
    assert!(trusty_mpm::core::process::is_process_alive(pid));

    drop(other);
    wait_gone(pid);
    lab.assert_stays_down(1);
}

/// #14511: the automatic launch never stops or replaces an Architect that
/// runs, whoever started it a moment earlier.
#[test]
fn an_automatic_relaunch_never_touches_a_running_architect_14511() {
    let env = FleetEnv::new();
    let dir = env.dir();
    let out = env.tm(&["fleet", "init", "--dir", dir_arg(&dir)]);
    assert!(out.status.success(), "{}", text(&out));
    let before = launch_pids(&env);

    let out = env.tm(&[
        "fleet",
        "relaunch",
        "--after-server-loss",
        "--dir",
        dir_arg(&dir),
    ]);

    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("nothing was stopped"),
        "{}",
        text(&out)
    );
    assert_eq!(launch_pids(&env), before, "{}", text(&out));
    assert!(
        before
            .iter()
            .all(|pid| { trusty_mpm::core::process::is_process_alive(*pid) })
    );
}

/// Wait for the note the daemon writes on a failed automatic restart.
fn wait_failure_shown(lab: &Lab) {
    let shown = || lab.listing(&["--json"]);
    wait_for(
        LAUNCH_BOUND,
        "`tm session ls` says that the automatic restart failed and why",
        || format!("{}\n{}", shown(), lab.log()),
        || {
            let text = shown();
            text.contains("automatic restart") && text.contains("resuming the Architect's")
        },
    );
}

/// #14511: a launch that fails is tried once per lost server, also when the
/// daemon restarts; the next lost server gets its own attempt.
#[test]
fn a_failed_architect_restart_is_not_repeated_after_a_daemon_restart_14511() {
    let mut lab = Lab::new(Some(true));
    lab.saved_conversation();
    lab.env.mark(RESUME_FAILS);
    lab.lose_server_across_a_daemon_restart();
    wait_failure_shown(&lab);
    assert_eq!(lab.launch_count(), 2, "one attempt:\n{}", lab.log());

    lab.stop_daemon();
    lab.start_daemon();
    lab.assert_stays_down(2);
}

/// #14511: a failed automatic restart leaves the conversation record as it
/// was, so a later relaunch by a person resumes that conversation.
#[test]
fn a_failed_architect_restart_keeps_the_conversation_14511() {
    let mut lab = Lab::new(Some(true));
    let conversation = lab.saved_conversation();
    let saved = std::fs::read(lab.env.conversation_record()).expect("conversation record");
    lab.env.mark(RESUME_FAILS);
    lab.lose_server_across_a_daemon_restart();
    wait_failure_shown(&lab);
    assert_eq!(
        std::fs::read(lab.env.conversation_record()).ok(),
        Some(saved),
        "the failed attempt changed the conversation record"
    );

    std::fs::remove_file(lab.env.bin.path().join(RESUME_FAILS)).expect("unmark");
    let out = lab.fleet(&["relaunch"]);
    assert!(out.status.success(), "{}\n{}", text(&out), lab.log());
    let last = lab.env.launches(3).last().cloned().unwrap_or_default();
    assert_eq!(flag_value(&last, "--resume"), Some(conversation.as_str()));
}

/// #14511: a person killed the Architect's session while its server lived
/// on. That is a stop, and a later loss of the server does not undo it.
#[test]
fn a_killed_architect_session_stays_down_after_a_server_loss_14511() {
    let mut lab = Lab::new(Some(true));
    lab.stop_daemon();
    lab.env.kill_session(ARCHITECT);
    assert!(
        tmux_cmd(lab.env.tmux_dir.path(), &["has-session", "-t", POLLER])
            .status()
            .expect("run tmux")
            .success(),
        "the poller keeps the server alive"
    );
    lab.start_daemon();
    lab.wait_field(DAEMON_BOUND, "stop_cause", "deliberate");

    lab.lose_server_across_a_daemon_restart();
    lab.assert_stays_down(1);
}

/// #14511: a person exited `claude` in the Architect's pane. That is a stop
/// too, and a later loss of the server does not undo it.
#[test]
fn an_exited_architect_stays_down_after_a_server_loss_14511() {
    let mut lab = Lab::new(Some(true));
    let pid = *launch_pids(&lab.env).first().expect("the Architect's pid");
    kill_and_wait(pid);
    lab.wait_field(REAP_BOUND, "stop_cause", "deliberate");

    lab.lose_server_across_a_daemon_restart();
    lab.assert_stays_down(1);
}

/// The `PATH` launchd gives a daemon whose plist sets none.
const LAUNCHD_PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";

/// Put a `name` in the scratch HOME's `~/.local/bin` that logs its arguments
/// and runs `target`; returns the log.
///
/// #12442: the stub runs once here with `version`, so macOS's first-exec check
/// is not paid inside `tm`'s 5 s version probe. The log is then emptied, so
/// every line in it is a later caller's.
fn home_stub(lab: &Lab, name: &str, target: &Path, version: &str) -> PathBuf {
    let bin = lab.env.home.path().join(".local/bin");
    std::fs::create_dir_all(&bin).expect("~/.local/bin");
    let log = lab.root.path().join(format!("{name}-stub.log"));
    let stub = bin.join(name);
    // See #10248
    trusty_common::exec_stub::write_executable(
        &stub,
        format!(
            "#!/bin/sh\necho \"$*\" >> {:?}\nexec {:?} \"$@\"\n",
            log.display().to_string(),
            target.display().to_string(),
        ),
    )
    .expect("home stub");
    warm(&stub, &[version]);
    std::fs::write(&log, "").expect("empty the stub log");
    log
}

/// #14511: a daemon on launchd's short `PATH` brings both back. The launch
/// finds `claude`, and the poller's script finds its bare `tmux`, in the
/// operator's `~/.local/bin`. Both are this test's stubs, ahead of any other.
#[test]
fn a_daemon_on_the_launchd_path_restarts_the_architect_14511() {
    let system = |name: &str| {
        LAUNCHD_PATH
            .split(':')
            .any(|dir| Path::new(dir).join(name).exists())
    };
    assert!(!system("claude"), "a real claude is on {LAUNCHD_PATH}");
    let mut lab = Lab::new(Some(true));
    let claude = home_stub(
        &lab,
        "claude",
        &lab.env.bin.path().join("claude"),
        "--version",
    );
    let real = trusty_common::bin_resolve::resolve_binary("tmux").expect("tmux");
    let tmux = home_stub(&lab, "tmux", &real, "-V");
    lab.stop_daemon();
    lab.kill_server();
    lab.daemon_path = Some(LAUNCHD_PATH);
    lab.start_daemon();

    lab.wait_restarted(LAUNCH_BOUND);
    assert_eq!(lab.launch_count(), 2, "{}", lab.log());
    let read = |log: &Path| std::fs::read_to_string(log).unwrap_or_default();
    assert!(
        read(&claude).lines().any(|args| args == "--version"),
        "the version was not read from the stub: {}",
        read(&claude)
    );
    // Linux may have its tmux in /usr/bin, where the daemon's own PATH finds it.
    assert!(
        system("tmux")
            || read(&tmux)
                .lines()
                .any(|args| args.starts_with("new-session") && args.contains(POLLER)),
        "the poller's script did not run the stub: {}",
        read(&tmux)
    );
}

/// #14511: an Architect that was down before this version first ran stays
/// down, also when the switch goes on only later. The next loss, of an
/// Architect a person started since, is handled as any other.
#[test]
fn a_stop_from_before_the_first_run_is_not_undone_14511() {
    let mut lab = Lab::new(Some(false));
    lab.lose_server_across_a_daemon_restart();
    lab.wait_field(DAEMON_BOUND, "state", "stopped");
    lab.stop_daemon();
    lab.forget_attempts();

    lab.start_daemon();
    lab.assert_stays_down(1);
    lab.set_switch(true);
    lab.assert_stays_down(1);

    let out = lab.fleet(&["relaunch"]);
    assert!(out.status.success(), "{}\n{}", text(&out), lab.log());
    assert_eq!(lab.launch_count(), 2, "{}", lab.log());
    lab.kill_server();
    lab.wait_restarted(REAP_BOUND);
    assert_eq!(lab.launch_count(), 3, "{}", lab.log());
}

/// #14511: an Architect that runs when this version first runs is restarted
/// after a later loss of its server.
#[test]
fn an_architect_running_at_the_first_run_is_restarted_after_a_loss_14511() {
    let mut lab = Lab::new(Some(true));
    lab.stop_daemon();
    lab.forget_attempts();
    lab.start_daemon();
    wait_for(
        DAEMON_BOUND,
        "the first run is on record",
        || lab.log(),
        || lab.attempt_file().exists(),
    );

    lab.kill_server();
    lab.wait_restarted(REAP_BOUND);
    assert_eq!(lab.launch_count(), 2, "{}", lab.log());
}

/// #14511: the Architect comes back but its poller does not. `tm session ls`
/// says so with the script's own reason, and the Architect stays `active`.
#[test]
fn a_poller_that_stays_down_is_shown_beside_a_running_architect_14511() {
    let lab = Lab::new(Some(true));
    let script = lab.env.dir().join("scripts/start-fleet-poll.sh");
    std::fs::write(script, "echo 'no poller for you' >&2\nexit 7\n").expect("script");
    lab.kill_server();

    wait_for(
        REAP_BOUND,
        "`tm session ls` says why the poller is down",
        || format!("{}\n{}", lab.listing(&[]), lab.log()),
        || {
            lab.listing(&[]).lines().any(|row| {
                row.contains(ARCHITECT)
                    && row.contains("the Architect runs")
                    && row.contains("no poller for you")
            })
        },
    );
    assert_eq!(lab.field(ARCHITECT, "state").as_deref(), Some("active"));
    assert!(lab.env.has_session(ARCHITECT), "{}", lab.log());
    assert!(!lab.env.has_session(POLLER), "{}", lab.log());
    assert_eq!(lab.launch_count(), 2, "{}", lab.log());
}
