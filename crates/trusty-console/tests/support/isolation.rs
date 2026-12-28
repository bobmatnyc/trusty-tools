//! Gives a console test binary its own `HOME`, `PATH` and environment before
//! any test runs (#14582).
//!
//! Why: `AppState::new` names real service programs and the socket clients
//! resolve real data directories, so a test reached whatever the machine has
//! installed and running.
//! What: a pre-`main` constructor, while the process has one thread. `HOME` is
//! a new directory under `/tmp`. `PATH` is a directory with stand-ins, `cargo`
//! and `git`, then the system directories. `tm` and `trusty-mpm` are absent,
//! which the `*_absent_binary_*` tests need. Child test processes inherit the
//! isolation through [`MARKER`]; the process that made it removes it at exit.
//! Included by the lib test binary and by every `tests/*.rs`.
//! Test: `console_tests_call_no_installed_program`,
//! `every_integration_target_declares_the_isolation`.
#![cfg(unix)]

use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Set in an isolated process; holds its directory.
const MARKER: &str = "TRUSTY_CONSOLE_TEST_HOME";

/// Directories every system has; the rest of the caller's `PATH` is dropped.
const SYSTEM_DIRS: &[&str] = &["/usr/bin", "/bin", "/usr/sbin", "/sbin"];

/// Programs the tests need "installed": the connector tests return early
/// without the first, and `resolve_binary` would go on to `/opt/homebrew/bin`.
const STAND_INS: &[&str] = &[
    "trusty-analyze",
    "trusty-memory",
    "trusty-review",
    "trusty-search",
    "trusty-secrets",
];

/// Answers `--version`; every other call fails at once.
const STAND_IN: &str =
    "#!/bin/sh\n[ \"$1\" = --version ] && echo \"${0##*/} 0.0.0\" && exit 0\nexit 1\n";

/// Variables that name a service, socket or data directory of the caller.
const CLEARED: &[&str] = &[
    "ARCHITECT_",
    "DASHBOARD_",
    "TAGENT_",
    "TA_",
    "TRUSTY_",
    "XDG_",
];

/// Switches a person sets for the ignored `peer_uid` tests.
const KEPT: &[&str] = &["TRUSTY_PCBLIST64_", "TRUSTY_PRESENCE_ROOT_LISTENER"];

static ROOT: OnceLock<PathBuf> = OnceLock::new();

#[ctor::ctor]
fn isolate() {
    if std::env::var_os(MARKER).is_some() {
        return;
    }
    // `/tmp`, not `$TMPDIR`: the socket paths below `HOME` must fit `sun_path`.
    let root = tempfile::Builder::new()
        .prefix("tc-test-")
        .tempdir_in("/tmp")
        .expect("#14582: create the test home")
        .keep();
    let root = root.canonicalize().expect("#14582: resolve the test home");
    let (home, bin) = (root.join("home"), root.join("bin"));
    std::fs::create_dir(&home).expect("#14582: create HOME");
    std::fs::create_dir(&bin).expect("#14582: create the PATH directory");
    for name in STAND_INS {
        let file = bin.join(name);
        std::fs::write(&file, STAND_IN).expect("#14582: write a stand-in");
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755))
            .expect("#14582: make a stand-in executable");
    }
    // Cargo names itself in `CARGO`; a rustup proxy also needs `RUSTUP_HOME`.
    let cargo = std::env::var_os("CARGO").map(PathBuf::from);
    for (name, found) in [
        ("cargo", cargo.or_else(|| on_path("cargo"))),
        ("git", on_path("git")),
    ] {
        if let Some(program) = found {
            symlink(program, bin.join(name)).expect("#14582: link a tool");
        }
    }
    let rustup = std::env::var_os("HOME").map(|h| Path::new(&h).join(".rustup"));
    let path = [bin.as_path()]
        .into_iter()
        .chain(SYSTEM_DIRS.iter().map(Path::new));
    let path = std::env::join_paths(path).expect("#14582: PATH");
    refuse_installed_in_system_dirs();

    // SAFETY: a constructor runs before `main`, so no other thread exists.
    unsafe {
        for (name, _) in std::env::vars_os() {
            let text = name.to_string_lossy();
            let starts = |list: &[&str]| list.iter().any(|p| text.starts_with(p));
            if starts(CLEARED) && !starts(KEPT) {
                std::env::remove_var(&name);
            }
        }
        if let (None, Some(dir)) = (std::env::var_os("RUSTUP_HOME"), rustup) {
            std::env::set_var("RUSTUP_HOME", dir);
        }
        std::env::set_var("HOME", home);
        std::env::set_var("PATH", path);
        std::env::set_var(MARKER, &root);
    }
    let _ = ROOT.set(root);
}

/// Remove the directory; only the process that made it has [`ROOT`].
#[ctor::dtor]
fn remove() {
    if let Some(root) = ROOT.get() {
        let _ = std::fs::remove_dir_all(root);
    }
}

/// The first `name` on the caller's `PATH` outside [`SYSTEM_DIRS`].
fn on_path(name: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .filter(|dir| dir.is_absolute())
        .filter(|dir| !SYSTEM_DIRS.iter().any(|system| dir == Path::new(system)))
        .map(|dir| dir.join(name))
        .find(|file| file.is_file())
}

/// Stop the test binary when a system directory holds a program of ours: the
/// tests could then reach it.
fn refuse_installed_in_system_dirs() {
    for dir in SYSTEM_DIRS {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let ours = name == "tm" || name.starts_with("trusty-");
            assert!(
                !ours,
                "#14582: {dir}/{name} is reachable from the console tests"
            );
        }
    }
}
