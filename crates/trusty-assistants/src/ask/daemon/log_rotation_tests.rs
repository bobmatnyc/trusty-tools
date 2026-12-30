//! Tests for [`super`]: the bound, the no-op cases and the error arms (#12745).
//!
//! Each test drives [`check`] on a descriptor it owns, never on fd 2, so a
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
            !arm_with(fd, &[path.clone()], CAP, Duration::from_secs(3600)),
            "{label}: no watcher is armed"
        );
    }
    assert_eq!(read(&path), seed, "the log is untouched");
    assert_eq!(
        names_in(dir.path()),
        vec!["foreground.log", LOG_NAME],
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
    assert!(armed, "the spawned log names the fd");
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
}
