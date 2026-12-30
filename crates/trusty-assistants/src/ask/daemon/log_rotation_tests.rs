//! Tests for [`super`]: the bound, the no-op cases and the error arms (#12745).
//!
//! Each test drives [`check_with`] on a descriptor it owns, never on fd 2, so a
//! `dup2` lands on the test's own file and the harness output is untouched.
//! Every file lives in a temp dir.

// `Write` and `AsRawFd` come in through the parent's imports.
use super::*;

const CAP: u64 = 4096;
const LOG_NAME: &str = "ask-daemon-e2e.log";

fn live(dir: &Path) -> PathBuf {
    dir.join(LOG_NAME)
}

fn open_append(path: &Path) -> std::fs::File {
    std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(path)
        .expect("open log")
}

fn len(path: &Path) -> u64 {
    std::fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

fn read(path: &Path) -> Vec<u8> {
    std::fs::read(path).unwrap_or_default()
}

/// Sorted file names in `dir`.
fn names_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .expect("read dir")
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// A log seeded past [`CAP`] at `path`.
fn seed_oversized(path: &Path) -> Vec<u8> {
    let seed = vec![b'o'; CAP as usize * 2];
    std::fs::write(path, &seed).expect("seed log");
    seed
}

/// Assert the live log and both generations are at most `bound` bytes.
fn assert_bounded(path: &Path, bound: u64, when: &str) {
    for p in [path.to_path_buf(), generation(path, 1), generation(path, 2)] {
        assert!(
            len(&p) <= bound,
            "{when}: {} is {} bytes, over the bound {bound}",
            p.display(),
            len(&p)
        );
    }
}

/// #12745 AC1: the launchd restart loop. Each start opens the log afresh, as
/// launchd does for `StandardErrorPath`, runs the start check and writes one
/// failed start's lines. Written far past the cap, every file stays within
/// the cap plus one start, and exactly two generations are kept.
///
/// Why: this is the reported defect; pre-fix every start appended and the
/// log grew without bound.
/// Test: this test.
#[test]
fn a_restart_loop_keeps_the_live_log_bounded_with_two_generations() {
    const ONE_START: &[u8] = &[b's'; 900];
    let dir = tempfile::tempdir().expect("tempdir");
    let path = live(dir.path());
    let mut rotations = 0;
    for start in 0..200 {
        let mut file = open_append(&path);
        if check(file.as_raw_fd(), &path, CAP).expect("check") == Outcome::Rotated {
            rotations += 1;
        }
        file.write_all(ONE_START).expect("write");
        assert_bounded(
            &path,
            CAP + ONE_START.len() as u64,
            &format!("start {start}"),
        );
    }
    assert!(rotations >= 10, "expected many rotations, saw {rotations}");
    assert_eq!(
        names_in(dir.path()),
        vec![
            LOG_NAME.to_owned(),
            format!("{LOG_NAME}.1"),
            format!("{LOG_NAME}.2")
        ],
        "exactly the live log, .1 and .2"
    );
}

/// #12745 AC1: a running daemon that keeps writing past the cap never grows
/// any file past the cap plus one check interval of writes.
/// Test: this test.
#[test]
fn writes_past_the_cap_keep_every_file_bounded() {
    const CHUNK: &[u8] = &[b'x'; 100];
    const CHUNKS_PER_CHECK: usize = 3;
    let overshoot = (CHUNK.len() * CHUNKS_PER_CHECK) as u64;
    let dir = tempfile::tempdir().expect("tempdir");
    let path = live(dir.path());
    let mut file = open_append(&path);
    let fd = file.as_raw_fd();
    let mut rotations = 0;
    for i in 1..=600 {
        file.write_all(CHUNK).expect("write");
        if i % CHUNKS_PER_CHECK == 0 && check(fd, &path, CAP).expect("check") == Outcome::Rotated {
            rotations += 1;
        }
        assert_bounded(&path, CAP + overshoot, &format!("chunk {i}"));
    }
    assert!(
        rotations >= 3,
        "expected several rotations, saw {rotations}"
    );
    file.write_all(b"tail").expect("write");
    assert!(
        read(&path).ends_with(b"tail"),
        "the writer still writes to the live log"
    );
}

/// #12745 issue AC1/AC2: lines written across a rotation all land in a file,
/// in order: `.1` holds the lines before it, the live log the lines after.
/// Test: this test.
#[test]
fn lines_written_across_a_rotation_all_land_in_a_file() {
    const SMALL_CAP: u64 = 300;
    let dir = tempfile::tempdir().expect("tempdir");
    let path = live(dir.path());
    let mut file = open_append(&path);
    let fd = file.as_raw_fd();
    let mut expected = Vec::new();
    let mut rotations = 0;
    for n in 0..60 {
        // Ten bytes a line, so one rotation at line 35 and none after.
        let line = format!("line {n:04}\n");
        file.write_all(line.as_bytes()).expect("write");
        expected.extend_from_slice(line.as_bytes());
        if n % 5 == 4 && check(fd, &path, SMALL_CAP).expect("check") == Outcome::Rotated {
            rotations += 1;
        }
    }
    assert_eq!(rotations, 1, "one rotation in the run");
    let mut landed = read(&generation(&path, 1));
    landed.extend(read(&path));
    assert_eq!(
        String::from_utf8_lossy(&landed),
        String::from_utf8_lossy(&expected),
        ".1 then the live log hold every line once, in order"
    );
}

/// #12745: a descriptor that is not one of the logs renames nothing and arms
/// no watcher: `/dev/null`, a socket, or a regular file elsewhere (a daemon
/// run by hand with stderr redirected).
/// Test: this test.
#[test]
fn a_stderr_that_is_not_the_log_renames_nothing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = live(dir.path());
    let seed = seed_oversized(&path);
    let devnull = std::fs::File::open("/dev/null").expect("open /dev/null");
    let (sock, _peer) = std::os::unix::net::UnixStream::pair().expect("socket pair");
    let elsewhere_path = dir.path().join("foreground.log");
    let elsewhere = open_append(&elsewhere_path);
    std::fs::write(&elsewhere_path, vec![b'f'; CAP as usize * 2]).expect("fill");

    for (label, fd) in [
        ("/dev/null", devnull.as_raw_fd()),
        ("socket", sock.as_raw_fd()),
        ("foreground file", elsewhere.as_raw_fd()),
    ] {
        assert_eq!(
            check(fd, &path, CAP).expect("check"),
            Outcome::NotOurs,
            "{label}"
        );
        assert!(
            arm_with(
                fd,
                std::slice::from_ref(&path),
                CAP,
                Duration::from_secs(3600)
            )
            .is_none(),
            "{label}: no watcher is armed"
        );
    }
    assert_eq!(read(&path), seed, "the log is untouched");
    assert_eq!(
        names_in(dir.path()),
        vec![LOG_NAME, "foreground.log"],
        "nothing was renamed"
    );
}

/// #12745: of the two log paths, the one that names the descriptor is
/// rotated at start and watched; the other is left alone.
/// Test: this test.
#[test]
fn arm_rotates_and_watches_the_candidate_that_names_the_fd() {
    let dir = tempfile::tempdir().expect("tempdir");
    let launchd = live(dir.path());
    let spawned = dir.path().join("trusty-agents-e2e.log");
    let seed = seed_oversized(&spawned);
    let mut file = open_append(&spawned);

    let armed = arm_with(
        file.as_raw_fd(),
        &[launchd.clone(), spawned.clone()],
        CAP,
        Duration::from_secs(3600),
    );
    assert!(armed.is_some(), "the spawned log names the fd");
    file.write_all(b"new").expect("write");
    assert_eq!(
        read(&generation(&spawned, 1)),
        seed,
        ".1 is the old log, intact"
    );
    assert_eq!(read(&spawned), b"new", "fd now writes to a fresh live log");
    assert!(!launchd.exists(), "the other path is not created");
}

/// #12745 error arm: a failed rename leaves the live log in place and the fd
/// writing to it, returns the error, and the next check, once the cause is
/// gone, rotates.
///
/// Why: a rotation error must neither end the daemon nor lose log lines, and
/// must not be reported as a rotation.
/// Test: this test.
#[test]
fn a_failed_rename_keeps_writing_to_the_live_log_and_retries_next_check() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = live(dir.path());
    seed_oversized(&path);
    std::fs::write(generation(&path, 1), b"older").expect("seed .1");
    // A non-empty directory at `.2` makes the `.1` -> `.2` rename fail.
    std::fs::create_dir(generation(&path, 2)).expect("block .2");
    std::fs::write(generation(&path, 2).join("keep"), b"k").expect("fill .2");
    let mut file = open_append(&path);
    let fd = file.as_raw_fd();

    let err = check(fd, &path, CAP).expect_err("the rename must fail");
    assert_eq!(err.step, "rename");
    let mut log = FailureLog::default();
    let line = log.line(&Err(err)).expect("the failure is written");
    assert!(line.contains("log rotation failed: rename"), "{line}");
    file.write_all(b"after").expect("write");
    assert!(
        read(&path).ends_with(b"after"),
        "fd still writes to the live log"
    );
    assert_eq!(read(&generation(&path, 1)), b"older", ".1 is untouched");

    std::fs::remove_dir_all(generation(&path, 2)).expect("unblock .2");
    assert_eq!(check(fd, &path, CAP).expect("retry"), Outcome::Rotated);
    assert_eq!(read(&generation(&path, 2)), b"older");
    assert!(read(&generation(&path, 1)).ends_with(b"after"));
}

/// #12745 error arm: when the reopen fails after the live log moved to `.1`,
/// the fd keeps writing to `.1`, and the next check finishes the reopen.
///
/// Why: a failed open must not stall the rotation for good; `.1` naming the
/// fd is how the next check knows a reopen is owed.
/// Test: this test.
#[test]
fn a_failed_reopen_keeps_the_old_fd_and_retries_next_check() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = live(dir.path());
    let mut file = open_append(&path);
    let fd = file.as_raw_fd();
    // The state a failed open leaves: the live log already shifted to `.1`.
    std::fs::rename(&path, generation(&path, 1)).expect("shift");
    // A directory at the live path makes the open fail.
    std::fs::create_dir(&path).expect("block live path");

    let err = check(fd, &path, CAP).expect_err("the open must fail");
    assert_eq!(err.step, "open");
    file.write_all(b"held").expect("write");
    assert_eq!(
        read(&generation(&path, 1)),
        b"held",
        "fd still writes to .1"
    );

    std::fs::remove_dir(&path).expect("unblock live path");
    assert_eq!(check(fd, &path, CAP).expect("retry"), Outcome::Reopened);
    file.write_all(b"fresh").expect("write");
    assert_eq!(read(&path), b"fresh", "fd now writes to the live log");
    assert_eq!(read(&generation(&path, 1)), b"held");
}

/// #12745: a failure that repeats every check is written once; the first
/// success after it is written once.
///
/// Why: a line per check would grow the log the rotation cannot bound.
/// Test: this test.
#[test]
fn a_repeated_failure_is_logged_once_and_recovery_is_logged() {
    let fail = || -> Result<Outcome, RotationError> {
        Err(RotationError {
            step: "rename",
            path: PathBuf::from("/logs/ask-daemon-e2e.log.1"),
            source: std::io::Error::from(std::io::ErrorKind::PermissionDenied),
        })
    };
    let mut log = FailureLog::default();
    let first = log.line(&fail()).expect("the first failure is written");
    assert!(
        first.contains("rename /logs/ask-daemon-e2e.log.1"),
        "{first}"
    );
    assert!(log.line(&fail()).is_none(), "a repeat is not written");
    assert!(log.line(&fail()).is_none(), "a repeat is not written");
    let recovered = log
        .line(&Ok(Outcome::Rotated))
        .expect("recovery is written");
    assert!(recovered.contains("recovered"), "{recovered}");
    assert!(log.line(&Ok(Outcome::UnderCap)).is_none());
    // #12745: a check that did not act on the log is no recovery.
    assert!(log.line(&fail()).is_some());
    assert!(
        log.line(&Ok(Outcome::NotOurs)).is_none(),
        "NotOurs is silent"
    );
    assert!(log.line(&fail()).is_none(), "the failure is still pending");
}

/// Ops whose live-file rename fails: `.1` -> `.2` still runs for real.
fn live_rename_fails() -> Ops {
    fn rename(from: &Path, to: &Path) -> std::io::Result<()> {
        if from.extension().is_some_and(|e| e == "log") {
            return Err(std::io::Error::from_raw_os_error(libc::EACCES));
        }
        std::fs::rename(from, to)
    }
    Ops {
        rename,
        ..Ops::REAL
    }
}

/// Ops whose `dup2` always fails.
fn dup2_fails() -> Ops {
    fn dup2(_from: RawFd, _to: RawFd) -> std::io::Result<()> {
        Err(std::io::Error::from_raw_os_error(libc::EBADF))
    }
    Ops { dup2, ..Ops::REAL }
}

/// #12745 error arm: the live-to-`.1` rename fails after `.1` moved to `.2`.
/// The error names the live path and is written; the live log keeps every
/// byte and the fd still writes to it; the next check rotates it.
/// Test: this test.
#[test]
fn a_failed_live_rename_keeps_writing_to_the_live_log_and_retries_next_check() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = live(dir.path());
    let seed = seed_oversized(&path);
    std::fs::write(generation(&path, 1), b"older").expect("seed .1");
    let mut file = open_append(&path);
    let fd = file.as_raw_fd();

    let result = check_with(&live_rename_fails(), fd, &path, CAP, false);
    let err = result.as_ref().expect_err("the live rename must fail");
    assert_eq!((err.step, err.path.as_path()), ("rename", path.as_path()));
    let line = FailureLog::default()
        .line(&result)
        .expect("the failure is written");
    assert!(line.contains("log rotation failed: rename"), "{line}");
    file.write_all(b"after").expect("write");
    let mut expected = seed.clone();
    expected.extend_from_slice(b"after");
    assert_eq!(read(&path), expected, "the live log keeps every byte");
    assert!(!generation(&path, 1).exists(), "no new .1 was made");
    assert_eq!(read(&generation(&path, 2)), b"older", "nothing was lost");

    assert_eq!(check(fd, &path, CAP).expect("retry"), Outcome::Rotated);
    assert_eq!(read(&generation(&path, 1)), expected);
    assert_eq!(read(&generation(&path, 2)), b"older");
}

/// #12745 error arm: the `dup2` fails after the shift and the open. The error
/// is written; the fd still writes to `.1`; the next check only reopens, with
/// no second shift.
/// Test: this test.
#[test]
fn a_failed_dup2_keeps_the_fd_on_dot_1_and_retries_next_check() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = live(dir.path());
    let seed = seed_oversized(&path);
    let mut file = open_append(&path);
    let fd = file.as_raw_fd();

    let result = check_with(&dup2_fails(), fd, &path, CAP, false);
    assert_eq!(result.as_ref().expect_err("dup2 must fail").step, "dup2");
    assert!(FailureLog::default().line(&result).is_some(), "written");
    file.write_all(b"held").expect("write");
    let mut expected = seed.clone();
    expected.extend_from_slice(b"held");
    assert_eq!(
        read(&generation(&path, 1)),
        expected,
        "fd still writes to .1"
    );
    assert!(read(&path).is_empty(), "the fresh live log has no line yet");

    assert_eq!(check(fd, &path, CAP).expect("retry"), Outcome::Reopened);
    file.write_all(b"fresh").expect("write");
    assert_eq!(read(&path), b"fresh", "fd now writes to the live log");
    assert_eq!(read(&generation(&path, 1)), expected);
    assert!(!generation(&path, 2).exists(), "no second shift");
}

/// #12745: once armed, an fd whose file moved to `.2` (two rotations by
/// another process between checks) or was unlinked is reopened onto the live
/// path; unarmed, the same fd is not ours.
/// Test: this test.
#[test]
fn an_armed_fd_left_on_dot_2_or_unlinked_is_reopened_onto_the_live_log() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = live(dir.path());

    let mut moved = open_append(&path);
    std::fs::rename(&path, generation(&path, 2)).expect("move to .2");
    assert_eq!(
        check(moved.as_raw_fd(), &path, CAP).expect("unarmed"),
        Outcome::NotOurs
    );
    let reopened = check_with(&Ops::REAL, moved.as_raw_fd(), &path, CAP, true);
    assert_eq!(reopened.expect("armed"), Outcome::Reopened);
    moved.write_all(b"one").expect("write");
    assert_eq!(read(&path), b"one", "fd writes to the live log again");

    std::fs::remove_file(&path).expect("unlink");
    let reopened = check_with(&Ops::REAL, moved.as_raw_fd(), &path, CAP, true);
    assert_eq!(reopened.expect("armed"), Outcome::Reopened);
    moved.write_all(b"two").expect("write");
    assert_eq!(read(&path), b"two", "fd writes to a named file again");
}

/// #12745: a symlink at the log path is not rotated, so its target is never
/// left outside the generations.
/// Test: this test.
#[test]
fn a_symlinked_log_is_not_rotated() {
    let dir = tempfile::tempdir().expect("tempdir");
    let target = dir.path().join("target.log");
    let seed = seed_oversized(&target);
    let path = live(dir.path());
    std::os::unix::fs::symlink(&target, &path).expect("symlink");
    let file = open_append(&target);

    assert_eq!(
        check(file.as_raw_fd(), &path, CAP).expect("check"),
        Outcome::NotOurs
    );
    assert_eq!(read(&target), seed);
    assert!(!generation(&path, 1).exists());
}

/// #12745 AC1: the ticker itself bounds a running daemon's log, and it stops
/// when its [`Watcher`] drops, as at daemon exit.
///
/// Why: every other bound test calls `check` directly; this one guards the
/// ticker's own call.
/// Test: this test.
#[test]
fn the_ticker_rotates_a_running_log_and_stops_with_its_watcher() {
    const TICK: Duration = Duration::from_millis(20);
    let dir = tempfile::tempdir().expect("tempdir");
    let path = live(dir.path());
    let mut file = open_append(&path);
    let watcher =
        arm_with(file.as_raw_fd(), std::slice::from_ref(&path), CAP, TICK).expect("armed");
    assert!(!generation(&path, 1).exists(), "under the cap at arm");

    file.write_all(&vec![b'r'; CAP as usize + 1])
        .expect("write past the cap");
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !generation(&path, 1).exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "the ticker never rotated"
        );
        std::thread::sleep(TICK);
    }

    let started = std::time::Instant::now();
    drop(watcher);
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "drop stops the ticker"
    );
    file.write_all(&vec![b's'; CAP as usize + 1])
        .expect("write past the cap");
    // A negative check: ten ticks with no ticker must leave the log alone.
    std::thread::sleep(TICK * 10);
    assert!(!generation(&path, 2).exists(), "no rotation after the stop");
    assert!(len(&path) > CAP, "the live log was not rotated again");
}

/// #12745 F1: the spawner appends to an instance log over the old 1 MiB cap
/// instead of truncating it; the daemon's rotation bounds the file.
/// Test: this test.
#[test]
fn the_spawner_appends_to_an_oversized_log() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("trusty-agents-e2e.log");
    let seed = vec![b'o'; 2 * 1024 * 1024];
    std::fs::write(&path, &seed).expect("seed log");

    let mut file = crate::ask::daemon::client::open_log(&path).expect("open");
    file.write_all(b"new").expect("write");
    let mut expected = seed;
    expected.extend_from_slice(b"new");
    assert!(read(&path) == expected, "the old lines are kept");
}
