//! One directory's listing for the size index (#6926, #12218).
//!
//! Why: split out of `size_index.rs` to keep it under the 500-SLOC cap
//! (#13915); the walk itself stays there.
//! What: [`sum_entries`] reads one directory's direct file bytes and child
//! names, bounded by a deadline.
//! Test: `a_symlink_is_neither_followed_nor_counted`,
//! `the_budget_binds_inside_one_large_directory`.

use std::ffi::OsStr;
use std::time::Instant;

/// Entries listed inside ONE directory between two clock reads.
///
/// Why (#12218): the per-directory check alone cannot stop a walk that is
/// inside one huge directory — a shared `target/debug/deps` held 584,263
/// entries, and `tm doctor`'s 2-second size budget ran for over 70 seconds.
/// 64 entry stats cost well under a millisecond, so this is the overshoot.
const ENTRY_CHECK_INTERVAL: usize = 64;

/// What one directory's listing found, and whether the deadline cut it.
pub(super) struct Listing {
    /// Sum of the direct regular-file lengths counted.
    pub(super) own_bytes: u64,
    /// Child directory names counted.
    pub(super) children: Vec<Box<OsStr>>,
    /// The deadline stopped the listing, so both fields are a lower bound.
    pub(super) cut: bool,
}

/// One directory's direct file bytes and its child directories.
///
/// What: entry types come from `DirEntry::file_type`, which does not traverse a
/// symlink, and a symlink is skipped outright — neither counted as a file nor
/// descended into as a directory. That is what keeps a link pointing out of a
/// worktree from inflating the figure or looping. The clock is read every
/// [`ENTRY_CHECK_INTERVAL`] entries; past `deadline` the listing stops and
/// reports [`Listing::cut`]. `None` means no deadline.
/// Test: `a_symlink_is_neither_followed_nor_counted`,
/// `the_budget_binds_inside_one_large_directory`.
pub(super) fn sum_entries(entries: std::fs::ReadDir, deadline: Option<Instant>) -> Listing {
    let mut own_bytes = 0u64;
    let mut children = Vec::new();
    for (seen, entry) in entries.flatten().enumerate() {
        // #12218: bound the walk inside one directory, not only between two.
        if let Some(deadline) = deadline
            && seen.is_multiple_of(ENTRY_CHECK_INTERVAL)
            && Instant::now() >= deadline
        {
            children.shrink_to_fit();
            return Listing {
                own_bytes,
                children,
                cut: true,
            };
        }
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_symlink() {
            continue;
        }
        if file_type.is_dir() {
            children.push(entry.file_name().into_boxed_os_str());
        } else if file_type.is_file()
            && let Ok(md) = entry.metadata()
        {
            own_bytes = own_bytes.saturating_add(md.len());
        }
    }
    children.shrink_to_fit();
    Listing {
        own_bytes,
        children,
        cut: false,
    }
}
