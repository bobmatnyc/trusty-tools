//! #12226: `tm stop` under a sandbox env stops only the daemon on its socket.
//!
//! Why: the live check ran `tm stop` with `TRUSTY_SANDBOX=1` and
//! `TRUSTY_MPM_SOCKET` naming the sandbox's live socket, and it refused with
//! `tm-daemon-refused://see-stderr`: dispatch handed `stop` the refused
//! sentinel instead of resolving the socket.
//! What: spawns the real `tm` binary. Every environment value is set on the
//! child only, so this module touches no process-global state. Each "daemon"
//! is a `sleep` child this test spawns, listening on a socket in a tempdir, so
//! no assertion can reach a real daemon.
//! Test: `sandbox_stop_stops_only_the_stand_in_on_its_pinned_socket`,
//! `sandbox_stop_with_nothing_on_the_pinned_socket_stops_nothing`.

use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::process::{CommandExt as _, ExitStatusExt as _};
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};

/// Kills and reaps its child on drop, so a failing assertion leaves no
/// process behind.
struct KillOnDrop(Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Spawn `sleep 30` holding a listening unix socket at `socket`.
///
/// What: the child calls only `socket`, `bind` and `listen` in `pre_exec`, so
/// the kernel names the child as the listener; the fd has no `CLOEXEC`, so
/// `sleep` keeps it. Same stand-in as the bin's `daemon_stop_tests.rs`, which
/// this integration target cannot reach.
fn listening_stand_in(socket: &Path) -> Child {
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
    let mut cmd = Command::new("sleep");
    cmd.arg("30")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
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

/// Run `tm stop` with the live check's sandbox env, pinned to `socket`.
fn sandbox_tm_stop(root: &Path, socket: &Path) -> Output {
    let home = root.join("home");
    std::fs::create_dir_all(&home).expect("home");
    let mut cmd = crate::common::tm_command_in(&home);
    cmd.arg("stop")
        .current_dir(root)
        .env("TRUSTY_SANDBOX", "1")
        .env("TRUSTY_DATA_DIR_OVERRIDE", root.join("data"))
        .env("TRUSTY_MPM_SOCKET", socket)
        .stdin(Stdio::null());
    cmd.output().expect("run tm stop")
}

/// Live-check step 2: the stand-in on the pinned socket is stopped on SIGTERM,
/// `tm stop` exits 0, and the stand-in on the other socket keeps running.
///
/// Test: this is the test.
#[test]
fn sandbox_stop_stops_only_the_stand_in_on_its_pinned_socket() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let sock_a = tmp.path().join("a.sock");
    let sock_b = tmp.path().join("b.sock");
    let mut a = listening_stand_in(&sock_a);
    let pid_a = a.id();
    let mut b = KillOnDrop(listening_stand_in(&sock_b));
    // Reaped on a thread so `tm`'s liveness poll does not see a zombie.
    let reaper = std::thread::spawn(move || a.wait());

    let out = sandbox_tm_stop(tmp.path(), &sock_a);
    if !out.status.success() {
        // Our own unreaped child, by pid: never leave it running.
        // SAFETY: `kill` on a pid this test spawned and has not reaped.
        unsafe { libc::kill(pid_a as libc::pid_t, libc::SIGKILL) };
    }
    let exit_a = reaper.join().expect("join reaper").expect("wait A");
    let (stdout, stderr) = (
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    assert!(
        out.status.success(),
        "tm stop must stop the pinned socket's daemon; stdout: {stdout} stderr: {stderr}"
    );
    assert_eq!(exit_a.signal(), Some(libc::SIGTERM), "A ends on SIGTERM");
    assert!(
        stdout.contains(&format!("pid {pid_a}")),
        "the stop names A's pid: {stdout}"
    );
    assert!(
        b.0.try_wait().expect("poll B").is_none(),
        "the stand-in on the other socket must still be running"
    );
}

/// AC2 through the binary: a pinned socket with nothing listening stops
/// nothing, exits non-zero, and names the socket.
///
/// Test: this is the test.
#[test]
fn sandbox_stop_with_nothing_on_the_pinned_socket_stops_nothing() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let missing = tmp.path().join("missing.sock");
    let mut bystander = KillOnDrop(listening_stand_in(&tmp.path().join("other.sock")));

    let out = sandbox_tm_stop(tmp.path(), &missing);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success(),
        "nothing to stop is an error: {stderr}"
    );
    assert!(
        stderr.contains(&missing.display().to_string()),
        "the error names the socket it tried: {stderr}"
    );
    assert!(stderr.contains("nothing was stopped"), "{stderr}");
    assert!(
        bystander.0.try_wait().expect("poll bystander").is_none(),
        "a refused stop signals no process"
    );
}
