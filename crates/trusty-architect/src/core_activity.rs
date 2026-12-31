//! The core activity signal: one byte per scheduler tick to the Studio's
//! activity collector.
//!
//! Why: the Studio's core activity collector shows which processes keep which
//! logical CPUs busy, and it hears nothing from trusty-architect. The
//! scheduler is the one long-lived Architect process that does work on a
//! steady beat, so it reports; the MCP server does not (the collector caps its
//! peers, and one MCP server runs per session).
//! What: the wire contract, all of it.
//! - Discovery: the file `~/.local/share/bridge-console/observer.socket-path`
//!   ([`DISCOVERY_FILE`] under the home directory) holds the socket path. The
//!   path is accepted only when it is absolute and its file name is
//!   `placement` ([`SOCKET_NAME`]); surrounding whitespace is trimmed.
//! - Connection: one long-lived Unix stream socket per process, made
//!   non-blocking and close-on-exec before `connect`. A connect that does not
//!   complete at once (`EINPROGRESS`, `EAGAIN` on a full backlog) is a failed
//!   connect: the socket closes and no half-open connection is held.
//! - Sample: one byte per unit of work, the index of the logical CPU the
//!   calling thread runs on now ([`cpu_index`]). No handshake, framing, reply
//!   or heartbeat; the collector takes the sender's PID from the socket.
//! - Collector limits: it drops a peer that sends a byte at or above its CPU
//!   count, or more than about 32 KiB in a 5 s window. One byte per 5 s tick
//!   stays far below that.
//! - Failures: a write that would block drops that sample. Any other write
//!   error drops the connection, and the next sample reconnects. An absent
//!   or rejected discovery file, or a failed connect, skips the sample and
//!   arms a [`RETRY_AFTER`] (5 s) wait in which no sample probes or connects,
//!   so an absent file costs one read attempt per 5 s and nothing else.
//! - A sample never fails, never sleeps and never returns an error to the
//!   caller. A CPU index that cannot be read, is negative or is above 255
//!   sends nothing.
//!
//! The clock ([`Clock`](crate::Clock)), the discovery-file read ([`Probe`]) and the CPU
//! index source are injected through [`CoreActivity::with_seams`], so a test
//! counts probes under a fake clock and reaches no real collector.
//! Test: `a_sample_sends_one_byte_below_the_cpu_count`,
//! `an_absent_file_is_probed_once_per_five_seconds_and_never_connects`,
//! `a_dead_socket_is_skipped_then_retried_after_five_seconds`,
//! `a_dropped_listener_is_reconnected_by_a_later_sample`,
//! `a_relative_path_or_a_wrong_name_is_rejected`,
//! `a_full_backlog_is_skipped_without_waiting`,
//! `cpu_values_outside_a_byte_send_nothing`.

use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::time::Duration;

/// The discovery file, relative to the home directory.
pub const DISCOVERY_FILE: &str = ".local/share/bridge-console/observer.socket-path";
/// The only socket file name the discovery file may name.
pub const SOCKET_NAME: &str = "placement";
/// After a skip, no probe or connect happens for this long.
#[cfg(unix)]
pub const RETRY_AFTER: Duration = Duration::from_secs(5);

/// The discovery file under `home`.
pub fn discovery_path(home: &Path) -> PathBuf {
    home.join(DISCOVERY_FILE)
}

/// The socket path in the discovery file's `text`: `None` unless it is
/// absolute and named [`SOCKET_NAME`].
pub fn socket_from(text: &str) -> Option<PathBuf> {
    let path = Path::new(text.trim());
    let named = path.file_name().is_some_and(|n| n == SOCKET_NAME);
    (path.is_absolute() && named).then(|| path.to_path_buf())
}

/// The logical CPU the calling thread runs on now, as one wire byte.
///
/// What: `pthread_cpu_number_np` on macOS, `sched_getcpu` on Linux, `None`
/// on any other OS, on an error, and on a value outside `0..=255`.
pub fn cpu_index() -> Option<u8> {
    raw_cpu().and_then(to_index)
}

/// A raw CPU number as a wire byte; `None` when negative or above 255.
fn to_index(raw: i64) -> Option<u8> {
    u8::try_from(raw).ok()
}

#[cfg(target_os = "macos")]
fn raw_cpu() -> Option<i64> {
    let mut n: libc::size_t = 0;
    // SAFETY: the out-pointer is a live, aligned local for the whole call.
    let rc = unsafe { libc::pthread_cpu_number_np(&mut n) };
    if rc == 0 { i64::try_from(n).ok() } else { None }
}

#[cfg(target_os = "linux")]
fn raw_cpu() -> Option<i64> {
    // SAFETY: no arguments; returns -1 on error, which `to_index` rejects.
    let n = unsafe { libc::sched_getcpu() };
    Some(i64::from(n))
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn raw_cpu() -> Option<i64> {
    None
}

/// Reads the discovery file: the seam a test counts.
pub trait Probe {
    /// The file's text; `None` when it is absent or unreadable.
    fn read(&self, path: &Path) -> Option<String>;
}

/// The real probe: one `read_to_string` (an absent file fails at `open`).
#[derive(Debug, Clone, Copy, Default)]
pub struct FsProbe;

impl Probe for FsProbe {
    fn read(&self, path: &Path) -> Option<String> {
        std::fs::read_to_string(path).ok()
    }
}

/// What one [`CoreActivity::sample`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sample {
    /// The byte was written.
    Sent,
    /// No CPU index could be read; nothing was touched.
    NoCpu,
    /// Inside the retry wait; no probe and no connect.
    Waiting,
    /// The discovery file was absent or rejected, or the connect failed; the
    /// retry wait is armed.
    Unavailable,
    /// The write would block; that sample is dropped, the connection kept.
    Dropped,
    /// The write failed; the connection is dropped and the next sample
    /// reconnects.
    Lost,
}

#[cfg(unix)]
pub use sender::CoreActivity;

#[cfg(unix)]
mod sender {
    use std::io::{ErrorKind, Write};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::net::UnixStream;
    use std::path::{Path, PathBuf};

    use super::{FsProbe, Probe, RETRY_AFTER, Sample, cpu_index, socket_from};
    use crate::clock::Clock;

    /// The per-process sender; see the module doc for the contract.
    pub struct CoreActivity<'a> {
        discovery: PathBuf,
        clock: &'a dyn Clock,
        probe: &'a dyn Probe,
        cpu: fn() -> Option<u8>,
        stream: Option<UnixStream>,
        // Unix seconds before which no probe or connect happens.
        retry_at: f64,
    }

    impl std::fmt::Debug for CoreActivity<'_> {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("CoreActivity")
                .field("discovery", &self.discovery)
                .field("connected", &self.stream.is_some())
                .field("retry_at", &self.retry_at)
                .finish_non_exhaustive()
        }
    }

    impl<'a> CoreActivity<'a> {
        /// A sender reading `discovery` with the real probe and CPU index.
        pub fn new(discovery: PathBuf, clock: &'a dyn Clock) -> Self {
            Self::with_seams(discovery, clock, &FsProbe, cpu_index)
        }

        /// A sender with every seam given (tests count probes, fix the CPU).
        pub fn with_seams(
            discovery: PathBuf,
            clock: &'a dyn Clock,
            probe: &'a dyn Probe,
            cpu: fn() -> Option<u8>,
        ) -> Self {
            Self {
                discovery,
                clock,
                probe,
                cpu,
                stream: None,
                retry_at: f64::NEG_INFINITY,
            }
        }

        /// True while a connection is held.
        pub fn is_connected(&self) -> bool {
            self.stream.is_some()
        }

        /// Sends one sample, or skips it; never blocks, sleeps or fails.
        pub fn sample(&mut self) -> Sample {
            let Some(cpu) = (self.cpu)() else {
                return Sample::NoCpu;
            };
            let mut stream = match self.stream.take() {
                Some(s) => s,
                None => {
                    let now = self.clock.now_unix();
                    if now < self.retry_at {
                        return Sample::Waiting;
                    }
                    match self.connect() {
                        Some(s) => s,
                        None => {
                            self.retry_at = now + RETRY_AFTER.as_secs_f64();
                            return Sample::Unavailable;
                        }
                    }
                }
            };
            match stream.write(&[cpu]) {
                Ok(1) => {
                    self.stream = Some(stream);
                    Sample::Sent
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    self.stream = Some(stream);
                    Sample::Dropped
                }
                // A zero-byte write or any other error: the stream drops here.
                Ok(_) | Err(_) => Sample::Lost,
            }
        }

        fn connect(&self) -> Option<UnixStream> {
            let path = socket_from(&self.probe.read(&self.discovery)?)?;
            open(&path)
        }
    }

    /// Connects to `path` without ever waiting; `None` on any failure.
    ///
    /// What: the socket is non-blocking before `connect`, so a full backlog
    /// fails at once instead of hanging the tick (#14894). Every error path
    /// drops the [`OwnedFd`], which closes it.
    pub(super) fn open(path: &Path) -> Option<UnixStream> {
        let (addr, len) = unix_addr(path)?;
        let fd = nonblocking_socket()?;
        // SAFETY: `addr` is a live `sockaddr_un` and `len` does not exceed its
        // size; `fd` is an open socket this function owns.
        let rc = unsafe {
            libc::connect(
                fd.as_raw_fd(),
                std::ptr::from_ref(&addr).cast::<libc::sockaddr>(),
                len,
            )
        };
        // Any non-zero result, `EINPROGRESS` and `EAGAIN` included, drops `fd`.
        (rc == 0).then(|| UnixStream::from(fd))
    }

    /// `path` as a `sockaddr_un` and its length; `None` when it does not fit.
    fn unix_addr(path: &Path) -> Option<(libc::sockaddr_un, libc::socklen_t)> {
        let bytes = path.as_os_str().as_bytes();
        // SAFETY: `sockaddr_un` is plain C data, for which all zero bytes are
        // a valid value.
        let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
        // Room is kept for the trailing NUL the zeroed tail supplies.
        if bytes.is_empty() || bytes.contains(&0) || bytes.len() >= addr.sun_path.len() {
            return None;
        }
        addr.sun_family = libc::sa_family_t::try_from(libc::AF_UNIX).ok()?;
        for (dst, src) in addr.sun_path.iter_mut().zip(bytes) {
            *dst = libc::c_char::from_ne_bytes([*src]);
        }
        let len = std::mem::offset_of!(libc::sockaddr_un, sun_path) + bytes.len() + 1;
        Some((addr, libc::socklen_t::try_from(len).ok()?))
    }

    /// A new `AF_UNIX` stream socket, non-blocking and close-on-exec.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn nonblocking_socket() -> Option<OwnedFd> {
        let kind = libc::SOCK_STREAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC;
        // SAFETY: no pointer arguments; the result is checked before use.
        let raw = unsafe { libc::socket(libc::AF_UNIX, kind, 0) };
        owned(raw)
    }

    /// A new `AF_UNIX` stream socket, non-blocking and close-on-exec.
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    fn nonblocking_socket() -> Option<OwnedFd> {
        // SAFETY: no pointer arguments; the result is checked before use.
        let raw = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
        let fd = owned(raw)?;
        add_flag(&fd, libc::F_GETFL, libc::F_SETFL, libc::O_NONBLOCK)?;
        add_flag(&fd, libc::F_GETFD, libc::F_SETFD, libc::FD_CLOEXEC)?;
        Some(fd)
    }

    /// Takes ownership of a fresh descriptor; `None` for a failed `socket`.
    fn owned(raw: libc::c_int) -> Option<OwnedFd> {
        if raw < 0 {
            return None;
        }
        // SAFETY: `raw` was just returned by `socket` and nothing else holds
        // it, so the `OwnedFd` is its only owner and closes it on drop.
        Some(unsafe { OwnedFd::from_raw_fd(raw) })
    }

    /// ORs `flag` into the descriptor flags `get` reads and `set` writes.
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    fn add_flag(fd: &OwnedFd, get: libc::c_int, set: libc::c_int, flag: libc::c_int) -> Option<()> {
        // SAFETY: `fd` is open for the borrow; this `fcntl` command takes no
        // third argument.
        let old = unsafe { libc::fcntl(fd.as_raw_fd(), get) };
        if old < 0 {
            return None;
        }
        // SAFETY: as above; this `fcntl` command takes one `int` argument.
        let rc = unsafe { libc::fcntl(fd.as_raw_fd(), set, old | flag) };
        (rc != -1).then_some(())
    }
}

#[cfg(all(test, unix))]
#[path = "core_activity_tests.rs"]
mod tests;
