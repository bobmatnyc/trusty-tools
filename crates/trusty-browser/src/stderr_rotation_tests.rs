//! Tests for [`super`]: the bound, the no-op cases and the error arms (#13767).
//!
//! Each test drives [`check`] on a descriptor it owns, never on fd 2, so a
//! `dup2` lands on the test's own file and the harness output is untouched.
//! Every file lives in a temp dir.

// `Write` and `AsRawFd` come in through the parent's imports.
use super::*;

const CAP: u64 = 1024;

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

/// A log seeded past [`CAP`] at the live path.
fn seed_oversized(path: &Path) -> Vec<u8> {
    let seed = vec![b'o'; CAP as usize * 2];
    std::fs::write(path, &seed).expect("seed log");
    seed
}

/// #13767 AC1/AC2: a writer that keeps writing past the cap never grows the
/// live log past the cap plus one check interval of writes, and exactly two
/// generations are kept.
///
/// Why: this is the reported defect; pre-fix the log grew without bound.
/// Test: this test.
#[test]
fn writes_past_the_cap_keep_the_live_log_bounded_with_two_generations() {
    const CHUNK: &[u8] = &[b'x'; 100];
    const CHUNKS_PER_CHECK: usize = 3;
    let overshoot = (CHUNK.len() * CHUNKS_PER_CHECK) as u64;
    let dir = tempfile::tempdir().expect("tempdir");
    let path = live(dir.path());
    let mut file = open_append(&path);
    let fd = file.as_raw_fd();
    let mut rotations = 0;
    for i in 1..=300 {
        file.write_all(CHUNK).expect("write");
        if i % CHUNKS_PER_CHECK == 0 && check(fd, &path, CAP).expect("check") == Outcome::Rotated {
            rotations += 1;
        }
        for p in [path.clone(), generation(&path, 1), generation(&path, 2)] {
            assert!(
                len(&p) <= CAP + overshoot,
                "{} is {} bytes, over the cap {CAP} plus one interval {overshoot}",
                p.display(),
                len(&p)
            );
        }
    }
    assert!(
        rotations >= 3,
        "expected several rotations, saw {rotations}"
    );
    assert_eq!(
        names_in(dir.path()),
        vec![LOG_NAME, "service.stderr.log.1", "service.stderr.log.2"],
        "exactly the live log, .1 and .2"
    );
    // The last check rotated (25 rotations of 12 chunks), so the live log is
    // empty here; one more write proves fd now names the fresh live log.
    file.write_all(CHUNK).expect("write");
    assert_eq!(
        read(&path),
        CHUNK,
        "the writer still writes to the live log"
    );
}

/// #13767 AC3: the first rotation moves an oversized log to `.1` byte for
/// byte; nothing truncates it.
///
/// Why: the existing 133 MB file is the Architect's to dispose of.
/// Test: this test.
#[test]
fn the_first_rotation_moves_an_oversized_log_to_dot_1_intact() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = live(dir.path());
    let seed = seed_oversized(&path);
    let mut file = open_append(&path);
    let fd = file.as_raw_fd();

    assert_eq!(check(fd, &path, CAP).expect("check"), Outcome::Rotated);
    file.write_all(b"new").expect("write");
    assert_eq!(
        read(&generation(&path, 1)),
        seed,
        ".1 is the old log, intact"
    );
    assert_eq!(read(&path), b"new", "fd now writes to a fresh live log");

    assert_eq!(check(fd, &path, CAP).expect("check"), Outcome::UnderCap);
    assert_eq!(read(&generation(&path, 1)), seed);
    assert!(
        !generation(&path, 2).exists(),
        "no .2 before a second rotation"
    );
}

/// #13767: a descriptor that is not the state log renames nothing and arms
/// no watcher: `/dev/null`, a socket, or a regular file elsewhere (a `serve`
/// run in the foreground with stderr redirected).
///
/// Why: the watcher must act only on launchd's `StandardErrorPath`.
/// Test: this test.
#[test]
fn a_stderr_that_is_not_the_state_log_renames_nothing() {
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
            !arm_with(fd, path.clone(), CAP, Duration::from_secs(3600)),
            "{label}: no watcher is armed"
        );
    }
    assert_eq!(read(&path), seed, "the state log is untouched");
    assert_eq!(
        names_in(dir.path()),
        vec!["foreground.log", LOG_NAME],
        "nothing was renamed"
    );
}

/// #13767 Fail-Open Check: a failed rename leaves the live log in place and
/// the fd writing to it; the next check, once the cause is gone, rotates.
///
/// Why: a rotation error must neither end `serve` nor lose log lines.
/// Test: this test.
#[test]
fn a_failed_rename_keeps_writing_to_the_live_log_and_retries_next_tick() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = live(dir.path());
    seed_oversized(&path);
    std::fs::write(generation(&path, 1), b"older").expect("seed .1");
    // A directory at `.2` makes the `.1` -> `.2` rename fail.
    std::fs::create_dir(generation(&path, 2)).expect("block .2");
    let mut file = open_append(&path);
    let fd = file.as_raw_fd();

    let err = check(fd, &path, CAP).expect_err("the rename must fail");
    assert_eq!(err.step, "rename");
    file.write_all(b"after").expect("write");
    assert!(
        read(&path).ends_with(b"after"),
        "fd still writes to the live log"
    );
    assert_eq!(read(&generation(&path, 1)), b"older", ".1 is untouched");

    std::fs::remove_dir(generation(&path, 2)).expect("unblock .2");
    assert_eq!(check(fd, &path, CAP).expect("retry"), Outcome::Rotated);
    assert_eq!(read(&generation(&path, 2)), b"older");
    assert!(read(&generation(&path, 1)).ends_with(b"after"));
}

/// #13767 Fail-Open Check: when the reopen fails after the live log moved to
/// `.1`, the fd keeps writing to `.1`, and the next check finishes the reopen.
///
/// Why: a failed open must not stall the rotation for good; `.1` naming the
/// fd is how the next check knows a reopen is owed.
/// Test: this test.
#[test]
fn a_failed_reopen_keeps_the_old_fd_and_retries_next_tick() {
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

/// #13767: a failure that repeats every check is written once; the first
/// success after it is written once.
///
/// Why: a line per tick would grow the log the rotation cannot bound.
/// Test: this test.
#[test]
fn a_repeated_failure_is_logged_once_and_recovery_is_logged() {
    let fail = || -> Result<Outcome, RotationError> {
        Err(RotationError {
            step: "rename",
            path: PathBuf::from("/state/service.stderr.log.1"),
            source: std::io::Error::from(std::io::ErrorKind::PermissionDenied),
        })
    };
    let mut log = FailureLog::default();
    let first = log.line(&fail()).expect("the first failure is written");
    assert!(
        first.contains("rename /state/service.stderr.log.1"),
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
