//! #12146: `replay_support::build_with` builds an example once per process
//! and never twice at once across processes sharing a target dir.
//!
//! In its own binary so the checks run once, not once per `mod replay_support;`.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

// Only `build_with` is exercised here; `build_example` runs real cargo.
#[allow(dead_code)]
mod replay_support;

/// Set on a re-spawned copy of this binary: the directory it builds into.
const CHILD_DIR: &str = "REPLAY_BUILD_LOCK_CHILD_DIR";

fn nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("the clock is after the epoch")
        .as_nanos()
}

/// A stub build that records its own `[start, end]` span in `dir`, one file
/// per process, and holds the build open long enough for a rival to overlap.
fn stub_build(dir: &Path) -> PathBuf {
    let start = nanos();
    std::thread::sleep(Duration::from_millis(300));
    let span = format!("{start} {}\n", nanos());
    let pid = std::process::id();
    std::fs::write(dir.join(format!("span-{pid}")), span).expect("span file written");
    dir.join("probe")
}

#[test]
fn concurrent_threads_build_the_example_once() {
    let dir = tempfile::tempdir().expect("temp dir");
    let builds = AtomicUsize::new(0);
    std::thread::scope(|s| {
        let handles: Vec<_> = (0..8)
            .map(|_| {
                s.spawn(|| {
                    replay_support::build_with(dir.path(), "probe", || {
                        builds.fetch_add(1, Ordering::SeqCst);
                        std::thread::sleep(Duration::from_millis(100));
                        dir.path().join("probe")
                    })
                })
            })
            .collect();
        for h in handles {
            assert_eq!(h.join().expect("caller thread"), dir.path().join("probe"));
        }
    });
    assert_eq!(builds.load(Ordering::SeqCst), 1, "eight callers, one build");
}

/// The child half of the cross-process check; a no-op in a normal run.
#[test]
fn build_lock_child() {
    if let Some(dir) = std::env::var_os(CHILD_DIR) {
        let dir = PathBuf::from(dir);
        replay_support::build_with(&dir, "probe", || stub_build(&dir));
    }
}

#[test]
fn concurrent_processes_never_build_the_example_at_once() {
    let dir = tempfile::tempdir().expect("temp dir");
    let exe = std::env::current_exe().expect("the test binary has a path");
    let children: Vec<_> = (0..3)
        .map(|_| {
            Command::new(&exe)
                .args(["--exact", "build_lock_child", "--test-threads=1"])
                .env(CHILD_DIR, dir.path())
                .stdout(std::process::Stdio::null())
                .spawn()
                .expect("child test process spawns")
        })
        .collect();
    for mut c in children {
        assert!(c.wait().expect("child reaped").success(), "child failed");
    }
    let mut spans: Vec<(u128, u128)> = std::fs::read_dir(dir.path())
        .expect("span dir")
        .map(|e| e.expect("dir entry").path())
        .filter(|p| {
            p.file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with("span-"))
        })
        .map(|p| {
            let text = std::fs::read_to_string(&p).expect("span file");
            let (a, b) = text.trim().split_once(' ').expect("two numbers");
            (a.parse().expect("start"), b.parse().expect("end"))
        })
        .collect();
    assert_eq!(spans.len(), 3, "each child builds once: {spans:?}");
    spans.sort_unstable();
    for pair in spans.windows(2) {
        assert!(pair[1].0 >= pair[0].1, "two builds overlapped: {spans:?}");
    }
}
