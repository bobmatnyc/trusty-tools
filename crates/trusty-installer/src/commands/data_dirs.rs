//! `tctl install`: hold each socket daemon's data directory at `0700` (#12487).
//!
//! Why: the install's verify tail resolves each daemon's socket path through
//! `trusty_common::daemon_socket_path`, which creates the data directory with
//! `create_dir_all` at the umask-derived mode. Under umask `0002` that is
//! `0775`, and every dialer's socket check (`uds::verify_socket_for_connect`)
//! refuses a containing directory that is not `0700`, so `tm doctor` reported
//! memory and search unreachable after a `--no-service` install.
//! What: [`ensure_socket_data_dirs`] creates or tightens the data directory of
//! each selected socket member at [`PRIVATE_DIR_MODE`] before anything else in
//! the install resolves it; a later `create_dir_all` then finds it present.
//! Test: `data_dirs_tests.rs`.

use std::path::{Path, PathBuf};

use trusty_common::private_dir::{ensure_private_dir, PRIVATE_DIR_MODE};

/// The members whose daemon binds its socket inside its own data directory,
/// named by binary (the data-dir app name is the binary name for each).
///
/// Why: these are the `uds_socket_for` members whose socket path resolves
/// through the data directory, so the dial's `0700` check applies to it.
/// Test: `socket_members_match_the_probe_table`.
pub const SOCKET_DATA_DIR_MEMBERS: [&str; 5] = [
    "trusty-analyze",
    "trusty-memory",
    "trusty-search",
    "trusty-mpm",
    "trusty-events",
];

/// Create or tighten the data directory of each socket member in `binaries`.
///
/// Why: see the module docs — the daemons refuse a data dir wider than `0700`,
/// and the install must not leave one behind (#12487).
/// What: resolves each [`SOCKET_DATA_DIR_MEMBERS`] entry in `binaries` with
/// `resolve_data_dir_no_create` and passes it to [`hold_private_dir`]. Other
/// binaries are skipped. Returns the directories it holds at `0700`. The first
/// failure is returned as `Err`, naming the directory; the caller fails the run.
/// Test: `install_data_dirs_are_0700_under_umask_0002`,
/// `an_existing_0775_data_dir_is_tightened`,
/// `a_data_dir_that_cannot_be_held_is_an_error`.
pub fn ensure_socket_data_dirs<'a>(
    binaries: impl IntoIterator<Item = &'a str>,
) -> Result<Vec<PathBuf>, String> {
    let mut held = Vec::new();
    for binary in binaries {
        if !SOCKET_DATA_DIR_MEMBERS.contains(&binary) {
            continue;
        }
        let dir = trusty_common::data_dir::resolve_data_dir_no_create(binary)
            .map_err(|e| format!("could not resolve {binary}'s data directory: {e:#}"))?;
        hold_private_dir(&dir)?;
        held.push(dir);
    }
    Ok(held)
}

/// Hold `dir` at exactly [`PRIVATE_DIR_MODE`], creating it if absent.
///
/// Why: `mkdir(2)` masks the requested mode with the umask, so a create alone
/// does not guarantee `0700` under every umask.
/// What: the first `ensure_private_dir` creates or tightens; the second, on a
/// directory that now exists, sets the exact mode with `chmod`, which no umask
/// masks. A symlink or non-directory at `dir` is refused, never followed.
/// Test: `install_data_dirs_are_0700_under_umask_0002`,
/// `a_data_dir_that_cannot_be_held_is_an_error`.
pub fn hold_private_dir(dir: &Path) -> Result<(), String> {
    let fail = |e: trusty_common::private_dir::PrivateDirError| {
        format!(
            "could not hold data directory {} at {PRIVATE_DIR_MODE:04o}: {e}",
            dir.display()
        )
    };
    // #12487: create at 0700, then chmod to 0700 so the umask cannot widen it.
    ensure_private_dir(dir, PRIVATE_DIR_MODE).map_err(fail)?;
    ensure_private_dir(dir, PRIVATE_DIR_MODE).map_err(fail)
}

#[cfg(all(test, unix))]
#[path = "data_dirs_tests.rs"]
mod tests;
