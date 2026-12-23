//! Tests for `data_dirs` (#12487).

use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use super::{ensure_socket_data_dirs, SOCKET_DATA_DIR_MEMBERS};
use crate::commands::test_support::{clear_data_dir_override, stub_empty_data_dir, ENV_TEST_LOCK};

fn mode_of(path: &Path) -> u32 {
    std::fs::symlink_metadata(path)
        .expect("stat data dir")
        .permissions()
        .mode()
        & 0o777
}

/// Sets the process umask for one test and restores it on drop.
struct Umask(libc::mode_t);

impl Umask {
    fn set(mask: libc::mode_t) -> Self {
        // SAFETY: umask(2) cannot fail; the caller holds ENV_TEST_LOCK.
        Self(unsafe { libc::umask(mask) })
    }
}

impl Drop for Umask {
    fn drop(&mut self) {
        // SAFETY: restores the mask saved by `set`.
        unsafe { libc::umask(self.0) };
    }
}

/// Why: AC — the data dirs the installer creates are 0700 regardless of umask.
/// What: under umask 0002, holds memory's and search's data dirs, then runs the
/// verify tail's socket resolution (which creates the dir on main), and asserts
/// each dir is 0700.
/// Test: This is the test.
#[test]
fn install_data_dirs_are_0700_under_umask_0002() {
    let _guard = ENV_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let base = stub_empty_data_dir("12487-umask");
    let held = {
        let _mask = Umask::set(0o002);
        let held = ensure_socket_data_dirs(["trusty-memory", "trusty-search", "trusty-console"]);
        for binary in ["trusty-memory", "trusty-search"] {
            crate::commands::probe_http::uds_socket_for(binary).expect("socket path");
        }
        held
    };
    let modes: Vec<_> = ["trusty-memory", "trusty-search"]
        .iter()
        .map(|app| mode_of(&base.join(app)))
        .collect();
    let console_made = base.join("trusty-console").exists();
    clear_data_dir_override(&base);
    let held = held.expect("hold data dirs");
    assert_eq!(held.len(), 2, "only socket members are held: {held:?}");
    assert_eq!(modes, vec![0o700, 0o700], "data dirs under umask 0002");
    assert!(!console_made, "a non-socket member gets no data dir");
}

/// Why: a dir an earlier install left at 0775 must be tightened, not kept.
/// What: plants memory's data dir at 0775 and asserts the step narrows it.
/// Test: This is the test.
#[test]
fn an_existing_0775_data_dir_is_tightened() {
    let _guard = ENV_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let base = stub_empty_data_dir("12487-tighten");
    let dir = base.join("trusty-memory");
    std::fs::create_dir(&dir).expect("mkdir");
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o775)).expect("chmod");
    let held = ensure_socket_data_dirs(["trusty-memory"]);
    let mode = mode_of(&dir);
    clear_data_dir_override(&base);
    held.expect("hold data dir");
    assert_eq!(mode, 0o700);
}

/// Why: no fail-open branch — a dir the step cannot hold must fail the run.
/// What: plants a regular file where search's data dir goes; the step returns
/// `Err` naming the path and leaves the file's mode alone.
/// Test: This is the test.
#[test]
fn a_data_dir_that_cannot_be_held_is_an_error() {
    let _guard = ENV_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let base = stub_empty_data_dir("12487-refuse");
    let path = base.join("trusty-search");
    std::fs::write(&path, b"not a dir").expect("plant file");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).expect("chmod");
    let result = ensure_socket_data_dirs(["trusty-search"]);
    let mode = mode_of(&path);
    clear_data_dir_override(&base);
    let err = result.expect_err("a regular file cannot be a data dir");
    assert!(err.contains("trusty-search"), "error names the path: {err}");
    assert_eq!(mode, 0o644, "the refused file is not chmodded");
}

/// Why: the held set must be the probe's data-dir socket set, or a member's
/// dir is left to the creating dial.
/// What: every held member resolves a socket in `uds_socket_for`.
/// Test: This is the test.
#[test]
fn socket_members_match_the_probe_table() {
    let _guard = ENV_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let base = stub_empty_data_dir("12487-table");
    let missing: Vec<_> = SOCKET_DATA_DIR_MEMBERS
        .iter()
        .filter(|b| crate::commands::probe_http::uds_socket_for(b).is_none())
        .collect();
    clear_data_dir_override(&base);
    assert!(missing.is_empty(), "no socket for {missing:?}");
}
