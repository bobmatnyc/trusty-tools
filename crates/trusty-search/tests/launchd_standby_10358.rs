//! A launchd copy that loses the lock to a healthy daemon stands by (#10358).
//!
//! Why: at boot a client's auto-start and launchd start the same job. The loser
//! exited 1 and `KeepAlive` respawned it every 30 s (751 runs observed). It must
//! stay alive while the holder serves, take over when the holder goes, exit
//! cleanly on SIGTERM, and keep today's refusal when it is not supervised or the
//! holder does not answer.
//! What: real `start --foreground` processes on a scratch data dir. launchd
//! cannot be faked for a child, so `TRUSTY_SEARCH_TEST_ASSUME_LAUNCHD_SUPERVISED=1`
//! stands in for `launchd_supervision()`, and `TRUSTY_SEARCH_STANDBY_RETRY_MS`
//! shortens the 5 s retry gap.
//! Test: `cargo test -p trusty-search --test launchd_standby_10358`.

#[path = "support/test_daemon.rs"]
mod test_daemon;

use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Child, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use fs4::FileExt;
use tokio::net::UnixStream;
use tokio::sync::oneshot;
use trusty_search::service::daemon_client::DaemonClient;

const BOOT: Duration = Duration::from_secs(90);
const POLL: Duration = Duration::from_millis(100);

/// Spawn `start --foreground` on `data_dir`, stderr to `<data_dir>/<log>`.
fn spawn_start(data_dir: &Path, log: &str, supervised: bool) -> Child {
    spawn_start_on(data_dir, log, supervised, None)
}

/// [`spawn_start`], probing the holder at `socket` (`start --socket`) when set.
fn spawn_start_on(data_dir: &Path, log: &str, supervised: bool, socket: Option<&Path>) -> Child {
    let home = data_dir.join("home");
    std::fs::create_dir_all(&home).expect("create fake HOME");
    let log = File::create(data_dir.join(log)).expect("create log");
    let mut cmd = test_daemon::command();
    cmd.args(["start", "--foreground", "--no-auto-discover"])
        .env("TRUSTY_DATA_DIR", data_dir)
        .env("TRUSTY_DATA_DIR_OVERRIDE", data_dir)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &home)
        .env("TRUSTY_EMBEDDER", "stdio")
        .env("TRUSTY_SKIP_RAM_CHECK", "1")
        .env("TRUSTY_SEARCH_STANDBY_RETRY_MS", "200")
        .env("RUST_LOG", "info")
        .env_remove("TRUSTY_SEARCH_SOCKET")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log);
    if supervised {
        cmd.env("TRUSTY_SEARCH_TEST_ASSUME_LAUNCHD_SUPERVISED", "1");
    }
    if let Some(socket) = socket {
        cmd.arg("--socket").arg(socket);
    }
    cmd.spawn().expect("spawn trusty-search start --foreground")
}

fn client(data_dir: &Path) -> DaemonClient {
    DaemonClient::at(data_dir.join("trusty-search.sock"))
}

fn locked_pid(data_dir: &Path) -> Option<u32> {
    let raw = std::fs::read_to_string(data_dir.join("daemon.lock")).ok()?;
    raw.trim().parse().ok().filter(|pid| *pid > 1)
}

fn term(pid: u32) {
    // SAFETY: `kill` accepts any pid; a stale one returns ESRCH.
    unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
}

async fn wait_up(data_dir: &Path) {
    let deadline = Instant::now() + BOOT;
    while !client(data_dir).is_up().await {
        assert!(
            Instant::now() < deadline,
            "no daemon answered within {BOOT:?}"
        );
        tokio::time::sleep(POLL).await;
    }
}

/// Wait for `child` to exit, killing it at the bound.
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

fn log_of(data_dir: &Path, name: &str) -> String {
    std::fs::read_to_string(data_dir.join(name)).unwrap_or_default()
}

/// Wait until `child` logs that it is standing by.
///
/// Why (#12754): a fixed 1.5 s sleep sent SIGTERM before a loaded standby
/// reached its wait loop, so the test did not exercise SIGTERM while
/// standing by. #13062: the standby now also ends on a SIGTERM latched before
/// its first stop poll, so no extra wait follows the log line.
/// What: polls `<data_dir>/<log>` for "standing by" up to [`BOOT`], stopping
/// early if the child exits. `Err` carries the log, so the caller can reap
/// its processes before it fails.
fn wait_standing_by(data_dir: &Path, log: &str, child: &mut Child) -> Result<(), String> {
    wait_for_log(data_dir, log, child, "standing by")
}

/// Wait until `child` logs `needle`, up to [`BOOT`].
///
/// Why (#13062): a test that signals the standby must first know its stop
/// handlers exist; the "stop handlers armed" line says so.
/// What: polls `<data_dir>/<log>` for `needle`, stopping early if the child
/// exits. `Err` carries the log, so the caller can reap before it fails.
fn wait_for_log(data_dir: &Path, log: &str, child: &mut Child, needle: &str) -> Result<(), String> {
    let deadline = Instant::now() + BOOT;
    while !log_of(data_dir, log).contains(needle) {
        if let Some(st) = child.try_wait().expect("poll standby") {
            return Err(format!("standby exited {st:?}: {}", log_of(data_dir, log)));
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "no {needle:?} within {BOOT:?}: {}",
                log_of(data_dir, log)
            ));
        }
        std::thread::sleep(POLL);
    }
    Ok(())
}

/// Why: the core of #10358 - stand by, take over, stop cleanly.
/// What: a standby stays alive across many retry ticks behind a healthy holder,
/// serves after the holder is SIGTERMed, then exits 0 on its own SIGTERM.
/// Test: itself.
#[tokio::test(flavor = "multi_thread")]
async fn standby_outlives_ticks_takes_over_and_stops_on_sigterm() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path();
    let mut holder = spawn_start(dir, "holder.log", false);
    wait_up(dir).await;
    let mut standby = spawn_start(dir, "standby.log", true);

    tokio::time::sleep(Duration::from_millis(2500)).await;
    let early = standby.try_wait().expect("poll standby");
    let standby_log = log_of(dir, "standby.log");

    term(holder.id());
    let holder_status = wait_exit(&mut holder, Duration::from_secs(30));

    let deadline = Instant::now() + BOOT;
    let mut took_over = false;
    while Instant::now() < deadline && standby.try_wait().expect("poll").is_none() {
        if locked_pid(dir) == Some(standby.id()) && client(dir).is_up().await {
            took_over = true;
            break;
        }
        tokio::time::sleep(POLL).await;
    }
    term(standby.id());
    let end = wait_exit(&mut standby, Duration::from_secs(30));

    assert!(early.is_none(), "standby exited {early:?}: {standby_log}");
    assert!(
        standby_log.contains("standing by"),
        "no standby log: {standby_log}"
    );
    assert!(holder_status.is_some(), "holder ignored SIGTERM");
    assert!(
        took_over,
        "standby never took over: {}",
        log_of(dir, "standby.log")
    );
    assert_eq!(
        end.map(|s| s.success()),
        Some(true),
        "SIGTERM exit: {end:?}"
    );
}

/// Why: SIGTERM while waiting must not hang launchd's stop.
/// What: SIGTERM a standing-by copy; it exits 0 and the holder keeps serving.
/// Test: itself.
#[tokio::test(flavor = "multi_thread")]
async fn sigterm_while_standing_by_exits_zero_and_leaves_the_holder() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path();
    let mut holder = spawn_start(dir, "holder.log", false);
    wait_up(dir).await;
    let mut standby = spawn_start(dir, "standby.log", true);
    // #12754: SIGTERM only once the standby is in its wait loop.
    if let Err(why) = wait_standing_by(dir, "standby.log", &mut standby) {
        for child in [&mut standby, &mut holder] {
            let _ = child.kill();
            let _ = child.wait();
        }
        panic!("{why}");
    }
    term(standby.id());
    let end = wait_exit(&mut standby, Duration::from_secs(15));
    let holder_up = client(dir).is_up().await;
    let _ = holder.kill();
    let _ = holder.wait();
    assert_eq!(end.map(|s| s.success()), Some(true), "exit: {end:?}");
    assert!(holder_up, "the holder must keep serving");
}

/// Copy one client connection to the holder's real socket until both ends close.
async fn forward(mut client: UnixStream, upstream: PathBuf) {
    if let Ok(mut holder) = UnixStream::connect(&upstream).await {
        let _ = tokio::io::copy_bidirectional(&mut client, &mut holder).await;
    }
}

/// A socket proxy in front of the holder that holds its FIRST connection.
///
/// Why (#13062): the standby's first `search.health` probe runs after
/// `early_stop::arm` and before the loop first polls its stop future. Holding
/// that probe's answer keeps the standby inside that window for as long as the
/// test needs, with no sleep.
/// What: binds `listen` (hardened, so the standby's client accepts it). The
/// first connection waits until its request is readable, reports on the
/// returned receiver, then is forwarded to `upstream` once the returned sender
/// fires. Every later connection is forwarded at once.
fn gated_proxy(listen: &Path, upstream: PathBuf) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
    let listener = trusty_common::uds::bind_hardened(listen).expect("bind the gate socket");
    let (dialled_tx, dialled_rx) = oneshot::channel();
    let (release_tx, release_rx) = oneshot::channel::<()>();
    tokio::spawn(async move {
        let Ok((first, _)) = listener.accept().await else {
            return;
        };
        let _ = first.readable().await;
        let _ = dialled_tx.send(());
        let held = upstream.clone();
        tokio::spawn(async move {
            if release_rx.await.is_ok() {
                forward(first, held).await;
            }
        });
        while let Ok((next, _)) = listener.accept().await {
            tokio::spawn(forward(next, upstream.clone()));
        }
    });
    (dialled_rx, release_tx)
}

/// Why (#13062): a SIGTERM that lands after `early_stop::arm` but before the
/// standby loop first polls its stop future was latched only by `early_stop`,
/// so the standby never exited. Before the fix this test ends with
/// `exit: None` (killed at the 15 s bound).
/// What: a healthy holder sits behind [`gated_proxy`]; the supervised standby
/// probes it through `--socket`. While its first probe is held (inside the
/// window), the test waits for "stop handlers armed", sends SIGTERM and waits for the arm task's "received
/// SIGTERM" log line, so the signal is latched before the stop future exists.
/// Then the probe is answered. The standby must exit 0 and the holder keep
/// serving. No "standing by" log line and no sleep time the signal.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sigterm_before_the_first_stop_poll_ends_the_standby() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path();
    let mut holder = spawn_start(dir, "holder.log", false);
    wait_up(dir).await;
    let gate = dir.join("gate.sock");
    let (dialled, release) = gated_proxy(&gate, dir.join("trusty-search.sock"));
    let mut standby = spawn_start_on(dir, "standby.log", true, Some(&gate));

    if !matches!(tokio::time::timeout(BOOT, dialled).await, Ok(Ok(()))) {
        let log = log_of(dir, "standby.log");
        for child in [&mut standby, &mut holder] {
            let _ = child.kill();
            let _ = child.wait();
        }
        panic!("the standby never probed the holder within {BOOT:?}: {log}");
    }
    // #13062: SIGTERM only once `arm` has installed the handlers; before that
    // the default action kills the standby (wait status 15).
    if let Err(why) = wait_for_log(dir, "standby.log", &mut standby, "stop handlers armed") {
        for child in [&mut standby, &mut holder] {
            let _ = child.kill();
            let _ = child.wait();
        }
        panic!("{why}");
    }
    term(standby.id());
    // The probe times out at 2 s (`PROBE_TIMEOUT`), and a timed-out probe
    // refuses; release well before that even if the log line is late.
    let latch_deadline = Instant::now() + Duration::from_millis(1500);
    while !log_of(dir, "standby.log").contains("received SIGTERM")
        && Instant::now() < latch_deadline
    {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let latched = log_of(dir, "standby.log").contains("received SIGTERM");
    let _ = release.send(());

    let end = wait_exit(&mut standby, Duration::from_secs(15));
    let standby_log = log_of(dir, "standby.log");
    let holder_up = client(dir).is_up().await;
    let _ = holder.kill();
    let _ = holder.wait();
    assert_eq!(
        end.map(|s| s.success()),
        Some(true),
        "exit: {end:?} (latched while held: {latched}): {standby_log}"
    );
    assert!(holder_up, "the holder must keep serving");
}

/// Why: a manual `start --foreground` has no respawn loop to protect and wants
/// its error.
/// What: no supervision + healthy holder exits 1 at once.
/// Test: itself.
#[tokio::test(flavor = "multi_thread")]
async fn unsupervised_start_still_refuses_a_healthy_holder() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path();
    let mut holder = spawn_start(dir, "holder.log", false);
    wait_up(dir).await;
    let mut second = spawn_start(dir, "second.log", false);
    let end = wait_exit(&mut second, Duration::from_secs(15));
    let _ = holder.kill();
    let _ = holder.wait();
    assert_eq!(end.and_then(|s| s.code()), Some(1), "exit: {end:?}");
}

/// Why: a holder that does not answer may be wedged; standing by behind it
/// would hide that.
/// What: this test holds the lock with its own pid and serves nothing; a
/// supervised start refuses with exit 1.
/// Test: itself.
#[tokio::test(flavor = "multi_thread")]
async fn supervised_start_refuses_a_holder_that_does_not_answer() {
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
    let mut second = spawn_start(dir, "second.log", true);
    let end = wait_exit(&mut second, Duration::from_secs(15));
    drop(lock);
    assert_eq!(end.and_then(|s| s.code()), Some(1), "exit: {end:?}");
}

/// Why: a refused manual `start --foreground` used to reach `save_daemon_env`
/// and replace the live holder's `daemon.env` with the caller's memory-limit
/// variables, which the next launchd restart inherited.
/// What: with a healthy holder up and a `daemon.env` on disk, an unsupervised
/// start carrying `TRUSTY_MEMORY_LIMIT_MB` is refused and the file is
/// byte-identical afterwards.
/// Test: itself.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_start_leaves_the_holders_daemon_env_untouched() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path();
    let mut holder = spawn_start(dir, "holder.log", false);
    wait_up(dir).await;
    let env_file = dir.join("daemon.env");
    let original = "TRUSTY_MEMORY_LIMIT_MB=2048\n";
    std::fs::write(&env_file, original).expect("write daemon.env");

    let home = dir.join("home");
    let log = File::create(dir.join("second.log")).expect("log");
    let mut second = test_daemon::command()
        .args(["start", "--foreground", "--no-auto-discover"])
        .env("TRUSTY_DATA_DIR", dir)
        .env("TRUSTY_DATA_DIR_OVERRIDE", dir)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &home)
        .env("TRUSTY_EMBEDDER", "stdio")
        .env("TRUSTY_SKIP_RAM_CHECK", "1")
        .env("TRUSTY_MEMORY_LIMIT_MB", "999")
        .env_remove("TRUSTY_SEARCH_SOCKET")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log)
        .spawn()
        .expect("spawn the second start");
    let end = wait_exit(&mut second, Duration::from_secs(15));
    let after = std::fs::read_to_string(&env_file).expect("read daemon.env");
    let _ = holder.kill();
    let _ = holder.wait();
    assert_eq!(end.and_then(|s| s.code()), Some(1), "exit: {end:?}");
    assert_eq!(after, original, "a refused start rewrote daemon.env");
}

/// Why (#10358 follow-up): a supervised start must not stand by forever behind a
/// holder that predates the installed binary - the install would never take
/// effect. Exiting 1 once the bounded wait ends keeps the respawn rate to one
/// run per wait, not one per 30 s.
/// What: a healthy holder whose lock mtime is set far in the past (so the test
/// binary's mtime postdates its start) is stood by for the 1.5 s stale grace,
/// then the supervised start exits 1 and the log says the holder predates the
/// binary. The holder keeps serving.
/// Test: itself.
#[tokio::test(flavor = "multi_thread")]
async fn supervised_start_stops_waiting_behind_an_older_image_holder() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path();
    let mut holder = spawn_start(dir, "holder.log", false);
    wait_up(dir).await;
    let lock = File::options()
        .write(true)
        .open(dir.join("daemon.lock"))
        .expect("open lock");
    lock.set_modified(std::time::UNIX_EPOCH + Duration::from_secs(86_400))
        .expect("backdate the lock: the holder now looks older than the binary");
    drop(lock);

    let home = dir.join("home");
    let log = File::create(dir.join("stale.log")).expect("log");
    let mut cmd = test_daemon::command();
    cmd.args(["start", "--foreground", "--no-auto-discover"])
        .env("TRUSTY_DATA_DIR", dir)
        .env("TRUSTY_DATA_DIR_OVERRIDE", dir)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &home)
        .env("TRUSTY_EMBEDDER", "stdio")
        .env("TRUSTY_SKIP_RAM_CHECK", "1")
        .env("TRUSTY_SEARCH_STANDBY_RETRY_MS", "200")
        .env("TRUSTY_SEARCH_STANDBY_STALE_GRACE_MS", "1500")
        .env("TRUSTY_SEARCH_TEST_ASSUME_LAUNCHD_SUPERVISED", "1")
        .env("RUST_LOG", "info")
        .env_remove("TRUSTY_SEARCH_SOCKET")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log);
    let mut second = cmd.spawn().expect("spawn the supervised start");
    let end = wait_exit(&mut second, Duration::from_secs(20));
    let holder_up = client(dir).is_up().await;
    let stale_log = log_of(dir, "stale.log");
    let _ = holder.kill();
    let _ = holder.wait();
    assert_eq!(
        end.and_then(|s| s.code()),
        Some(1),
        "still standing by behind an older image: {stale_log}"
    );
    assert!(stale_log.contains("predates"), "{stale_log}");
    assert!(holder_up, "the holder must keep serving");
}
