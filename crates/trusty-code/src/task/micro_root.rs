//! Which directories a micro run may not have as its work root (#13775).
//!
//! Why: the shell of a micro run may write everywhere below its work root. A
//! root of `/`, the home directory or a directory above it would hand over the
//! user's keys, shell start-up files and every other project.
//! What: [`check`] refuses those roots, and every root when it cannot find out
//! where the home directory is.
//! Test: `tests`, `task::micro_tests`.

use std::ffi::{CStr, OsStr, OsString};
use std::io;
use std::mem::MaybeUninit;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use super::micro::MicroError;
use crate::tools::SandboxError;

/// The largest buffer [`account_home`] offers for one user record.
const MAX_RECORD: usize = 1 << 20;

/// Refuse `root` when it is `/`, a home directory or a directory above one.
///
/// Test: `task::micro_tests::a_run_started_on_a_root_that_holds_home_never_calls_the_model`,
/// `task::micro_tests::an_unknown_home_directory_refuses_every_micro_run`,
/// `task::micro_tests::a_project_below_home_still_runs`.
pub(super) fn check(root: &Path) -> Result<(), MicroError> {
    let resolved = root
        .canonicalize()
        .map_err(|source| SandboxError::WorkRoot {
            path: root.to_path_buf(),
            source,
        })?;
    if resolved.parent().is_none() {
        return Err(MicroError::FileSystemRoot(root.to_path_buf()));
    }
    let homes = homes(account_home(), std::env::var_os("HOME")).map_err(MicroError::UnknownHome)?;
    for home in homes {
        let held = holds(&resolved, &home)
            .map_err(|e| MicroError::UnknownHome(format!("{}: {e}", home.display())))?;
        if held {
            return Err(MicroError::HoldsHome {
                root: root.to_path_buf(),
                home,
            });
        }
    }
    Ok(())
}

/// The resolved home directories to protect, or why they are not known.
///
/// Why: `account` is the home in the system's user database, which no project,
/// model or environment can change. `variable` is `HOME`, which programs use
/// when it is set and which may name another directory. It only adds a directory
/// to protect, so changing it cannot open the account's home.
/// Test: `tests::the_variable_never_replaces_the_accounts_home`,
/// `tests::a_home_that_is_not_known_is_an_error`.
fn homes(
    account: Result<PathBuf, String>,
    variable: Option<OsString>,
) -> Result<Vec<PathBuf>, String> {
    let variable = variable.filter(|value| !value.is_empty());
    std::iter::once(account?)
        .chain(variable.map(PathBuf::from))
        .map(|home| {
            if !home.is_absolute() {
                return Err(format!("{} is not an absolute path", home.display()));
            }
            home.canonicalize()
                .map_err(|e| format!("{}: {e}", home.display()))
        })
        .collect()
}

/// Whether `root` is `home` or above it. Both are resolved paths.
///
/// Why: one directory can have more than one resolved path, for example on a
/// file system that ignores case or behind a second mount, so names are not
/// compared.
/// What: looks for `home` below `root` under every tail of its own path and
/// compares device and inode. A link in `root` that leads to `home` does not
/// count, since the sandbox does not let a command write through it.
/// Test: `tests::only_home_and_the_directories_above_hold_it`.
fn holds(root: &Path, home: &Path) -> io::Result<bool> {
    let identity = |path: &Path| path.metadata().map(|meta| (meta.dev(), meta.ino()));
    let wanted = identity(home)?;
    let parts: Vec<_> = home.components().skip(1).collect();
    Ok((0..=parts.len()).any(|start| {
        let tail: PathBuf = parts[start..].iter().collect();
        root.join(tail).canonicalize().is_ok_and(|found| {
            found.starts_with(root) && identity(&found).is_ok_and(|id| id == wanted)
        })
    }))
}

/// The home directory of the user this process runs as, from the system's user
/// database.
///
/// Test: `tests::the_accounts_home_does_not_come_from_the_environment`.
fn account_home() -> Result<PathBuf, String> {
    // SAFETY: `geteuid` takes no arguments and cannot fail.
    let uid = unsafe { libc::geteuid() };
    let mut size = 1024;
    loop {
        let mut buffer: Vec<libc::c_char> = vec![0; size];
        let mut record = MaybeUninit::<libc::passwd>::uninit();
        let mut found: *mut libc::passwd = std::ptr::null_mut();
        // SAFETY: `record`, `buffer` (of `buffer.len()` characters) and `found`
        // are live and writable for the whole call.
        let status = unsafe {
            libc::getpwuid_r(
                uid,
                record.as_mut_ptr(),
                buffer.as_mut_ptr(),
                buffer.len(),
                &mut found,
            )
        };
        if status == libc::ERANGE && size < MAX_RECORD {
            size *= 2;
            continue;
        }
        if status != 0 {
            let error = io::Error::from_raw_os_error(status);
            return Err(format!("the record of user {uid} cannot be read: {error}"));
        }
        if found.is_null() {
            return Err(format!("user {uid} has no record"));
        }
        // SAFETY: the call succeeded, so `found` points to `record`, which it
        // filled in.
        let dir = unsafe { (*found).pw_dir };
        if dir.is_null() {
            return Err(format!("the record of user {uid} has no home directory"));
        }
        // SAFETY: `dir` is a NUL-terminated string inside `buffer`.
        let bytes = unsafe { CStr::from_ptr(dir) }.to_bytes();
        return Ok(PathBuf::from(OsStr::from_bytes(bytes)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A temp directory with `project` inside `up/home`, and its resolved path.
    fn tree() -> (tempfile::TempDir, PathBuf) {
        let owner = tempfile::tempdir().expect("temp dir");
        let base = owner.path().canonicalize().expect("resolve the temp dir");
        std::fs::create_dir_all(base.join("up/home").join("project")).expect("create a home");
        (owner, base)
    }

    /// With the account's home unknown every root is refused, whatever `HOME`
    /// says. So it is when `HOME` is set but names no directory.
    #[test]
    fn a_home_that_is_not_known_is_an_error() {
        let (_owner, base) = tree();
        let home = base.join("up/home");
        let unknown = homes(Err("no record".to_string()), Some(home.clone().into()));
        assert_eq!(unknown, Err("no record".to_string()));
        let missing = base.join("missing").into_os_string();
        for variable in [missing, OsString::from("relative")] {
            assert!(homes(Ok(home.clone()), Some(variable)).is_err());
        }
        assert!(homes(Ok(PathBuf::new()), None).is_err(), "an empty record");
    }

    /// Both homes are protected; an unset or empty `HOME` names none.
    #[test]
    fn the_variable_never_replaces_the_accounts_home() {
        let (_owner, base) = tree();
        let (account, other) = (base.join("up/home"), base.join("up"));
        let both = homes(Ok(account.clone()), Some(other.clone().into()));
        assert_eq!(both, Ok(vec![account.clone(), other]));
        for unset in [None, Some(OsString::new())] {
            assert_eq!(homes(Ok(account.clone()), unset), Ok(vec![account.clone()]));
        }
    }

    #[test]
    fn only_home_and_the_directories_above_hold_it() {
        let (_owner, base) = tree();
        let home = base.join("up/home");
        let project = home.join("project");
        std::os::unix::fs::symlink(&home, project.join("home")).expect("link to home");
        std::os::unix::fs::symlink(base.join("up"), project.join("up")).expect("link above");
        for (root, expected) in [
            (Path::new("/"), true),
            (base.as_path(), true),
            (home.as_path(), true),
            (project.as_path(), false),
        ] {
            let held = holds(root, &home).expect("compare");
            assert_eq!(held, expected, "{}", root.display());
        }
    }

    /// The record names an absolute path, and not the `HOME` of a child process
    /// that has another one.
    #[test]
    fn the_accounts_home_does_not_come_from_the_environment() {
        const CHILD: &str = "TCODE_TEST_ACCOUNT_HOME_CHILD";
        if std::env::var_os(CHILD).is_some() {
            let account = account_home().expect("a user record");
            assert!(account.is_absolute(), "{}", account.display());
            assert_ne!(Some(account.into_os_string()), std::env::var_os("HOME"));
            return;
        }
        let (_owner, base) = tree();
        let test = "task::micro_root::tests::the_accounts_home_does_not_come_from_the_environment";
        let output = std::process::Command::new(std::env::current_exe().expect("test binary"))
            .args(["--exact", test])
            .env(CHILD, "1")
            .env("HOME", base.join("up/home"))
            .output()
            .expect("run the child");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "child test failed: {stdout}"
        );
    }
}
