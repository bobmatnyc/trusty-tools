//! Stop exactly the daemon bound to this environment's socket (#12226).
//!
//! Why: `tm stop` chose its targets by process name, so a stop run under a
//! sandbox env also stopped the host daemon (#12226). `tm restart` did the
//! same through `pkill -f "tm daemon"`. The socket a `tm` command resolves is
//! the daemon's identity for that env (#6288, ADR-0032), and the kernel names
//! the process listening on it.
//! What: [`env_socket`] turns the resolved locator into a socket path;
//! [`bound_daemon_pid`] dials that socket and reads the listener's pid
//! (`SO_PEERCRED` on Linux, `LOCAL_PEERPID` on macOS); [`terminate`] signals
//! that one pid (TERM, a grace period, then KILL) and reports how it exited.
//! Nothing here scans the process table, so no other daemon can be selected.
//! Test: `stop_scoped_to_one_socket_leaves_the_other_daemon_running`,
//! `stop_with_no_daemon_bound_names_the_socket_and_stops_nothing`,
//! `env_socket_refuses_a_locator_that_names_no_socket` in
//! `daemon_stop_tests.rs`.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// How long a dial to the socket may take before it counts as "no daemon".
const DIAL_TIMEOUT: Duration = Duration::from_secs(2);
/// How long the daemon gets to exit after SIGTERM before SIGKILL.
const TERM_GRACE: Duration = Duration::from_secs(5);
/// How long the daemon gets to exit after SIGKILL.
const KILL_GRACE: Duration = Duration::from_secs(1);

/// How a [`terminate`] call ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Terminated {
    /// The pid exited within the grace period after SIGTERM.
    OnTerm,
    /// The pid ignored SIGTERM and exited after SIGKILL.
    OnKill,
    /// The pid was still alive after SIGKILL.
    Survived,
}

/// The socket path a resolved daemon locator names.
///
/// Why: `tm`'s dispatch resolves the daemon locator once, honouring
/// `TRUSTY_MPM_SOCKET`, `TRUSTY_DATA_DIR_OVERRIDE` and the #9556 sandbox
/// refusal; the stop path must target that same socket and no other.
/// What: the path inside a socket locator; an error naming the locator when it
/// is a refusal sentinel (`ISOLATED_NO_DAEMON_URL`, `REFUSED_DAEMON_URL`).
/// Test: `env_socket_refuses_a_locator_that_names_no_socket`.
pub(crate) fn env_socket(url: &str) -> anyhow::Result<PathBuf> {
    trusty_mpm::core::socket_from_locator(url).ok_or_else(|| {
        anyhow::anyhow!(
            "no daemon socket resolved for this environment (`{url}`); nothing was stopped. \
             Set TRUSTY_MPM_SOCKET to the socket of the daemon to stop"
        )
    })
}

/// The pid of the process listening on `socket`.
///
/// Why: #12226 — the listener on this env's socket is the one daemon this env
/// owns. A name match selects every daemon on the host, the real one included.
/// What: connects once (bounded by [`DIAL_TIMEOUT`]) and returns the kernel's
/// peer pid for the connection, which is the process that called `listen` on
/// the socket. Errors, each naming `socket` and saying nothing was stopped:
/// the dial failed (no socket file, nothing listening, timeout), or the
/// kernel reported no peer pid. There is no fallback to a process scan.
/// Test: `stop_scoped_to_one_socket_leaves_the_other_daemon_running`,
/// `stop_with_no_daemon_bound_names_the_socket_and_stops_nothing`.
pub(crate) async fn bound_daemon_pid(socket: &Path) -> anyhow::Result<u32> {
    let shown = socket.display();
    let stream =
        match tokio::time::timeout(DIAL_TIMEOUT, tokio::net::UnixStream::connect(socket)).await {
            Ok(Ok(stream)) => stream,
            Ok(Err(e)) => {
                anyhow::bail!("no trusty-mpm daemon is bound to {shown} ({e}); nothing was stopped")
            }
            Err(_) => anyhow::bail!(
                "no trusty-mpm daemon answered on {shown} within {}s; nothing was stopped",
                DIAL_TIMEOUT.as_secs()
            ),
        };
    trusty_common::uds::peer_pid(&stream).ok_or_else(|| {
        anyhow::anyhow!(
            "{shown} is served, but the kernel reported no listener pid; nothing was stopped"
        )
    })
}

/// Stop one pid: SIGTERM, wait, then SIGKILL and wait again.
///
/// Why: the one signalling routine `tm stop` and `tm restart` share, so the
/// two cannot diverge on which process they signal (#12226).
/// What: sends SIGTERM to `pid` only, polls [`super::pid_alive`] for up to
/// [`TERM_GRACE`], then sends SIGKILL and polls for up to [`KILL_GRACE`].
/// Precondition: `pid` came from [`bound_daemon_pid`].
/// Test: `stop_scoped_to_one_socket_leaves_the_other_daemon_running`.
pub(crate) async fn terminate(pid: u32) -> Terminated {
    let _ = super::send_signal(pid, "TERM");
    if exited_within(pid, TERM_GRACE).await {
        return Terminated::OnTerm;
    }
    let _ = super::send_signal(pid, "KILL");
    if exited_within(pid, KILL_GRACE).await {
        Terminated::OnKill
    } else {
        Terminated::Survived
    }
}

/// Poll every 100 ms until `pid` is gone or `within` passes.
async fn exited_within(pid: u32, within: Duration) -> bool {
    let deadline = Instant::now() + within;
    loop {
        if !super::pid_alive(pid) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[cfg(test)]
#[path = "daemon_stop_tests.rs"]
mod tests;
