//! Why a prebuilt fallback is a defect rather than "no prebuilt" (#12262).
//!
//! Why: an optional member whose prebuilt and cargo paths both fail is skipped
//! with exit 0. That is right when no release is published, and wrong when the
//! release list could not be fetched (403 rate limit, 5xx, network fault, bad
//! JSON) or a resolved release lacks its archive (#12278): both hide a real
//! fault behind a green run. The install loop needs the fact typed, not text.
//! What: [`PrebuiltFailure`] carried by [`super::Outcome::Fallback`];
//! [`ReleaseListUnavailable`] is the release-list arm.
//! Test: `commands::install::tests::a_release_list_403_fails_the_install_naming_it`.

use super::ArchiveUnavailable;

/// The fault behind a prebuilt fallback that must not read as "no release".
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum PrebuiltFailure {
    /// The release list could not be fetched or parsed.
    ReleaseList(ReleaseListUnavailable),
    /// A release resolved, but its archive for this host was not fetched.
    Archive(ArchiveUnavailable),
}

/// The GitHub release list could not be fetched or parsed (#12262).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseListUnavailable {
    /// The crate whose release was being resolved.
    pub crate_name: String,
    /// The release-list URL.
    pub url: String,
    /// The fetch error with its full chain, e.g. the HTTP status.
    pub cause: String,
}

impl std::fmt::Display for ReleaseListUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self {
            crate_name,
            url,
            cause,
        } = self;
        write!(
            f,
            "the release list for {crate_name} could not be fetched from {url} ({cause}), \
             and the cargo install fallback did not install it"
        )
    }
}

impl std::error::Error for ReleaseListUnavailable {}
