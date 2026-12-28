//! The one door to usearch's `Index::view(path)` (#14484).
//!
//! Why: when usearch 2.25.2 cannot open or map the file, its
//! `memory_mapped_file_t` closes descriptor 0 of this process, whoever owns it.
//! What: [`view_snapshot`] refuses a file that cannot be opened or mapped
//! before usearch sees it.
//! Test: `super::fd0_14484_tests`.

use std::io;

use anyhow::Result;
use usearch::Index;

/// Map the snapshot at `path` into `index`, or return why it cannot be opened.
///
/// Why: see the module doc.
/// What: a refused file leaves `index` untouched, and `emptied` does not run.
/// When usearch itself fails (a corrupt file), `index` is empty and `emptied`
/// runs, so the caller can settle that state (#14338).
/// Precondition: the caller holds the write lock of `index`.
/// Test: `super::fd0_14484_tests::a_failed_demotion_keeps_descriptor_0`,
/// `super::fd0_14484_tests::a_failed_load_keeps_descriptor_0`,
/// `super::fd0_14484_tests::a_failed_adoption_keeps_descriptor_0`,
/// `super::lost_graph_14338_tests::a_refused_snapshot_never_marks_an_empty_graph_lost`.
pub(super) fn view_snapshot(index: &Index, path: &str, emptied: impl FnOnce()) -> Result<()> {
    // #14484: a gap remains: usearch's own open or mapping can still fail after this check.
    check_openable(path)?;
    index.view(path).inspect_err(|_| emptied())?;
    Ok(())
}

/// `Ok` when `path` is a regular file with content that opens for reading.
fn check_openable(path: &str) -> io::Result<()> {
    // Before the open, because opening a FIFO blocks.
    let meta = std::fs::metadata(path)?;
    if !meta.is_file() {
        return Err(io::Error::other("not a regular file"));
    }
    if meta.len() == 0 {
        return Err(io::Error::other("the file is empty"));
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    // usearch's own flag: Linux refuses it on a file of another user.
    #[cfg(target_os = "linux")]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NOATIME);
    options.open(path).map(drop)
}
