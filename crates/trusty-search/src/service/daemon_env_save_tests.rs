//! Tests for `service::daemon_env_save` (#14541).
//!
//! Why: a `start` rewrote `daemon.env` from its own key list and deleted every
//! other key, every comment and any listed key not set in the process.
//! What: the pure-path tests drive `save_daemon_env_at` with explicit values in
//! a temp dir; `start_save_keeps_operator_keys_14541` runs the real
//! `save_daemon_env` in an isolated child with its own `TRUSTY_DATA_DIR`.
//! Test: this module IS the tests.

use super::{preflight_daemon_env_at, save_daemon_env_at, DaemonEnvSaveError};

fn cap(value: &str) -> Vec<(&'static str, String)> {
    vec![("TRUSTY_BM25_CORPUS_CAP", value.to_owned())]
}

/// Acceptance 1 and 2: one listed variable is saved; every other key and every
/// comment line is byte-identical, and the new key is appended.
#[test]
fn save_keeps_unowned_keys_and_comments_14541() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("daemon.env");
    let seeded = "# operator note: keep discovery off\n\
                  TRUSTY_NO_AUTO_DISCOVER=1\n\
                  \n\
                  TRUSTY_ORT_INTRA_THREADS=4\n\
                  # TRUSTY_CHUNKS_IDLE_EVICT_SECS=60\n\
                  TRUSTY_MEMORY_LIMIT_MB=2048\n";
    std::fs::write(&path, seeded).expect("seed daemon.env");

    let wrote = save_daemon_env_at(&path, &cap("500000")).expect("save");

    assert!(wrote);
    let after = std::fs::read_to_string(&path).expect("read daemon.env");
    assert_eq!(after, format!("{seeded}TRUSTY_BM25_CORPUS_CAP=500000\n"));
}

/// Acceptance 3: a `TRUSTY_DEVICE` line that is only in the file survives a
/// save triggered by another variable, and an existing owned line is updated in
/// place rather than duplicated.
#[test]
fn save_keeps_a_file_only_device_line_14541() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("daemon.env");
    std::fs::write(
        &path,
        "TRUSTY_DEVICE=cpu\nTRUSTY_BM25_CORPUS_CAP=100\nTRUSTY_SEARCH_FANOUT_CONCURRENCY=2",
    )
    .expect("seed daemon.env");

    save_daemon_env_at(&path, &cap("500000")).expect("save");

    let after = std::fs::read_to_string(&path).expect("read daemon.env");
    assert_eq!(
        after,
        "TRUSTY_DEVICE=cpu\nTRUSTY_BM25_CORPUS_CAP=500000\nTRUSTY_SEARCH_FANOUT_CONCURRENCY=2"
    );
}

/// An existing file that would not change is not rewritten: no owned values,
/// or values the file already holds.
#[test]
fn save_skips_the_write_when_nothing_changes_14541() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("daemon.env");
    let seeded = "# note\nTRUSTY_BM25_CORPUS_CAP = 500000\n";
    std::fs::write(&path, seeded).expect("seed daemon.env");

    assert!(!save_daemon_env_at(&path, &[]).expect("empty save"));
    assert_eq!(std::fs::read_to_string(&path).expect("read"), seeded);

    let wrote = save_daemon_env_at(&path, &cap("500000")).expect("save");
    // The value matches after trimming, but the line text differs, so the
    // rewrite normalises it; a second save is then a no-op.
    assert!(wrote);
    let once = std::fs::read_to_string(&path).expect("read daemon.env");
    assert_eq!(once, "# note\nTRUSTY_BM25_CORPUS_CAP=500000\n");
    assert!(!save_daemon_env_at(&path, &cap("500000")).expect("second save"));
    assert_eq!(std::fs::read_to_string(&path).expect("reread"), once);
}

/// A first start with no `daemon.env` creates it, with or without owned values.
#[test]
fn save_creates_a_missing_file_on_a_first_start_14541() {
    let dir = tempfile::tempdir().expect("tempdir");
    let bare = dir.path().join("bare.env");
    assert!(save_daemon_env_at(&bare, &[]).expect("empty save"));
    assert_eq!(std::fs::read_to_string(&bare).expect("read"), "");

    let capped = dir.path().join("daemon.env");
    assert!(save_daemon_env_at(&capped, &cap("9")).expect("save"));
    assert_eq!(
        std::fs::read_to_string(&capped).expect("read"),
        "TRUSTY_BM25_CORPUS_CAP=9\n"
    );
}

/// #14541 review: with no owned variable set the save used to return before
/// reading, so an unreadable file let the start continue with a warning.
#[test]
fn save_refuses_an_unreadable_file_with_no_owned_values_14541() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("daemon.env");
    std::fs::create_dir(&path).expect("make unreadable daemon.env");

    let err = save_daemon_env_at(&path, &[]).expect_err("must refuse");

    assert!(matches!(err, DaemonEnvSaveError::Read { .. }), "{err:?}");
    assert!(err.to_string().contains("daemon.env"), "{err}");
}

/// The parent-side check refuses what the child's save would refuse.
#[test]
fn preflight_refuses_an_unreadable_file_14541() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("daemon.env");
    std::fs::create_dir(&path).expect("make unreadable daemon.env");

    let err = preflight_daemon_env_at(&path).expect_err("must refuse");

    assert!(matches!(err, DaemonEnvSaveError::Read { .. }), "{err:?}");
    assert!(path.is_dir());
}

/// The parent-side check never writes `daemon.env`: an absent file stays
/// absent, a present one keeps its bytes, and no probe file is left behind.
#[test]
fn preflight_leaves_daemon_env_untouched_14541() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("daemon.env");

    preflight_daemon_env_at(&path).expect("preflight on a first start");
    assert!(!path.exists(), "the preflight created daemon.env");

    std::fs::write(&path, "# keep\nTRUSTY_NO_AUTO_DISCOVER=1\n").expect("seed");
    preflight_daemon_env_at(&path).expect("preflight on an existing file");
    assert_eq!(
        std::fs::read_to_string(&path).expect("read"),
        "# keep\nTRUSTY_NO_AUTO_DISCOVER=1\n"
    );
    let names: Vec<_> = std::fs::read_dir(dir.path())
        .expect("list dir")
        .map(|e| e.expect("entry").file_name())
        .collect();
    assert_eq!(names, vec![std::ffi::OsString::from("daemon.env")]);
}

/// A `daemon.env` that exists but cannot be read is refused, never replaced
/// by a file holding only the owned keys.
#[test]
fn save_refuses_to_replace_an_unreadable_file_14541() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("daemon.env");
    // A directory at the path: it exists, and reading it fails with an error
    // other than NotFound on every platform.
    std::fs::create_dir(&path).expect("make unreadable daemon.env");

    let err = save_daemon_env_at(&path, &cap("500000")).expect_err("must refuse");

    assert!(matches!(err, DaemonEnvSaveError::Read { .. }), "{err:?}");
    assert!(path.is_dir(), "the refused path was replaced");
}

/// A symlinked `daemon.env` is updated through the link; the link stays a link.
#[cfg(unix)]
#[test]
fn save_writes_through_a_symlinked_file_14541() {
    let dir = tempfile::tempdir().expect("tempdir");
    let real = dir.path().join("real.env");
    let link = dir.path().join("daemon.env");
    std::fs::write(&real, "TRUSTY_NO_AUTO_DISCOVER=1\n").expect("seed real file");
    std::os::unix::fs::symlink(&real, &link).expect("symlink");

    save_daemon_env_at(&link, &cap("7")).expect("save");

    let meta = std::fs::symlink_metadata(&link).expect("link metadata");
    assert!(meta.file_type().is_symlink(), "the link was replaced");
    assert_eq!(
        std::fs::read_to_string(&real).expect("read real file"),
        "TRUSTY_NO_AUTO_DISCOVER=1\nTRUSTY_BM25_CORPUS_CAP=7\n"
    );
}

/// The issue's reproduction through the real entry point: a child process with
/// its own data dir and `TRUSTY_BM25_CORPUS_CAP` set runs `save_daemon_env`,
/// and the comment and the unlisted key are still in the file.
#[test]
#[serial_test::parallel]
fn start_save_keeps_operator_keys_14541() {
    let data_dir = tempfile::tempdir().expect("child data dir");
    if !crate::service::test_isolation::run_isolated(
        "service::daemon_env_save::tests::start_save_keeps_operator_keys_14541",
        &[
            ("TRUSTY_DATA_DIR", data_dir.path().as_os_str()),
            ("TRUSTY_BM25_CORPUS_CAP", std::ffi::OsStr::new("500000")),
        ],
    ) {
        return;
    }
    let path = crate::service::daemon_env_path().expect("daemon.env path");
    std::fs::write(&path, "# keep me\nTRUSTY_NO_AUTO_DISCOVER=1\n").expect("seed daemon.env");

    crate::service::save_daemon_env().expect("save");

    let after = std::fs::read_to_string(&path).expect("read daemon.env");
    assert!(
        after.starts_with("# keep me\nTRUSTY_NO_AUTO_DISCOVER=1\n"),
        "{after}"
    );
    assert!(after.contains("TRUSTY_BM25_CORPUS_CAP=500000\n"), "{after}");
}
