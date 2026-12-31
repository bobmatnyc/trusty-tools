//! Tests for the core activity sender, against a fake collector: a
//! `UnixListener` in a short temp directory under `/tmp`.

use std::cell::Cell;
use std::io::{self, ErrorKind, Read};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::*;
use crate::clock::{Clock, FakeClock};

/// The real file read, counted.
#[derive(Default)]
struct CountingProbe {
    calls: Cell<usize>,
}

impl Probe for CountingProbe {
    fn read(&self, path: &Path) -> Option<String> {
        self.calls.set(self.calls.get() + 1);
        FsProbe.read(path)
    }
}

fn cpu_seven() -> Option<u8> {
    Some(7)
}

fn no_cpu() -> Option<u8> {
    None
}

/// A temp directory with the discovery file's and the socket's paths.
struct Site {
    dir: tempfile::TempDir,
    discovery: PathBuf,
    socket: PathBuf,
}

fn site() -> io::Result<Site> {
    // A short path: `sun_path` holds about 100 bytes.
    let dir = tempfile::Builder::new().prefix("ca").tempdir_in("/tmp")?;
    let discovery = dir.path().join("observer.socket-path");
    let socket = dir.path().join(SOCKET_NAME);
    Ok(Site {
        dir,
        discovery,
        socket,
    })
}

/// Writes the discovery file naming `socket`.
fn publish(discovery: &Path, socket: &Path) -> io::Result<()> {
    std::fs::write(discovery, format!("{}\n", socket.display()))
}

/// Accepts the queued connection and returns every byte already sent on it.
fn accept_bytes(listener: &UnixListener) -> io::Result<Vec<u8>> {
    listener.set_nonblocking(true)?;
    let (mut conn, _) = listener.accept()?;
    conn.set_nonblocking(true)?;
    let mut got = Vec::new();
    let mut buf = [0u8; 64];
    loop {
        match conn.read(&mut buf) {
            Ok(0) => return Ok(got),
            Ok(n) => got.extend_from_slice(&buf[..n]),
            Err(e) if e.kind() == ErrorKind::WouldBlock => return Ok(got),
            Err(e) => return Err(e),
        }
    }
}

/// True when nothing is queued on `listener`.
fn no_connection(listener: &UnixListener) -> io::Result<bool> {
    listener.set_nonblocking(true)?;
    match listener.accept() {
        Ok(_) => Ok(false),
        Err(e) if e.kind() == ErrorKind::WouldBlock => Ok(true),
        Err(e) => Err(e),
    }
}

#[test]
fn a_sample_sends_one_byte_below_the_cpu_count() -> io::Result<()> {
    let s = site()?;
    let listener = UnixListener::bind(&s.socket)?;
    publish(&s.discovery, &s.socket)?;
    let clock = FakeClock::new(1_000.0);
    let mut sender = CoreActivity::new(s.discovery.clone(), &clock);
    assert_eq!(sender.sample(), Sample::Sent);
    let got = accept_bytes(&listener)?;
    assert_eq!(got.len(), 1, "{got:?}");
    // SAFETY: sysconf reads a constant; it has no pointer arguments.
    let cpus = unsafe { libc::sysconf(libc::_SC_NPROCESSORS_CONF) };
    assert!(cpus > 0, "sysconf: {cpus}");
    assert!(
        libc::c_long::from(got[0]) < cpus,
        "cpu {} of {cpus}",
        got[0]
    );
    assert!(sender.is_connected());
    Ok(())
}

#[test]
fn an_absent_file_is_probed_once_per_five_seconds_and_never_connects() -> io::Result<()> {
    let s = site()?;
    // A live collector the absent file would have named.
    let listener = UnixListener::bind(&s.socket)?;
    let clock = FakeClock::new(1_000.0);
    let probe = CountingProbe::default();
    let mut sender = CoreActivity::with_seams(s.discovery.clone(), &clock, &probe, cpu_seven);
    let mut seen = Vec::new();
    for _ in 0..5 {
        seen.push(sender.sample());
        seen.push(sender.sample());
        clock.sleep(Duration::from_secs(1));
    }
    let mut want = vec![Sample::Unavailable];
    want.extend([Sample::Waiting; 9]);
    assert_eq!(seen, want);
    assert_eq!(probe.calls.get(), 1, "ten samples inside 5 s");
    // 5 s after the first probe: one more, then quiet again.
    assert_eq!(sender.sample(), Sample::Unavailable);
    assert_eq!(sender.sample(), Sample::Waiting);
    assert_eq!(probe.calls.get(), 2);
    assert!(!sender.is_connected());
    assert!(no_connection(&listener)?);
    Ok(())
}

#[test]
fn a_dead_socket_is_skipped_then_retried_after_five_seconds() -> io::Result<()> {
    let s = site()?;
    publish(&s.discovery, &s.socket)?;
    // A socket file nobody listens on.
    drop(UnixListener::bind(&s.socket)?);
    let clock = FakeClock::new(1_000.0);
    let probe = CountingProbe::default();
    let mut sender = CoreActivity::with_seams(s.discovery.clone(), &clock, &probe, cpu_seven);
    assert_eq!(sender.sample(), Sample::Unavailable);
    // The collector comes back, but the wait still holds.
    std::fs::remove_file(&s.socket)?;
    let listener = UnixListener::bind(&s.socket)?;
    clock.sleep(Duration::from_secs(4));
    assert_eq!(sender.sample(), Sample::Waiting);
    assert_eq!(probe.calls.get(), 1);
    assert!(no_connection(&listener)?);
    clock.sleep(Duration::from_secs(1));
    assert_eq!(sender.sample(), Sample::Sent);
    assert_eq!(probe.calls.get(), 2);
    assert_eq!(accept_bytes(&listener)?, [7u8]);
    Ok(())
}

#[test]
fn a_dropped_listener_is_reconnected_by_a_later_sample() -> io::Result<()> {
    let s = site()?;
    publish(&s.discovery, &s.socket)?;
    let first = UnixListener::bind(&s.socket)?;
    let clock = FakeClock::new(1_000.0);
    let probe = CountingProbe::default();
    let mut sender = CoreActivity::with_seams(s.discovery.clone(), &clock, &probe, cpu_seven);
    assert_eq!(sender.sample(), Sample::Sent);
    // `accept_bytes` drops the accepted end; then the listener goes too.
    assert_eq!(accept_bytes(&first)?, [7u8]);
    drop(first);
    std::fs::remove_file(&s.socket)?;
    assert_eq!(sender.sample(), Sample::Lost);
    assert!(!sender.is_connected());
    // No retry wait after a lost write: the next sample reconnects at once.
    let second = UnixListener::bind(&s.socket)?;
    assert_eq!(sender.sample(), Sample::Sent);
    assert_eq!(probe.calls.get(), 2);
    assert_eq!(accept_bytes(&second)?, [7u8]);
    Ok(())
}

#[test]
fn a_full_backlog_is_skipped_without_waiting() -> io::Result<()> {
    let s = site()?;
    publish(&s.discovery, &s.socket)?;
    let listener = UnixListener::bind(&s.socket)?;
    // A backlog of 0 queues at most a connection or two (Linux and macOS).
    // SAFETY: `listener` is a bound, listening socket, open for the call.
    let rc = unsafe { libc::listen(listener.as_raw_fd(), 0) };
    assert_eq!(rc, 0, "listen: {}", io::Error::last_os_error());
    // Fill the queue. A blocking connect would hang here on Linux.
    let mut held = Vec::new();
    while let Some(stream) = super::sender::open(&s.socket) {
        held.push(stream);
        assert!(held.len() < 64, "the backlog never filled");
    }
    let clock = FakeClock::new(1_000.0);
    let probe = CountingProbe::default();
    let mut sender = CoreActivity::with_seams(s.discovery.clone(), &clock, &probe, cpu_seven);
    let started = std::time::Instant::now();
    assert_eq!(sender.sample(), Sample::Unavailable);
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "{:?}",
        started.elapsed()
    );
    assert!(!sender.is_connected());
    // A failed connect arms the same 5 s wait as an absent file.
    assert_eq!(sender.sample(), Sample::Waiting);
    assert_eq!(probe.calls.get(), 1);
    drop(held);
    Ok(())
}

#[test]
fn a_relative_path_or_a_wrong_name_is_rejected() -> io::Result<()> {
    assert_eq!(
        socket_from("/tmp/x/placement\n"),
        Some(PathBuf::from("/tmp/x/placement"))
    );
    for bad in [
        "tmp/x/placement",
        "placement",
        "/tmp/x/placement.sock",
        "/tmp/x/observer.sock",
        "",
    ] {
        assert_eq!(socket_from(bad), None, "{bad:?}");
    }
    // A live listener under a wrong name is never reached.
    let s = site()?;
    let wrong = s.dir.path().join("observer.sock");
    let listener = UnixListener::bind(&wrong)?;
    publish(&s.discovery, &wrong)?;
    let clock = FakeClock::new(1_000.0);
    let mut sender = CoreActivity::with_seams(s.discovery.clone(), &clock, &FsProbe, cpu_seven);
    assert_eq!(sender.sample(), Sample::Unavailable);
    // Nor under a relative path naming the right file.
    std::fs::write(&s.discovery, SOCKET_NAME)?;
    let right = UnixListener::bind(&s.socket)?;
    clock.sleep(Duration::from_secs(5));
    assert_eq!(sender.sample(), Sample::Unavailable);
    assert!(no_connection(&listener)?);
    assert!(no_connection(&right)?);
    Ok(())
}

#[test]
fn cpu_values_outside_a_byte_send_nothing() {
    assert_eq!(to_index(-1), None);
    assert_eq!(to_index(256), None);
    assert_eq!(to_index(0), Some(0));
    assert_eq!(to_index(255), Some(255));
    // No CPU index: not even the discovery file is read.
    let clock = FakeClock::new(1_000.0);
    let probe = CountingProbe::default();
    let mut sender =
        CoreActivity::with_seams(PathBuf::from("/nonexistent"), &clock, &probe, no_cpu);
    assert_eq!(sender.sample(), Sample::NoCpu);
    assert_eq!(probe.calls.get(), 0);
}
