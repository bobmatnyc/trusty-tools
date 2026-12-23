//! The one conditional Full Disk Access notice (#12587).
//!
//! Why: trusty-search needs macOS Full Disk Access only to read an index root
//! on an external or network volume; it refuses the TCC-protected home folders
//! as roots. Registration, warm boot and `/health` name Full Disk Access from
//! this one place, and only for such a root.
//! What: [`FDA_NOTICE`], the root test [`is_external_root`], the per-root
//! [`fda_notice_for_root`] and [`attach_notice`], which adds the notice to a
//! registration answer.
//! Test: `attach_notice_adds_the_notice_only_for_an_external_root`.

use std::path::Path;

/// The notice text: one line, the external-volume condition, no grant steps.
///
/// Same wording as the `tctl install` line (`fda_guidance`, #12587).
pub const FDA_NOTICE: &str = "macOS Full Disk Access is needed only for index roots on \
     external or network volumes; if such an index fails with a permission error after an \
     update, see docs/reference/release-workflow.md#one-time-fda-grant-after-first-signed-install";

/// The JSON key a registration answer carries the notice under.
pub const FDA_NOTICE_KEY: &str = "fda_notice";

/// Whether `root` is on an external or network volume.
///
/// Why: the Full Disk Access notice and the warm-boot external-skip count both
/// key off this. `/health` reads it on every poll, so it must never touch the
/// filesystem: a stalled mount would block the poll (#1006).
/// What: a path-prefix test for `/Volumes`, the macOS mount point for USB,
/// Thunderbolt and network volumes. Callers pass a canonical root —
/// registration canonicalizes before it asks, and persisted roots are stored
/// canonical — so a symlink into `/Volumes` is already resolved. Unlike
/// `scan::is_likely_external_volume` it does not canonicalize.
/// Test: `attach_notice_adds_the_notice_only_for_an_external_root`,
/// `health_counts_only_external_probe_skips_as_external`.
pub fn is_external_root(root: &Path) -> bool {
    root.starts_with("/Volumes") || test_seam::is_forced(root)
}

/// The notice for `root`, or `None` when the root is on the boot volume.
pub fn fda_notice_for_root(root: &Path) -> Option<&'static str> {
    is_external_root(root).then_some(FDA_NOTICE)
}

/// Add `fda_notice` to a registration answer whose root is external.
///
/// Why (#12587 AC3): registering a root on an external or network volume is
/// the one registration that may need Full Disk Access; the caller learns it
/// from the answer, and the CLI and MCP tool pass it on.
/// What: inserts `"fda_notice": FDA_NOTICE` into `body` when
/// [`is_external_root`] holds for `root`; otherwise leaves `body` unchanged.
/// Test: `attach_notice_adds_the_notice_only_for_an_external_root`,
/// `mcp_create_index_carries_the_fda_notice_for_an_external_root`,
/// `mcp_create_index_carries_no_fda_notice_for_a_local_root`.
pub fn attach_notice(root: &Path, body: &mut serde_json::Value) {
    if let (Some(notice), Some(map)) = (fda_notice_for_root(root), body.as_object_mut()) {
        map.insert(FDA_NOTICE_KEY.into(), serde_json::json!(notice));
    }
}

/// Test seam: treat chosen roots as external (#12587).
///
/// Why: a registration test needs a real, allowlisted directory, and no
/// `/Volumes` directory exists on a Linux test host. The seam lets the
/// end-to-end registration tests mark a local root as external.
/// What: compiled only under `cfg(test)`; every other build answers `false`.
#[cfg(test)]
pub(crate) mod test_seam {
    use std::path::{Path, PathBuf};
    use std::sync::{Mutex, PoisonError};

    static FORCED: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

    /// Treat `root` and everything under it as external until dropped.
    pub(crate) struct ForceExternal(PathBuf);

    impl ForceExternal {
        pub(crate) fn root(root: &Path) -> Self {
            FORCED
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(root.to_path_buf());
            Self(root.to_path_buf())
        }
    }

    impl Drop for ForceExternal {
        fn drop(&mut self) {
            FORCED
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .retain(|p| p != &self.0);
        }
    }

    pub(super) fn is_forced(root: &Path) -> bool {
        FORCED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .any(|p| root.starts_with(p))
    }
}

#[cfg(not(test))]
mod test_seam {
    pub(super) fn is_forced(_root: &std::path::Path) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #12587 AC3: a `/Volumes` root gains the one-line notice, naming the
    /// external-volume condition and no grant steps; a local root gains none.
    /// Test: this function IS the test.
    #[test]
    fn attach_notice_adds_the_notice_only_for_an_external_root() {
        let mut external = serde_json::json!({ "id": "ext", "created": true });
        attach_notice(Path::new("/Volumes/ExternalSSD/project"), &mut external);
        let notice = external[FDA_NOTICE_KEY].as_str().unwrap_or_default();
        assert!(notice.contains("Full Disk Access"), "{external}");
        assert!(notice.contains("external or network volumes"), "{external}");
        assert!(!notice.contains('\n'), "one line: {notice}");
        for step in ["System Settings", "re-grant", "cdhash", "other apps"] {
            assert!(!notice.contains(step), "no `{step}` in: {notice}");
        }

        let mut local = serde_json::json!({ "id": "local", "created": true });
        attach_notice(Path::new("/srv/projects/local-12587"), &mut local);
        assert!(local.get(FDA_NOTICE_KEY).is_none(), "{local}");
    }
}
