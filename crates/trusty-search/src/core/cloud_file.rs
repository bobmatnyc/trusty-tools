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

/// Whether `meta` describes a dataless (cloud-only) file. Never opens the file.
pub fn is_dataless(meta: &std::fs::Metadata) -> bool {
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
