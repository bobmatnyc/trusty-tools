//! A resolved release whose archive for this host could not be fetched (#12278).
//!
//! Why: a prebuilt fallback had one shape for "no release exists" and "the
//! release exists but its archive for this target is missing or unreachable".
//! For an optional member both then rendered as "skipped (optional, no
//! prebuilt for this platform)" and the install exited 0, so a release that
//! shipped without its archive went unnoticed. The second case names a real
//! file, so it travels as a typed fact the install loop can act on.
//! What: the crate, version, archive filename and URL, plus the download error.
//! Its `Display` names the archive and is the operator-facing message.
//! Test: `summarizer_release_tests::a_resolved_release_with_no_archive_names_the_archive`.

/// The archive a resolved release should carry for this host was not fetched.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArchiveUnavailable {
    /// The crate whose archive was requested.
    pub crate_name: String,
    /// The release version that resolved.
    pub version: String,
    /// The archive filename, `<crate>-<version>-<suffix>.tar.gz`.
    pub archive: String,
    /// The URL the archive was requested from.
    pub url: String,
    /// The download error, as text.
    pub cause: String,
}

impl std::fmt::Display for ArchiveUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self {
            crate_name,
            version,
            archive,
            url,
            cause,
        } = self;
        write!(
            f,
            "release archive {archive} for {crate_name} {version} could not be fetched \
             from {url} ({cause}), and the cargo install fallback did not install it"
        )
    }
}

impl std::error::Error for ArchiveUnavailable {}
