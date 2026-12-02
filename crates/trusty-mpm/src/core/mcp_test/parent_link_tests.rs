//! #12519: a trusty-memory daemon that a probe autostarts must not outlive the
//! process that ran the probe.
//!
//! Why: `trusty-memory serve --stdio` autostarts a setsid-detached
//! `serve --foreground` daemon and hands back no handle. `kill_on_drop` reaps
//! only the bridge, so the daemon was reparented to pid 1 and ran on after the
//! test — five such orphans were alive on 2026-12-02. A SIGKILLed or panicking
//! spawner runs no cleanup, so the only cover is the daemon's own parent-death
//! watchdog, which arms only when the spawn carries `TRUSTY_EXIT_WITH_PARENT`.
//! What: each case re-runs this test binary as a helper ([`spawner_helper`])
//! with its own `TRUSTY_DATA_DIR_OVERRIDE`. The helper runs one probe, reads the
//! daemon's pid from the socket peer credentials, records it, and then panics
//! or waits to be SIGKILLed. The case then polls that one recorded pid and
//! fails unless it exits within [`EXIT_BOUND`]. A [`RecordedDaemon`] guard
//! stops the recorded pid when the assertion fails, so a red run leaks nothing.
//! Test: `a_stdio_probe_spawn_carries_the_parent_death_stamp`,
//! `a_probe_daemon_exits_when_its_spawner_is_killed`,
//! `a_probe_daemon_exits_when_its_spawner_panics`,
//! `a_tui_metrics_daemon_exits_when_its_spawner_is_killed`.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// Selects the helper's mode, `<spawner>:<end>`; unset makes the helper a no-op.
const HELPER_ENV: &str = "TM_12519_HELPER";

/// File the helper writes the daemon pid to.
const OUT_ENV: &str = "TM_12519_OUT";

/// How long a helper gets to start the daemon and record its pid.
const START_BOUND: Duration = Duration::from_secs(120);

/// How long the daemon gets to exit once its spawner is gone. The watchdog
/// polls every 250 ms and allows a 10 s graceful shutdown before it forces the
/// exit, so 30 s is a bound, not a race.
const EXIT_BOUND: Duration = Duration::from_secs(30);

/// How a case's helper ends.
#[derive(Clone, Copy, Debug)]
enum End {
    /// The case SIGKILLs the helper: no `Drop`, no unwind.
    Kill,
    /// The helper panics after the probe, as a failing test does.
    Panic,
}

/// The libtest name of [`spawner_helper`], for `--exact`.
fn helper_test_name() -> String {
    let path = module_path!();
    let rel = path.split_once("::").map_or(path, |(_, rest)| rest);
    format!("{rel}::spawner_helper")
}

/// True while `pid` names a live process (EPERM counts as alive).
fn alive(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    // SAFETY: kill with signal 0 only probes; it has no memory preconditions.
    let rc = unsafe { libc::kill(pid, 0) };
    rc == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// Send `sig` to the one recorded `pid`.
fn signal(pid: u32, sig: libc::c_int) {
    if let Ok(pid) = libc::pid_t::try_from(pid) {
        // SAFETY: kill has no memory-safety preconditions.
        unsafe {
            libc::kill(pid, sig);
        }
    }
}

/// Poll `pid` until it is gone or `bound` passes; true when it is gone.
fn exits_within(pid: u32, bound: Duration) -> bool {
    let deadline = Instant::now() + bound;
    while Instant::now() < deadline {
        if !alive(pid) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    !alive(pid)
}

/// The daemon pid a case recorded; `Drop` stops that pid if it still runs.
///
/// Why: on the pre-fix code the daemon outlives the case, and the case must
/// not become the leak it reports. Only this recorded pid is ever signalled.
struct RecordedDaemon(u32);

impl Drop for RecordedDaemon {
    fn drop(&mut self) {
        if !alive(self.0) {
            return;
        }
        eprintln!("#12519: stopping recorded daemon pid {}", self.0);
        signal(self.0, libc::SIGTERM);
        if !exits_within(self.0, Duration::from_secs(10)) {
            signal(self.0, libc::SIGKILL);
            let _ = exits_within(self.0, Duration::from_secs(5));
        }
    }
}

/// Wait until the helper writes a pid to `out`, or exits, or `bound` passes.
fn wait_for_pid(out: &Path, helper: &mut Child, bound: Duration) -> Option<u32> {
    let deadline = Instant::now() + bound;
    while Instant::now() < deadline {
        if let Some(pid) = std::fs::read_to_string(out)
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
        {
            return Some(pid);
        }
        if matches!(helper.try_wait(), Ok(Some(_))) {
            // One last read: the helper may have written and then panicked.
            return std::fs::read_to_string(out)
                .ok()
                .and_then(|s| s.trim().parse::<u32>().ok());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    None
}

/// Run one case: helper `spawner` ends by `end`; its daemon must then exit.
fn run_case(spawner: &str, end: End) {
    if which::which("trusty-memory").is_err() {
        eprintln!("SKIP: trusty-memory not on PATH");
        return;
    }
    // Under /tmp: the socket path must fit sun_path, which a macOS $TMPDIR
    // plus the data-dir layout does not.
    let dir = tempfile::Builder::new()
        .prefix("tm12519-")
        .tempdir_in("/tmp")
        .expect("temp dir");
    let data = dir.path().join("data");
    let out = dir.path().join("daemon.pid");
    let log_path = dir.path().join("helper.log");
    let log = std::fs::File::create(&log_path).expect("helper log");
    let mode = format!(
        "{spawner}:{}",
        match end {
            End::Kill => "kill",
            End::Panic => "panic",
        }
    );
    let mut helper = Command::new(std::env::current_exe().expect("test binary"))
        .args([
            "--exact",
            &helper_test_name(),
            "--include-ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(HELPER_ENV, &mode)
        .env(OUT_ENV, &out)
        .env(trusty_common::data_dir::DATA_DIR_OVERRIDE_ENV, &data)
        .env_remove(trusty_common::parent_death::ENV_EXIT_WITH_PARENT)
        .stdin(Stdio::null())
        .stdout(log.try_clone().expect("log fd"))
        .stderr(log)
        .spawn()
        .expect("spawn helper");
    let helper_log = || std::fs::read_to_string(&log_path).unwrap_or_default();

    let Some(pid) = wait_for_pid(&out, &mut helper, START_BOUND) else {
        let _ = helper.kill();
        let _ = helper.wait();
        panic!(
            "{mode}: helper recorded no daemon pid; log:\n{}",
            helper_log()
        );
    };
    let daemon = RecordedDaemon(pid);
    eprintln!("#12519: {mode}: recorded daemon pid {pid}");

    match end {
        End::Kill => {
            helper.kill().expect("SIGKILL helper");
            let _ = helper.wait();
        }
        End::Panic => {
            let status = helper.wait().expect("helper exit");
            assert!(!status.success(), "{mode}: the helper was meant to panic");
        }
    }
    assert!(
        exits_within(daemon.0, EXIT_BOUND),
        "{mode}: trusty-memory daemon pid {pid} outlived its spawner by {EXIT_BOUND:?}; \
         helper log:\n{}",
        helper_log()
    );
}

/// Helper body, run only in a child of [`run_case`].
///
/// What: runs one probe of `trusty-memory` under the inherited data-dir
/// override, writes the pid serving that override's socket to the file
/// `OUT_ENV` names, then panics or sleeps until SIGKILLed.
#[tokio::test]
#[ignore = "helper for the #12519 cases; a no-op unless TM_12519_HELPER is set"]
async fn spawner_helper() {
    let Ok(mode) = std::env::var(HELPER_ENV) else {
        return;
    };
    let out = PathBuf::from(std::env::var(OUT_ENV).expect("TM_12519_OUT"));
    let (spawner, end) = mode.split_once(':').expect("mode is spawner:end");
    let bound = Duration::from_secs(90);
    match spawner {
        "probe" => {
            let entry = crate::core::mcp_config::builtin_server_entry("trusty-memory")
                .expect("builtin trusty-memory entry");
            let target = super::make_target("trusty-memory".to_string(), entry);
            let outcome = super::probe_target(&target, bound).await;
            eprintln!("#12519 helper: probe outcome {outcome:?}");
        }
        #[cfg(feature = "tui")]
        "tui" => {
            let update = crate::tui::home::probe::fetch_metrics(
                crate::tui::home::services::ServiceId::Memory,
                bound,
            )
            .await;
            eprintln!("#12519 helper: metrics ok = {}", update.result.is_ok());
        }
        other => panic!("unknown spawner {other}"),
    }
    let socket = trusty_common::daemon_socket_path("trusty-memory").expect("socket path");
    let stream = tokio::net::UnixStream::connect(&socket)
        .await
        .expect("the probe left a daemon serving the override socket");
    let pid = trusty_common::uds::peer_pid(&stream).expect("daemon peer pid");
    drop(stream);
    eprintln!(
        "#12519 helper: daemon pid {pid}, helper pid {}",
        std::process::id()
    );
    std::fs::write(&out, pid.to_string()).expect("write daemon pid");
    if end == "panic" {
        panic!("#12519 helper: deliberate panic after the probe");
    }
    loop {
        tokio::time::sleep(Duration::from_secs(3600)).await;
    }
}

/// `tm mcp test`'s stdio probe: SIGKILL its spawner and the daemon exits.
#[test]
#[ignore = "requires trusty-memory on PATH; starts a real daemon in a temp dir"]
fn a_probe_daemon_exits_when_its_spawner_is_killed() {
    run_case("probe", End::Kill);
}

/// `tm mcp test`'s stdio probe: a panicking spawner takes the daemon with it.
#[test]
#[ignore = "requires trusty-memory on PATH; starts a real daemon in a temp dir"]
fn a_probe_daemon_exits_when_its_spawner_panics() {
    run_case("probe", End::Panic);
}

/// The TUI home's metrics fallback: SIGKILL its spawner and the daemon exits.
#[cfg(feature = "tui")]
#[test]
#[ignore = "requires trusty-memory on PATH; starts a real daemon in a temp dir"]
fn a_tui_metrics_daemon_exits_when_its_spawner_is_killed() {
    run_case("tui", End::Kill);
}

/// The stdio probe's spawn carries this process's parent-death stamp.
///
/// Why: the live cases above need trusty-memory and are ignored, so CI would
/// not see the stamp dropped; this case needs only `sh`.
#[tokio::test]
async fn a_stdio_probe_spawn_carries_the_parent_death_stamp() {
    let dir = tempfile::tempdir().expect("temp dir");
    let out = dir.path().join("stamp");
    let script = format!(
        "printf %s \"${}\" > '{}'",
        trusty_common::parent_death::ENV_EXIT_WITH_PARENT,
        out.display()
    );
    let entry = serde_json::json!({"type": "stdio", "command": "sh", "args": ["-c", script]});
    let target = super::make_target("stamp".to_string(), entry);
    // The server exits without answering; only its environment matters here.
    let _ = super::probe_target(&target, Duration::from_secs(5)).await;
    let stamp = std::fs::read_to_string(&out).expect("the stub server ran");
    let pid = std::process::id().to_string();
    assert!(
        stamp == pid || stamp.starts_with(&format!("{pid}:")),
        "stamp {stamp:?} does not name this process {pid}"
    );
}
