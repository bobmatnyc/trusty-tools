//! The temp root the admin presence test seam trusts (#14843).
//!
//! Why: the seam grants `granted` only for a data dir under the per-user temp
//! root it reads itself (`confstr(_CS_DARWIN_USER_TEMP_DIR)` on macOS, `/tmp`
//! elsewhere), never under `TMPDIR`. `tempfile::tempdir()` follows `TMPDIR`,
//! which a sandbox or the build host may point elsewhere, so the admin tests
//! build their data dirs here. This is the tests' own copy of the rule, an
//! oracle independent of `commands::admin_presence`.
//! What: [`seam_root`] is that root, canonical; [`tempdir`] a fresh temp dir
//! under it.
//! Test: `the_seam_grants_only_for_a_data_dir_inside_temp`,
//! `admin_binary_refuses_without_presence_and_writes_nothing`.

use std::path::PathBuf;

/// The canonical temp root the seam trusts.
pub fn seam_root() -> PathBuf {
    os_root().canonicalize().expect("canonical seam root")
}

#[cfg(target_os = "macos")]
fn os_root() -> PathBuf {
    use std::os::unix::ffi::OsStringExt;
    let name = libc::_CS_DARWIN_USER_TEMP_DIR;
    // SAFETY: a null buffer of length 0 asks confstr for the size only.
    let len = unsafe { libc::confstr(name, std::ptr::null_mut(), 0) };
    assert!(len > 0, "confstr size");
    let mut buf = vec![0u8; len];
    // SAFETY: `buf` is writable for `len` bytes.
    let got = unsafe { libc::confstr(name, buf.as_mut_ptr().cast(), len) };
    assert!(got > 0 && got <= len, "confstr read");
    buf.truncate(got - 1);
    PathBuf::from(std::ffi::OsString::from_vec(buf))
}

#[cfg(not(target_os = "macos"))]
fn os_root() -> PathBuf {
    PathBuf::from("/tmp")
}

/// A fresh temp dir under [`seam_root`], whatever `TMPDIR` says.
pub fn tempdir() -> std::io::Result<tempfile::TempDir> {
    tempfile::Builder::new()
        .prefix("tm-admin-")
        .tempdir_in(seam_root())
}
