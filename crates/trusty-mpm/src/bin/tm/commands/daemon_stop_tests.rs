//! #12226 regression tests for the socket-scoped stop path.
//!
//! Every process here is a `sleep` child this test spawns. Each one listens on
//! a socket in a tempdir: the child itself calls `socket`/`bind`/`listen` in
//! `pre_exec`, so the kernel names the child as the listener, and the open
//! listener survives the `exec` of `sleep`. No test can select a real daemon:
//! the selector reads one socket's peer pid and never scans the process table.

use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::process::CommandExt as _;
use std::path::Path;

use super::*;

/// Kills and reaps its child on drop, so a failing assertion leaves no
/// process behind.
struct KillOnDrop(std::process::Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Spawn `sleep 30` holding a listening unix socket at `socket`.
///
/// What: builds the `sockaddr_un` in the parent, then in the child, before
/// `exec`, calls only the async-signal-safe `socket`, `bind` and `listen`. The
/// fd has no `CLOEXEC`, so `sleep` keeps it; `spawn` returns after the `exec`,
/// so the socket is listening by then.
fn listening_stand_in(socket: &Path) -> std::process::Child {
    // SAFETY: `sockaddr_un` is plain old data; all-zero is a valid value.
    let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
    let bytes = socket.as_os_str().as_bytes();
    assert!(
        bytes.len() < addr.sun_path.len(),
        "socket path too long for sun_path: {}",
        socket.display()
    );
    for (dst, src) in addr.sun_path.iter_mut().zip(bytes) {
        *dst = *src as libc::c_char;
    }
    let len = std::mem::size_of::<libc::sockaddr_un>() as libc::socklen_t;
    let mut cmd = std::process::Command::new("sleep");
    cmd.arg("30")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    // SAFETY: the closure runs between fork and exec and calls only
    // async-signal-safe syscalls on data copied in before the fork.
    unsafe {
        cmd.pre_exec(move || {
            let fd = libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0);
            if fd < 0 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::bind(fd, (&raw const addr).cast::<libc::sockaddr>(), len) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::listen(fd, 8) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    cmd.spawn().expect("spawn listening sleep stand-in")
}

/// AC1/AC3: two stand-in daemons on two sockets; stopping the one bound to
/// socket A leaves the one on socket B alive.
///
/// Why: #12226 — `tm stop` under a sandbox env stopped the host daemon too.
/// What: the selector returns each stand-in's own pid for its own socket;
/// `terminate` on A's pid ends A on SIGTERM while B's pid stays alive. A's
/// child is reaped on a thread so its exit is not hidden by a zombie.
/// Test: this is the test.
#[tokio::test]
async fn stop_scoped_to_one_socket_leaves_the_other_daemon_running() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let sock_a = tmp.path().join("a.sock");
    let sock_b = tmp.path().join("b.sock");
    let mut a = listening_stand_in(&sock_a);
    let b = KillOnDrop(listening_stand_in(&sock_b));
    let (pid_a, pid_b) = (a.id(), b.0.id());
    let reaper = std::thread::spawn(move || a.wait());

    let selected_a = bound_daemon_pid(&sock_a).await.expect("A is bound");
    let selected_b = bound_daemon_pid(&sock_b).await.expect("B is bound");
    assert_eq!(selected_a, pid_a, "socket A's listener is stand-in A");
    assert_eq!(selected_b, pid_b, "socket B's listener is stand-in B");

    let outcome = terminate(selected_a).await;
    if outcome != Terminated::OnTerm {
        // Our own child, by pid: never leave it running past a failure.
        let _ = super::super::send_signal(pid_a, "KILL");
    }
    let _ = reaper.join();
    assert_eq!(outcome, Terminated::OnTerm, "stand-in A exits on SIGTERM");
    assert!(!super::super::pid_alive(pid_a), "stand-in A is stopped");
    assert!(
        super::super::pid_alive(pid_b),
        "the daemon on the other socket must still be running"
    );
    assert_eq!(
        bound_daemon_pid(&sock_b).await.expect("B still bound"),
        pid_b,
        "socket B is still served by stand-in B"
    );
}

/// AC2: with no daemon bound to the env's socket, the selector errors, names
/// the socket, and nothing is signalled.
///
/// What: a path with no socket file, and a socket file nobody listens on
/// (a stand-in's socket, the stand-in killed and reaped), both refuse with a
/// message naming the path. A stand-in on another socket is still alive
/// afterwards.
/// Test: this is the test.
#[tokio::test]
async fn stop_with_no_daemon_bound_names_the_socket_and_stops_nothing() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let other = tmp.path().join("other.sock");
    let bystander = KillOnDrop(listening_stand_in(&other));
    let missing = tmp.path().join("missing.sock");
    let stale = tmp.path().join("stale.sock");
    // #12332: an in-process listener's fd leaks into a sibling test's fork until
    // its exec; a child's listener exists only in the child, gone once reaped.
    let mut stale_owner = listening_stand_in(&stale);
    stale_owner.kill().expect("kill the stale socket's owner");
    stale_owner.wait().expect("reap the stale socket's owner");
    assert!(stale.exists(), "the stale socket file stays behind");

    for socket in [&missing, &stale] {
        let err = bound_daemon_pid(socket)
            .await
            .expect_err("nothing listens there");
        let msg = format!("{err:#}");
        assert!(
            msg.contains(&socket.display().to_string()),
            "the error must name the socket it looked for: {msg}"
        );
        assert!(msg.contains("nothing was stopped"), "{msg}");
    }
    assert!(
        super::super::pid_alive(bystander.0.id()),
        "a refused stop signals no process"
    );
}

/// AC2: a refusal sentinel from dispatch names no socket, so nothing is
/// selected.
///
/// Test: this is the test.
#[test]
fn env_socket_refuses_a_locator_that_names_no_socket() {
    let err = env_socket(trusty_mpm::core::ISOLATED_NO_DAEMON_URL).expect_err("a sentinel");
    assert!(format!("{err}").contains("TRUSTY_MPM_SOCKET"), "{err}");
    let path = Path::new("/tmp/tm-12226/trusty-mpm.sock");
    let locator = trusty_mpm::core::socket_locator(path);
    assert_eq!(env_socket(&locator).expect("a socket locator"), path);
}
