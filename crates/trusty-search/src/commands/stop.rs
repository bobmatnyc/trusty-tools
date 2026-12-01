//! Handler for `trusty-search stop`.

// #2936: one `pid_alive` for the crate. This file used to carry a byte-identical
// private copy of `service::daemon::pid_alive`; adding a third caller in
// `core::store::staging_reap` would have made that two copies to keep in step.
// #11085: Linux runs `commands::linux_lifecycle::stop` instead.
#[cfg(not(target_os = "linux"))]
use crate::service::daemon::pid_alive;
#[cfg(not(target_os = "linux"))]
use anyhow::{bail, Result};
#[cfg(not(target_os = "linux"))]
use colored::Colorize;
#[cfg(not(target_os = "linux"))]
use std::path::Path;
#[cfg(not(target_os = "linux"))]
use std::time::{Duration, Instant};

/// How long a dial to the env's socket may take before it counts as "no daemon".
#[cfg(not(target_os = "linux"))]
const DIAL_TIMEOUT: Duration = Duration::from_secs(2);

/// Why: extracted from `main()`. Stopping is a socket lookup, SIGTERM and a
/// poll loop — clearer in its own function.
/// What: resolves this env's daemon socket (`TRUSTY_DATA_DIR` aware, #7801),
/// asks the kernel which pid listens on it, and stops that one pid through
/// [`stop_bound_daemon`]. The grace is
/// [`trusty_common::shutdown::termination_grace`] (#4393).
///
/// #12227: `stop` used to scan the process table for every process named
/// `trusty-search` with `start` in argv and signal all of them, so a stop run
/// under a sandbox data dir also stopped the real daemon. The socket is the
/// daemon's identity for this env; a daemon on any other socket is never
/// signalled, and nothing bound is an error naming the socket.
/// Test: `stop_scoped_to_one_socket_leaves_the_other_daemon_running`,
/// `stop_with_no_daemon_bound_names_the_socket_and_stops_nothing`,
/// `stop_window_covers_the_flush_floor`.
#[cfg(not(target_os = "linux"))]
pub async fn handle_stop() -> Result<()> {
    // #12227: this env's socket, never a process-name scan.
    let socket = crate::service::socket::socket_path()?;
    // #9214: a current daemon writes no port file; an older one did, beside
    // its lockfile. Resolve it via the same override as daemon_dir() (#281).
    let port_path = if let Ok(dir) = std::env::var("TRUSTY_DATA_DIR") {
        Some(std::path::PathBuf::from(dir).join("daemon.port"))
    } else {
        dirs::data_local_dir().map(|d| d.join("trusty-search").join("daemon.port"))
    };
    stop_bound_daemon(
        &socket,
        port_path.as_deref(),
        trusty_common::shutdown::termination_grace(),
    )
    .await
    .map(|_| ())
}

/// The pid of the process listening on `socket`.
///
/// Why: #12227 — the listener on this env's socket is the one daemon this env
/// owns; a name match selects every daemon on the host, the real one included.
/// What: connects once (bounded by [`DIAL_TIMEOUT`]) and returns the kernel's
/// peer pid for the connection: the process that called `listen` on the
/// socket. There is no fallback to a process scan.
///
/// # Errors
///
/// Each names `socket` and says nothing was stopped: the dial failed (no
/// socket file, nothing listening, timeout), or the kernel named no peer pid.
///
/// Test: `stop_scoped_to_one_socket_leaves_the_other_daemon_running`,
/// `stop_with_no_daemon_bound_names_the_socket_and_stops_nothing`.
#[cfg(not(target_os = "linux"))]
pub(crate) async fn bound_daemon_pid(socket: &Path) -> Result<u32> {
    let shown = socket.display();
    let dial = tokio::time::timeout(DIAL_TIMEOUT, tokio::net::UnixStream::connect(socket)).await;
    let stream = match dial {
        Ok(Ok(stream)) => stream,
        Ok(Err(e)) => {
            bail!("no trusty-search daemon is bound to {shown} ({e}); nothing was stopped")
        }
        Err(_) => bail!(
            "no trusty-search daemon answered on {shown} within {}s; nothing was stopped",
            DIAL_TIMEOUT.as_secs()
        ),
    };
    trusty_common::uds::peer_pid(&stream).ok_or_else(|| {
        anyhow::anyhow!(
            "{shown} is served, but the kernel reported no listener pid; nothing was stopped"
        )
    })
}

/// Stop the one daemon bound to `socket` and return its pid.
///
/// Why: #12227 — the selection and the signalling in one function a test can
/// drive against a tempdir socket, so no test ever reaches a real daemon.
/// What: [`bound_daemon_pid`] picks the pid; it is refused when it is this
/// process. SIGTERM, then poll up to `grace` for the pid to exit and for the
/// legacy `port_path` to disappear, then SIGKILL a survivor and wait up to
/// [`KILL_WAIT`] for it to go. Only that pid is ever signalled. Success means
/// the pid was verified gone.
///
/// # Errors
///
/// Every [`bound_daemon_pid`] error, and a listener that is this process.
/// #12227: also a signal that could not be sent (anything but ESRCH, which
/// means the pid is already gone), and a pid still alive after SIGKILL and
/// its wait; each names the pid and the socket.
///
/// Test: `stop_scoped_to_one_socket_leaves_the_other_daemon_running`,
/// `stop_with_no_daemon_bound_names_the_socket_and_stops_nothing`,
/// `stop_fails_when_the_daemon_is_still_alive_after_sigkill`,
/// `stop_fails_when_the_signal_is_denied`,
/// `stop_treats_an_already_gone_pid_as_stopped`.
#[cfg(not(target_os = "linux"))]
pub(crate) async fn stop_bound_daemon(
    socket: &Path,
    port_path: Option<&Path>,
    grace: Duration,
) -> Result<u32> {
    stop_bound_daemon_with(socket, port_path, grace, &send_signal).await
}

/// How long a SIGKILLed pid gets to leave the process table.
#[cfg(not(target_os = "linux"))]
const KILL_WAIT: Duration = Duration::from_secs(2);

/// A signal sender: `(pid, "TERM" | "KILL")`. Injected so a test can answer
/// EPERM without touching a real process.
#[cfg(not(target_os = "linux"))]
type SignalFn<'a> = &'a dyn Fn(u32, &str) -> std::io::Result<()>;

/// Send `sig` to `pid`; ESRCH (already gone) is success, any other error fails.
///
/// Why: #12227 — a dropped signal error let `stop` report success for a
/// daemon it never reached.
/// What: maps the sender's result; the error names the pid and `socket`.
/// Test: `stop_fails_when_the_signal_is_denied`,
/// `stop_treats_an_already_gone_pid_as_stopped`.
#[cfg(not(target_os = "linux"))]
fn deliver(signal: SignalFn<'_>, pid: u32, sig: &str, socket: &Path) -> Result<()> {
    match signal(pid, sig) {
        Ok(()) => Ok(()),
        Err(e) if e.raw_os_error() == Some(libc::ESRCH) => Ok(()),
        Err(e) => bail!(
            "could not send SIG{sig} to trusty-search pid {pid} bound to {}: {e}; \
             the daemon was not verified stopped",
            socket.display()
        ),
    }
}

/// [`stop_bound_daemon`] with the signal sender injected.
///
/// Why: #12227 — the EPERM path cannot be reached by a stand-in the test owns.
/// What: the body of [`stop_bound_daemon`]; `signal` is `send_signal` in
/// production.
/// Test: as [`stop_bound_daemon`].
#[cfg(not(target_os = "linux"))]
pub(crate) async fn stop_bound_daemon_with(
    socket: &Path,
    port_path: Option<&Path>,
    grace: Duration,
    signal: SignalFn<'_>,
) -> Result<u32> {
    let pid = bound_daemon_pid(socket).await?;
    if pid == std::process::id() {
        bail!(
            "{} is served by this process (pid {pid}); refusing to signal it",
            socket.display()
        );
    }
    println!(
        "{} Stopping daemon (PID {pid}) bound to {}…",
        "⟳".cyan(),
        socket.display()
    );

    // #4113: under launchd this stop is temporary — say so, and name the
    // command that isn't.
    #[cfg(target_os = "macos")]
    if let Some(notice) = launchd_restart_notice(crate::commands::service::launchd_agent_loaded()) {
        println!("{} {notice}", "·".dimmed());
    }

    // #12227: a denied TERM is an error, not a silent no-op.
    deliver(signal, pid, "TERM", socket)?;

    // #4393: the window is the shared termination grace, not 5 s, so a daemon
    // mid-flush is not SIGKILLed on every stop that had real work to do.
    let deadline = Instant::now() + grace;
    let mut last_notice = Instant::now();
    loop {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let port_gone = port_path.map(|p| !p.exists()).unwrap_or(true);
        if !pid_alive(pid) && port_gone {
            println!("{} Daemon stopped", "✓".green());
            return Ok(pid);
        }
        if Instant::now() >= deadline {
            break;
        }
        // A 60 s silent wait reads as a hang. Say what is being waited on.
        if last_notice.elapsed() >= Duration::from_secs(5) {
            last_notice = Instant::now();
            println!(
                "{} still flushing index snapshots… (up to {}s, #4393)",
                "·".dimmed(),
                grace.as_secs()
            );
        }
    }

    if pid_alive(pid) {
        println!(
            "{} PID {pid} ignored SIGTERM — sending SIGKILL",
            "⚠".yellow()
        );
        deliver(signal, pid, "KILL", socket)?;
        // #12227: verify the pid left; a fixed sleep proved nothing.
        let kill_deadline = Instant::now() + KILL_WAIT;
        while pid_alive(pid) && Instant::now() < kill_deadline {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    // Final cleanup: stale port file from the SIGKILL'd daemon.
    if let Some(p) = port_path {
        if p.exists() && !pid_alive(pid) {
            let _ = std::fs::remove_file(p);
        }
    }

    if pid_alive(pid) {
        // #12227: a survivor is a failed stop, not a warning.
        bail!(
            "trusty-search pid {pid} bound to {} is still alive after SIGKILL; \
             the daemon was not stopped",
            socket.display()
        );
    }
    println!("{} Daemon stopped", "✓".green());
    Ok(pid)
}

/// Build the operator notice explaining that a launchd-supervised stop is
/// temporary, or `None` when the agent is not loaded.
///
/// Why: #4113 gave the LaunchAgent `KeepAlive=true` so a clean exit no longer
/// leaves search down forever. The cost is that `trusty-search stop` alone no
/// longer means "stay stopped" on a supervised host — launchd re-launches the
/// daemon after its throttle interval. Announcing that at the moment of the
/// stop, with the `launchctl bootout` command that does keep it stopped, means
/// the new policy never reads as "stop is broken".
/// What: pure — returns `None` when `agent_loaded` is false, otherwise the
/// message naming both the reason and the bootout target. Split out from the
/// print so the wording is unit-testable without touching `launchctl`.
/// Test: `launchd_restart_notice_absent_when_agent_not_loaded`,
/// `launchd_restart_notice_names_bootout_command`.
#[cfg(target_os = "macos")]
fn launchd_restart_notice(agent_loaded: bool) -> Option<String> {
    if !agent_loaded {
        return None;
    }
    let label = crate::commands::service::LAUNCHD_LABEL;
    Some(format!(
        "launchd will restart the daemon shortly ({label} sets KeepAlive=true, \
         issue #4113).\n  To stop it and keep it stopped: launchctl bootout \
         gui/$(id -u)/{label}"
    ))
}

// #11085: Linux stops through `linux_lifecycle`; only macOS signals by pid.
#[cfg(all(unix, not(target_os = "linux")))]
pub(crate) fn send_signal(pid: u32, sig: &str) -> std::io::Result<()> {
    use nix::sys::signal::{kill, Signal};
    let signal = match sig {
        "TERM" => Signal::SIGTERM,
        "KILL" => Signal::SIGKILL,
        other => {
            return Err(std::io::Error::other(format!("unsupported signal {other}")));
        }
    };
    // #12227: kill(2) directly, so the caller sees the errno (ESRCH vs EPERM);
    // the old `kill` subprocess reduced both to "exited 1".
    kill(nix::unistd::Pid::from_raw(pid as i32), signal)
        .map_err(|errno| std::io::Error::from_raw_os_error(errno as i32))
}

#[cfg(not(unix))]
pub(crate) fn send_signal(_pid: u32, _sig: &str) -> std::io::Result<()> {
    Err(std::io::Error::other(
        "signals unsupported on this platform",
    ))
}

// #12227: the socket-scoped stop, against tempdir stand-ins only.
#[cfg(all(test, not(target_os = "linux")))]
#[path = "stop_tests.rs"]
mod stop_tests;

#[cfg(test)]
mod window_tests {
    /// Why (#4393 — the mismatch, on the path the original filing missed
    /// entirely): `stop` allowed 5 s before SIGKILL while the daemon's own
    /// shutdown flush floors at 30 s per index, so a stop issued while an index
    /// had real work to flush killed it mid-write. Every termination path has to
    /// clear that floor or the flush is decorative.
    /// What: asserts the grace window `handle_stop` waits for covers
    /// `shutdown_flush::MIN_FLUSH_TIMEOUT_SECS`.
    /// Test: this IS the test.
    #[test]
    fn stop_window_covers_the_flush_floor() {
        let window = trusty_common::shutdown::termination_grace();
        let floor =
            std::time::Duration::from_secs(crate::service::shutdown_flush::MIN_FLUSH_TIMEOUT_SECS);
        assert!(
            window >= floor,
            "`stop`'s SIGKILL window ({window:?}) must cover the daemon's per-index \
             flush floor ({floor:?}) — 5 s against 30 s is the #4393 defect"
        );
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    /// Why: an unsupervised daemon really does stay stopped, so printing a
    /// launchd notice there would be wrong information, not extra help.
    /// What: asserts the notice is `None` when the agent is not loaded.
    /// Test: itself.
    #[test]
    fn launchd_restart_notice_absent_when_agent_not_loaded() {
        assert_eq!(launchd_restart_notice(false), None);
    }

    /// Why: the notice only earns its place if it hands the operator the
    /// command that actually keeps the daemon stopped — the whole tradeoff
    /// #4113 accepts is that `bootout`, not `stop`, is now the durable stop.
    /// What: asserts the message names the LaunchAgent label, the #4113
    /// rationale, and a `launchctl bootout` invocation.
    /// Test: itself.
    #[test]
    fn launchd_restart_notice_names_bootout_command() {
        let notice = launchd_restart_notice(true).expect("loaded agent must produce a notice");
        assert!(
            notice.contains(crate::commands::service::LAUNCHD_LABEL),
            "notice must name the LaunchAgent label, got: {notice}"
        );
        assert!(
            notice.contains("launchctl bootout"),
            "notice must give the command that keeps the daemon stopped, got: {notice}"
        );
        assert!(
            notice.contains("#4113"),
            "notice must cite the issue that changed the policy, got: {notice}"
        );
    }
}
