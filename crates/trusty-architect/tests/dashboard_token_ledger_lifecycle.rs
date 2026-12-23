//! The dashboard's `token-ledger` thread stops with the server (#13508).
//!
//! This file holds one test on purpose: an integration test file is its own
//! process, so no sibling test starts a thread or opens a descriptor while
//! the counts are taken (the `tests/dashboard_serve_fd_flat.rs` pattern).
//! The server is the production one: [`production_views`] behind
//! [`Dashboard::new`], over a temp copy of the synthetic serve tree, with
//! `TRANSCRIPT_BASE` naming an empty temp transcript tree.

mod live_views_support;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use live_views_support::{options, serve_tree, sources};
use trusty_architect::SystemClock;
use trusty_architect::dashboard::serve::Dashboard;
use trusty_architect::dashboard::serve::annotated::{Refresher, load_ledger};
use trusty_architect::dashboard::serve::live_views::{EnvFn, production_views};

/// The longest a stop may take: one refresh slice (2 s) over an empty tree
/// is far shorter, and a thread left in its 30 s pause would exceed it.
const STOP_BOUND: Duration = Duration::from_secs(2);
/// Descriptors the count may grow by and still pass (as in the fd test).
const TOLERANCE: usize = 2;

/// This process's open descriptors.
fn open_fds() -> usize {
    let dir = if cfg!(target_os = "linux") {
        "/proc/self/fd"
    } else {
        "/dev/fd"
    };
    std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("cannot read {dir} to count descriptors: {e}"))
        .count()
}

/// This process's threads: `/proc/self/task` on Linux, `ps -M` elsewhere.
fn threads() -> usize {
    if cfg!(target_os = "linux") {
        return std::fs::read_dir("/proc/self/task")
            .expect("cannot read /proc/self/task")
            .count();
    }
    let out = std::process::Command::new("ps")
        .args(["-M", "-p", &std::process::id().to_string()])
        .output()
        .expect("ps runs");
    assert!(out.status.success(), "ps -M failed");
    // One header line, then one line per thread.
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .count()
        .saturating_sub(1)
}

/// An environment naming `base` as `TRANSCRIPT_BASE` and nothing else.
fn env_for(base: &Path) -> EnvFn {
    let base = base.to_string_lossy().into_owned();
    Arc::new(move |k: &str| (k == "TRANSCRIPT_BASE").then(|| base.clone()))
}

/// #13508: a joined thread can stay in `/proc/self/task` briefly on Linux,
/// so a count is read until it equals `want`, for up to [`STOP_BOUND`].
fn threads_settle_at(want: usize) -> usize {
    let deadline = Instant::now() + STOP_BOUND;
    loop {
        let n = threads();
        if n == want || Instant::now() >= deadline {
            return n;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The thread count once two reads 50 ms apart agree (at most [`STOP_BOUND`]).
fn threads_settled() -> usize {
    let deadline = Instant::now() + STOP_BOUND;
    let mut last = threads();
    loop {
        std::thread::sleep(Duration::from_millis(50));
        let n = threads();
        if n == last || Instant::now() >= deadline {
            return n;
        }
        last = n;
    }
}

/// Starts the production server, checks its ledger thread runs, stops it,
/// and fails when the stop takes longer than [`STOP_BOUND`] or (when
/// `threads_before` is given) the thread count does not settle back.
fn start_stop(dir: &Path, tree: &Path, base: &Path, threads_before: Option<usize>) {
    let mut src = sources(dir);
    src.env = env_for(base);
    let opts = options(tree, Vec::new(), tree.join("inbox"));
    let views = production_views(&opts, src).expect("production views build");
    let dash = Dashboard::new(opts, views).expect("handler builds");
    if let Some(n) = threads_before {
        assert_eq!(threads(), n + 1, "one token-ledger thread while serving");
    }
    let t0 = Instant::now();
    drop(dash);
    assert!(
        t0.elapsed() < STOP_BOUND,
        "the server took {:?} to stop",
        t0.elapsed()
    );
    if let Some(n) = threads_before {
        assert_eq!(threads_settle_at(n), n, "the token-ledger thread is gone");
    }
}

/// Why: the ledger thread is process lifecycle; a server that leaves it
/// running after shutdown leaks one thread per restart (#13508, rung 5).
/// What: (1) a [`Refresher`] started and dropped twice joins within
/// [`STOP_BOUND`] and gives back its ledger reference; (2) after a warm-up
/// start and stop, two more production start and stop cycles each run one
/// extra thread while serving and leave the thread count unchanged and the
/// descriptor count within [`TOLERANCE`] after.
/// Test: `token_ledger_thread_stops_with_the_server`.
#[test]
fn token_ledger_thread_stops_with_the_server() {
    let dir = tempfile::tempdir().expect("tempdir");
    let base: PathBuf = dir.path().join("transcripts");
    std::fs::create_dir_all(&base).expect("transcript tree");

    // (1) The refresher alone: drop stops and joins it.
    let (led, b) = load_ledger(&*env_for(&base), Arc::new(SystemClock)).expect("a ledger");
    for _ in 0..2 {
        let r = Refresher::spawn(&led, b.clone()).expect("thread starts");
        assert!(r.is_running(), "the thread runs");
        let t0 = Instant::now();
        drop(r);
        assert!(t0.elapsed() < STOP_BOUND, "join took {:?}", t0.elapsed());
        assert_eq!(
            Arc::strong_count(&led),
            1,
            "the thread let go of the ledger"
        );
    }
    drop(led);

    // (2) The production server, started and stopped twice after a warm-up.
    let tree = serve_tree(dir.path());
    start_stop(dir.path(), &tree, &base, None);
    let (threads_before, fds_before) = (threads_settled(), open_fds());
    for _ in 0..2 {
        start_stop(dir.path(), &tree, &base, Some(threads_before));
    }
    assert_eq!(
        threads_settle_at(threads_before),
        threads_before,
        "no token-ledger thread is left"
    );
    let fds_after = open_fds();
    assert!(
        fds_after <= fds_before + TOLERANCE,
        "open descriptors grew from {fds_before} to {fds_after} (tolerance {TOLERANCE})"
    );
}
