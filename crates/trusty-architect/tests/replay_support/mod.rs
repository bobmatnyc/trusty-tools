//! Shared by the replay tests: builds a Rust stand-in example (#12028).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

/// Builds example `name` into this test binary's own target dir and profile
/// and returns its path; `CARGO_BIN_EXE_*` covers `[[bin]]` targets only (the
/// pattern of trusty-code's `mcp_loader_e2e.rs`, #7951). A failed build fails.
pub fn build_example(name: &str) -> PathBuf {
    let exe = std::env::current_exe().expect("the test binary has a path");
    // `<profile>/deps/<bin>`, or `<profile>/build/<crate>/<hash>/out/<bin>` (cargo#16807).
    fn named(d: &Path, n: &str) -> bool {
        d.file_name().is_some_and(|f| f == n)
    }
    let profile_dir = exe
        .ancestors()
        .find(|d| named(d, "deps"))
        .or_else(|| exe.ancestors().find(|d| named(d, "build")))
        .and_then(Path::parent)
        .expect("a cargo profile directory above the test binary")
        .to_path_buf();
    let profile = match profile_dir.file_name().and_then(|n| n.to_str()) {
        Some("debug") => "dev".to_owned(),
        Some(other) => other.to_owned(),
        None => panic!("no profile directory in {}", exe.display()),
    };
    let target_dir = profile_dir.parent().expect("a profile dir has a parent");
    // #12146: one build per process, under a cross-process lock.
    build_with(target_dir, name, || {
        let out = std::process::Command::new(env!("CARGO"))
            .args(["build", "--example", name, "--profile", &profile])
            .arg("--manifest-path")
            .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"))
            .arg("--target-dir")
            .arg(target_dir)
            .output()
            .expect("`cargo build --example` runs");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let path = profile_dir
            .join("examples")
            .join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
        assert!(path.exists(), "{} not built", path.display());
        path
    })
}

/// Why: every `cargo build --example` call, even one that compiles nothing,
/// removes and re-copies `examples/<name>` on macOS. Sibling test threads
/// called it while their replay children ran that path, and a child died on
/// a signal (#12146).
/// What: runs `build` at most once per process for each `(target_dir, name)`
/// pair (later callers, and concurrent ones, get the first result), and holds
/// an exclusive `fd-lock` on `<target_dir>/replay-example-<name>.lock` while
/// it runs, so two processes sharing a target dir never build it at once.
/// Test: `concurrent_threads_build_the_example_once`,
/// `concurrent_processes_never_build_the_example_at_once`.
pub fn build_with(target_dir: &Path, name: &str, build: impl FnOnce() -> PathBuf) -> PathBuf {
    type Cell = Arc<OnceLock<PathBuf>>;
    static BUILT: OnceLock<Mutex<BTreeMap<(PathBuf, String), Cell>>> = OnceLock::new();
    let cell = BUILT
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .entry((target_dir.to_path_buf(), name.to_owned()))
        .or_default()
        .clone();
    cell.get_or_init(|| {
        let path = target_dir.join(format!("replay-example-{name}.lock"));
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .unwrap_or_else(|e| panic!("open {}: {e}", path.display()));
        let mut lock = fd_lock::RwLock::new(file);
        let _held = lock
            .write()
            .unwrap_or_else(|e| panic!("lock {}: {e}", path.display()));
        build()
    })
    .clone()
}

/// #14221: `fixtures/dashboard-db/awaiting.json`, the recordings that wait for a Python run.
#[allow(dead_code)] // #14221: read by the dashboard replays only.
pub fn awaiting() -> serde_json::Value {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/dashboard-db/awaiting.json");
    serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap()
}

/// The recordings under `fixtures/replay/<dir>` that [`awaiting`] lists as stale.
#[allow(dead_code)] // #14221: read by the dashboard replays only.
pub fn stale(dir: &str) -> Vec<String> {
    awaiting()["stale"][dir]
        .as_array()
        .map_or_else(Vec::new, |a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
}
