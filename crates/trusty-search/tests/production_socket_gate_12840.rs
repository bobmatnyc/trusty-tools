//! Two daemons, two sockets, one production data dir: the production socket
//! wins in either boot order (#12840).
//!
//! Why: the lock follows the data dir, not the socket. A console-started
//! `start --foreground` on a private socket held the production lock at boot,
//! and launchd's `com.trusty.search` exited 1. The documented outcome is one
//! daemon: a start on the production data dir and any other socket is refused
//! before it takes the lock, naming the holder's pid and socket.
//! What: real `start --foreground` processes on a scratch data dir that the
//! `TRUSTY_SEARCH_TEST_PRODUCTION_DATA_DIR` seam marks as production (the real
//! one is never touched). The "production" start binds the data dir's own
//! socket; the "console" start names another one with `--socket`.
//! Test: `cargo test -p trusty-search --test production_socket_gate_12840`.

#[path = "support/test_daemon.rs"]
mod test_daemon;

use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Child, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use fs4::FileExt;
use trusty_search::service::daemon_client::DaemonClient;

const BOOT: Duration = Duration::from_secs(90);
const POLL: Duration = Duration::from_millis(100);
const SEAM: &str = "TRUSTY_SEARCH_TEST_PRODUCTION_DATA_DIR";

/// Kills and reaps its child on drop, so no daemon outlives a failed assert.
struct Owned(Child);

impl Drop for Owned {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// `start --foreground` on the seamed production `data_dir`; `socket` adds
/// `--socket`. Stderr goes to `<data_dir>/<log>`.
fn spawn_start(data_dir: &Path, socket: Option<&Path>, log: &str) -> Owned {
    let home = data_dir.join("home");
    std::fs::create_dir_all(&home).expect("create fake HOME");
    let log = File::create(data_dir.join(log)).expect("create log");
    let mut cmd = test_daemon::command();
    cmd.args(["start", "--foreground", "--no-auto-discover"]);
    if let Some(path) = socket {
        cmd.arg("--socket").arg(path);
    }
    cmd.env("TRUSTY_DATA_DIR", data_dir)
        .env("TRUSTY_DATA_DIR_OVERRIDE", data_dir)
        .env(SEAM, data_dir)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &home)
        .env("TRUSTY_EMBEDDER", "stdio")
        .env("TRUSTY_SKIP_RAM_CHECK", "1")
        .env("RUST_LOG", "warn")
        .env_remove("TRUSTY_SEARCH_SOCKET")
        .env_remove("TRUSTY_SEARCH_TEST_ASSUME_LAUNCHD_SUPERVISED")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log);
    Owned(cmd.spawn().expect("spawn trusty-search start --foreground"))
}

fn production_socket(data_dir: &Path) -> PathBuf {
    data_dir.join("trusty-search.sock")
}

async fn wait_up(socket: &Path) {
    let deadline = Instant::now() + BOOT;
    while !DaemonClient::at(socket).is_up().await {
        assert!(
            Instant::now() < deadline,
            "no daemon answered within {BOOT:?}"
        );
        tokio::time::sleep(POLL).await;
    }
}

/// Wait for `child` to exit, killing it at the bound (`None`).
fn wait_exit(child: &mut Child, bound: Duration) -> Option<ExitStatus> {
    let deadline = Instant::now() + bound;
    loop {
        if let Some(st) = child.try_wait().expect("poll child") {
            return Some(st);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(POLL);
    }
}

fn read(path: &Path) -> Option<Vec<u8>> {
    std::fs::read(path).ok()
}

fn locked_pid(data_dir: &Path) -> Option<u32> {
    let raw = std::fs::read_to_string(data_dir.join("daemon.lock")).ok()?;
    raw.trim().parse().ok()
}

/// True when some process holds the flock on `<data_dir>/daemon.lock`.
fn lock_held(data_dir: &Path) -> bool {
    let Ok(file) = File::options()
        .read(true)
        .write(true)
        .open(data_dir.join("daemon.lock"))
    else {
        return false;
    };
    match file.try_lock_exclusive() {
        Ok(()) => {
            let _ = FileExt::unlock(&file);
            false
        }
        Err(_) => true,
    }
}

/// Why: issue criterion 2, order (a) — the production daemon is up first.
/// What: a console start on another socket exits 1 and names the holder's pid
/// and recorded socket; the holder keeps answering `search.health`. The
/// refused start leaves `daemon.lock`, `daemon.env` and `daemon.socket`
/// byte-identical and creates neither its socket nor the socket's directory.
/// Test: itself.
#[tokio::test(flavor = "multi_thread")]
async fn production_first_then_a_non_production_start_is_refused_naming_pid_and_socket() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path();
    let console = tempfile::tempdir().expect("console tempdir");
    let console_socket = console.path().join("c").join("trusty-search.sock");

    let mut holder = spawn_start(dir, None, "holder.log");
    wait_up(&production_socket(dir)).await;
    std::fs::write(dir.join("daemon.env"), "TRUSTY_MEMORY_LIMIT_MB=2048\n").expect("daemon.env");
    let before = [
        read(&dir.join("daemon.lock")),
        read(&dir.join("daemon.env")),
        read(&dir.join("daemon.socket")),
    ];
    let record = String::from_utf8(before[2].clone().unwrap_or_default()).expect("utf-8 record");
    let recorded_socket = record.lines().nth(1).unwrap_or_default().to_string();

    let mut second = spawn_start(dir, Some(&console_socket), "console.log");
    let end = wait_exit(&mut second.0, Duration::from_secs(20));
    let log = std::fs::read_to_string(dir.join("console.log")).unwrap_or_default();
    let holder_up = DaemonClient::at(production_socket(dir)).is_up().await;
    let after = [
        read(&dir.join("daemon.lock")),
        read(&dir.join("daemon.env")),
        read(&dir.join("daemon.socket")),
    ];
    let holder_pid = holder.0.id();
    let _ = holder.0.kill();

    assert_eq!(end.and_then(|s| s.code()), Some(1), "exit {end:?}: {log}");
    assert!(log.contains(&format!("pid {holder_pid}")), "{log}");
    assert!(
        !recorded_socket.is_empty() && log.contains(&format!("serves socket {recorded_socket}")),
        "record {record:?}: {log}"
    );
    assert!(holder_up, "the production daemon must keep answering");
    assert_eq!(before, after, "a refused start rewrote the holder's files");
    assert!(
        !console_socket.parent().expect("parent").exists(),
        "a refused start created its socket directory"
    );
}

/// Why: issue criterion 2, order (b) — the observed boot order, console first.
/// What: the console start exits 1, holds no lock and binds nothing; then the
/// production start takes the lock and answers `search.health`.
/// Test: itself.
#[tokio::test(flavor = "multi_thread")]
async fn non_production_first_is_refused_and_holds_nothing_then_production_serves() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path();
    let console = tempfile::tempdir().expect("console tempdir");
    let console_socket = console.path().join("c").join("trusty-search.sock");

    let mut first = spawn_start(dir, Some(&console_socket), "console.log");
    let end = wait_exit(&mut first.0, Duration::from_secs(20));
    let log = std::fs::read_to_string(dir.join("console.log")).unwrap_or_default();
    assert_eq!(end.and_then(|s| s.code()), Some(1), "exit {end:?}: {log}");
    assert!(log.contains("no daemon holds"), "{log}");
    assert!(!lock_held(dir), "a refused start holds the lock");
    assert!(!console_socket.exists(), "a refused start bound its socket");

    let production = spawn_start(dir, None, "production.log");
    wait_up(&production_socket(dir)).await;
    assert_eq!(locked_pid(dir), Some(production.0.id()));
}

/// Why: a lock held by an older binary carries no socket record, and a crashed
/// holder can leave a record naming its own pid. Neither may be reported as
/// the live holder's socket.
/// What: this test holds the flock with its own pid and plants a record for
/// another pid; the console start exits 1 naming this pid with an unknown
/// socket, and the planted files are unchanged.
/// Test: itself.
#[tokio::test(flavor = "multi_thread")]
async fn a_holder_without_a_matching_record_is_named_with_an_unknown_socket() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path();
    let lock = File::options()
        .create(true)
        .truncate(true)
        .write(true)
        .read(true)
        .open(dir.join("daemon.lock"))
        .expect("open lock");
    lock.try_lock_exclusive().expect("take the lock");
    std::fs::write(dir.join("daemon.lock"), std::process::id().to_string()).expect("pid");
    let stale = format!("{}\n/tmp/crashed.sock\n", std::process::id() + 1);
    std::fs::write(dir.join("daemon.socket"), &stale).expect("stale record");
    let console = tempfile::tempdir().expect("console tempdir");
    let console_socket = console.path().join("c").join("trusty-search.sock");

    let mut second = spawn_start(dir, Some(&console_socket), "console.log");
    let end = wait_exit(&mut second.0, Duration::from_secs(20));
    let log = std::fs::read_to_string(dir.join("console.log")).unwrap_or_default();
    let record_after = std::fs::read_to_string(dir.join("daemon.socket")).unwrap_or_default();
    drop(lock);

    assert_eq!(end.and_then(|s| s.code()), Some(1), "exit {end:?}: {log}");
    assert!(
        log.contains(&format!("pid {}", std::process::id())),
        "{log}"
    );
    assert!(log.contains("socket is unknown"), "{log}");
    assert!(!log.contains("/tmp/crashed.sock"), "{log}");
    assert_eq!(record_after, stale);
}

/// Why: the auto-start caller used to wait out its 60 s deadline on a socket
/// the daemon it spawned could never bind.
/// What: with the production daemon up, `trusty-search list` whose
/// `TRUSTY_SEARCH_SOCKET` names another socket fails in well under 60 s, and
/// its error names the holder's pid and socket.
/// Test: itself.
#[tokio::test(flavor = "multi_thread")]
async fn auto_start_on_a_non_production_socket_fails_fast_naming_the_holder() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path();
    let console = tempfile::tempdir().expect("console tempdir");
    let console_socket = console.path().join("c").join("trusty-search.sock");
    let holder = spawn_start(dir, None, "holder.log");
    wait_up(&production_socket(dir)).await;

    let home = dir.join("home");
    let mut cmd = test_daemon::command();
    cmd.arg("list")
        .env("TRUSTY_DATA_DIR", dir)
        .env("TRUSTY_DATA_DIR_OVERRIDE", dir)
        .env(SEAM, dir)
        .env("TRUSTY_SEARCH_SOCKET", &console_socket)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &home)
        .env("TRUSTY_EMBEDDER", "stdio")
        .env("TRUSTY_SKIP_RAM_CHECK", "1");
    let started = Instant::now();
    let out = test_daemon::run_bounded(&mut cmd, Duration::from_secs(45));
    let took = started.elapsed();
    let holder_pid = holder.0.id();
    drop(holder);

    assert_ne!(out.code, Some(0), "{}", out.combined);
    assert!(
        took < Duration::from_secs(20),
        "took {took:?}: {}",
        out.combined
    );
    assert!(
        out.combined.contains(&format!("pid {holder_pid}")),
        "{}",
        out.combined
    );
    assert!(out.combined.contains("serves socket"), "{}", out.combined);
    assert!(
        !console_socket.exists(),
        "a daemon bound the console socket"
    );
}
