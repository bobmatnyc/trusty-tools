//! Cloud-only (dataless) file detection.
//!
//! Why (#13137): a folder synced by a cloud-storage provider on macOS holds
//! placeholder files whose content lives only in the cloud. Opening or reading
//! one makes the provider download it, which can stall for a long time and
//! pulls data the user never asked to fetch. The indexer must skip them.
//! What: [`is_dataless_flags`] tests the `SF_DATALESS` bit of `st_flags`;
//! [`is_dataless`] reads it from metadata the caller already has, so the check
//! costs no extra syscall. Off macOS no file is dataless.
//! Test: `dataless_flag_bit_is_detected`, `ordinary_file_is_not_dataless`.

/// `SF_DATALESS` from `<sys/stat.h>`: the file's content is not on this disk.
pub const SF_DATALESS: u32 = 0x4000_0000;

/// Whether a raw `st_flags` value marks the file dataless.
pub fn is_dataless_flags(flags: u32) -> bool {
    flags & SF_DATALESS != 0
}

/// Test seam: files (by device and inode) that [`is_dataless`] reports as
/// dataless, since a test cannot make the OS evict a file.
#[cfg(test)]
static TEST_DATALESS: std::sync::Mutex<Vec<(u64, u64)>> = std::sync::Mutex::new(Vec::new());

/// Test seam: make [`is_dataless`] report `path` as dataless until the
/// returned guard drops. Process-wide, keyed by device and inode, so a stat on
/// any thread sees it; the guard removes the mark so an inode the OS reuses
/// for a later test's file never reads as dataless.
#[cfg(test)]
#[must_use = "the mark is removed when the guard drops"]
pub(crate) fn mark_dataless_for_test(path: &std::path::Path) -> DatalessMark {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::metadata(path).expect("stat the file to mark");
    let key = (meta.dev(), meta.ino());
    TEST_DATALESS
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .push(key);
    DatalessMark(key)
}

/// Test seam (#13170): clear `path`'s mark early, as a download would.
#[cfg(test)]
pub(crate) fn unmark_for_test(path: &std::path::Path) {
    use std::os::unix::fs::MetadataExt;
    if let Ok(meta) = std::fs::metadata(path) {
        let key = (meta.dev(), meta.ino());
        TEST_DATALESS
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .retain(|k| *k != key);
    }
}

/// Guard from [`mark_dataless_for_test`]; dropping it clears the mark.
#[cfg(test)]
pub(crate) struct DatalessMark((u64, u64));

#[cfg(test)]
impl Drop for DatalessMark {
    fn drop(&mut self) {
        let mut marks = TEST_DATALESS.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(i) = marks.iter().position(|k| *k == self.0) {
            marks.swap_remove(i);
        }
    }
}

#[cfg(test)]
mod mark_tests {
    /// The mark ends with its guard, so a reused inode is not dataless.
    #[test]
    fn dataless_mark_clears_when_its_guard_drops() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("f.txt");
        std::fs::write(&file, "x").expect("write");
        let meta = || std::fs::metadata(&file).expect("stat");
        let mark = super::mark_dataless_for_test(&file);
        assert!(super::is_dataless(&meta()));
        drop(mark);
        assert!(!super::is_dataless(&meta()), "the mark outlived its guard");
    }
}

/// Whether `meta` describes a dataless (cloud-only) file. Never opens the file.
pub fn is_dataless(meta: &std::fs::Metadata) -> bool {
    #[cfg(test)]
    {
        use std::os::unix::fs::MetadataExt;
        let key = (meta.dev(), meta.ino());
        if TEST_DATALESS
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .contains(&key)
        {
            return true;
        }
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::macos::fs::MetadataExt;
        is_dataless_flags(meta.st_flags())
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = meta;
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dataless_flag_bit_is_detected() {
        assert!(is_dataless_flags(SF_DATALESS));
        // UF_HIDDEN | SF_DATALESS: other bits do not mask it.
        assert!(is_dataless_flags(0x8000 | SF_DATALESS));
        assert!(!is_dataless_flags(0));
        assert!(!is_dataless_flags(0x8000));
    }

    #[test]
    fn ordinary_file_is_not_dataless() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("a.rs");
        std::fs::write(&file, "fn a() {}").expect("write");
        let meta = std::fs::metadata(&file).expect("stat");
        assert!(!is_dataless(&meta));
    }
}
