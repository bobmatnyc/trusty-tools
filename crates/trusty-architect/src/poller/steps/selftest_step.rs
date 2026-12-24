//! The poller's runtime self-test step: the Rust binary and its canary root
//! (#13850).
//!
//! Why: the self-test was ported to Rust (#13846), so the step no longer
//! starts `runtime_selftest.py`. The port's canary writes test records, so it
//! needs a directory of its own, named by the operator and never a default.
//! What: [`il_jobs_program`] finds `trusty-architect-il-jobs` as the poller
//! finds its other Rust binaries: beside the running executable, else by name
//! on `PATH`. [`canary_root`] reads [`CANARY_ROOT_VAR`] from the config and
//! refuses a root that is unset, relative, or that overlaps the Architect
//! root or the inbox, where the live stores are. [`argv`] is the command the
//! step starts, in the Architect root, every 300 s.
//! Test: `the_selftest_step_starts_the_rust_binary_with_the_canary_root`,
//! `no_canary_root_starts_nothing_and_says_why_once` (tests/selftest_step_13850.rs),
//! `il_jobs_is_found_beside_the_executable_else_on_path`.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use crate::poller::Config;

/// The binary that holds the Rust self-test.
pub const IL_JOBS: &str = "trusty-architect-il-jobs";
/// The variable that names the canary's directory.
pub const CANARY_ROOT_VAR: &str = "ARCHITECT_SELFTEST_CANARY_ROOT";

/// `<exe_dir>/trusty-architect-il-jobs` when that is an executable file, else
/// the bare name, which the start looks up on `PATH`.
/// Test: `il_jobs_is_found_beside_the_executable_else_on_path`.
pub fn il_jobs_program(exe_dir: Option<&Path>) -> String {
    let beside = exe_dir.map(|d| d.join(IL_JOBS)).filter(|p| {
        std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    });
    beside.map_or_else(|| IL_JOBS.to_owned(), |p| p.to_string_lossy().into_owned())
}

/// The running executable's directory, when it resolves.
pub fn exe_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(Path::to_path_buf))
}

/// True when one path lies inside the other, or they are the same.
fn overlaps(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

/// `path` with symlinks resolved, or as given when it does not resolve.
fn resolved(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

/// Why: the canary creates and deletes records; in a live store they would
/// be real ones. The binary refuses a store outside its root; this refuses a
/// root that holds the live stores.
/// What: the configured canary root, or the reason the step does not start.
/// Test: `no_canary_root_starts_nothing_and_says_why_once`.
pub fn canary_root(cfg: &Config) -> Result<PathBuf, String> {
    let Some(root) = &cfg.selftest_canary_root else {
        return Err(format!(
            "{CANARY_ROOT_VAR} is unset; set it to a directory outside the Architect root"
        ));
    };
    if !root.is_absolute() {
        return Err(format!(
            "{CANARY_ROOT_VAR}={} is not an absolute path",
            root.display()
        ));
    }
    let live = [&cfg.root, &cfg.inbox, &cfg.read_inbox];
    let clash = live
        .into_iter()
        .find(|l| overlaps(root, l) || overlaps(&resolved(root), &resolved(l)));
    match clash {
        Some(l) => Err(format!(
            "{CANARY_ROOT_VAR}={} overlaps {}, which holds live stores",
            root.display(),
            l.display()
        )),
        None => Ok(root.clone()),
    }
}

/// `<program> runtime-selftest --canary-root <canary>`.
pub fn argv(program: &str, canary: &Path) -> Vec<String> {
    vec![
        program.to_owned(),
        "runtime-selftest".to_owned(),
        "--canary-root".to_owned(),
        canary.to_string_lossy().into_owned(),
    ]
}
