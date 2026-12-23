//! Downloading a cloud-only (dataless) file on the current thread.
//!
//! Why (#13170): macOS refuses to materialize a dataless file for a process
//! whose I/O policy does not allow it; the read fails with `EDEADLK`. The
//! policy can be set per thread, so only the threads that are meant to
//! download get it. A read slot or any other daemon thread keeps the process
//! default and can never start a download by touching a cloud-only file.
//! What: [`allow_materialize_on_this_thread`] calls `setiopolicy_np` with
//! thread scope; [`drain_file`] reads a file to the end, which makes the
//! provider download it; [`free_bytes`] is the free space of the volume
//! holding a path. Off macOS the policy call is a no-op.
//! Test: `policy_is_set_on_hydrate_threads_only`, `drain_file_reads_every_byte`.

use std::io;
use std::path::Path;

/// `IOPOL_TYPE_VFS_MATERIALIZE_DATALESS_FILES` from `<sys/resource.h>`.
pub const IOPOL_TYPE_VFS_MATERIALIZE_DATALESS_FILES: i32 = 3;
/// `IOPOL_SCOPE_THREAD`: the policy applies to the calling thread only.
pub const IOPOL_SCOPE_THREAD: i32 = 1;
/// `IOPOL_MATERIALIZE_DATALESS_FILES_ON`.
pub const IOPOL_MATERIALIZE_DATALESS_FILES_ON: i32 = 2;

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn setiopolicy_np(iotype: i32, scope: i32, policy: i32) -> i32;
    fn getiopolicy_np(iotype: i32, scope: i32) -> i32;
}

#[cfg(test)]
static TEST_POLICY_THREADS: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// Test seam: the names of the threads that set the policy so far.
#[cfg(test)]
pub(crate) fn policy_threads_for_test() -> Vec<String> {
    TEST_POLICY_THREADS
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone()
}

/// Let the calling thread materialize dataless files.
///
/// What: `setiopolicy_np(VFS_MATERIALIZE_DATALESS_FILES, THREAD, ON)`; an
/// error is returned as the OS error. Never call it on a pooled thread: the
/// policy outlives the closure that set it.
/// Test: `policy_is_set_on_hydrate_threads_only`.
pub fn allow_materialize_on_this_thread() -> io::Result<()> {
    #[cfg(test)]
    TEST_POLICY_THREADS
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .push(std::thread::current().name().unwrap_or("").to_string());
    #[cfg(target_os = "macos")]
    {
        // SAFETY: a plain libc call with integer arguments and no pointers.
        let rc = unsafe {
            setiopolicy_np(
                IOPOL_TYPE_VFS_MATERIALIZE_DATALESS_FILES,
                IOPOL_SCOPE_THREAD,
                IOPOL_MATERIALIZE_DATALESS_FILES_ON,
            )
        };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// Whether the calling thread may materialize dataless files (macOS only).
pub fn materialize_allowed_on_this_thread() -> bool {
    #[cfg(target_os = "macos")]
    {
        // SAFETY: a plain libc call with integer arguments and no pointers.
        let policy = unsafe {
            getiopolicy_np(
                IOPOL_TYPE_VFS_MATERIALIZE_DATALESS_FILES,
                IOPOL_SCOPE_THREAD,
            )
        };
        policy == IOPOL_MATERIALIZE_DATALESS_FILES_ON
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

/// Read `path` to the end and discard the bytes; returns the bytes read.
///
/// Why: reading the whole file is what makes the provider download it.
/// Test: `drain_file_reads_every_byte`.
pub fn drain_file(path: &Path) -> io::Result<u64> {
    let mut file = std::fs::File::open(path)?;
    io::copy(&mut file, &mut io::sink())
}

/// Free bytes available to this user on the volume holding `path`.
///
/// Test: `free_bytes_reports_the_volume`.
pub fn free_bytes(path: &Path) -> io::Result<u64> {
    let stat = nix::sys::statvfs::statvfs(path).map_err(io::Error::from)?;
    #[allow(clippy::unnecessary_cast)]
    Ok((stat.blocks_available() as u64).saturating_mul(stat.fragment_size() as u64))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drain_file_reads_every_byte() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("a.md");
        std::fs::write(&file, vec![b'x'; 70_000]).expect("write");
        assert_eq!(drain_file(&file).expect("drain"), 70_000);
    }

    #[test]
    fn free_bytes_reports_the_volume() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert!(free_bytes(dir.path()).expect("statvfs") > 0);
    }
}
