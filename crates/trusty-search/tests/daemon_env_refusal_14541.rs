//! A background `start` prints why it cannot use `daemon.env` (#14541).
//!
//! Why: a bare `trusty-search start` forks a child with stderr on `/dev/null`
//! and exits 0, and the `daemon.env` save ran only in that child. A refused
//! save reached the service log but never the command's output.
//! What: runs a bare `start` (no `--foreground`) against a scratch data dir
//! whose `daemon.env` is a directory, so it exists and cannot be read.
//! Test: `cargo test -p trusty-search --test integration daemon_env_refusal_14541::`.

use std::time::Duration;

use crate::test_daemon;

/// Why (#14541 review): the refusal must show in the command's own output.
/// What: the parent exits non-zero and its output names `daemon.env`; before
/// the parent-side check it forked and exited 0 with nothing printed.
/// Test: this function.
#[test]
fn a_background_start_prints_the_daemon_env_refusal() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let dir = tmp.path();
    let home = dir.join("home");
    std::fs::create_dir_all(&home).expect("create the fake HOME");
    std::fs::create_dir(dir.join("daemon.env")).expect("make daemon.env unreadable");

    let mut cmd = test_daemon::command();
    cmd.args(["start", "--no-auto-discover"])
        .current_dir(dir)
        .env("TRUSTY_DATA_DIR", dir)
        .env("TRUSTY_DATA_DIR_OVERRIDE", dir)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &home)
        .env("TRUSTY_EMBEDDER", "stdio")
        .env("TRUSTY_SKIP_RAM_CHECK", "1")
        .env_remove("TRUSTY_SEARCH_SOCKET");
    let out = test_daemon::run_bounded(&mut cmd, Duration::from_secs(120));

    assert_ne!(out.code, Some(0), "the start must fail:\n{}", out.combined);
    assert!(
        out.combined
            .contains("could not persist settings to daemon.env")
            && out.combined.contains("could not read"),
        "the output must name daemon.env and the cause:\n{}",
        out.combined
    );
}
