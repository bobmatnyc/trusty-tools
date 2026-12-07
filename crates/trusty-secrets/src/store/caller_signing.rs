//! Whether this process carries a Developer ID signature (#12479).
//!
//! Why: macOS pins a new Keychain item's access control to the creating
//! binary's designated requirement. A Developer ID binary's requirement names
//! its identifier and team, so it survives `tctl upgrade`; an ad-hoc binary's
//! requirement is its cdhash, which every rebuild changes. Re-pinning an item
//! from an ad-hoc binary only pins it to another cdhash.
//! What: [`current`] asks the Security framework whether this running code
//! satisfies the Developer ID requirement, in process, with no `codesign`
//! child and no Keychain call. Off macOS every process is ad-hoc.
//! Test: `repin_by_an_ad_hoc_binary_rewrites_nothing_and_says_why` (through
//! the fake's [`super::vault_blob::ItemStore::signing`]); the OS answer is
//! the on-device check in #12479.

/// How this process is signed, as far as a Keychain ACL can tell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CallerSigning {
    /// Developer ID: a new item trusts the designated requirement.
    // #12479: only macOS `current()` and the test fake build this; off macOS
    // a non-test build never does, and the migrate match still names it.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    Designated,
    /// Ad-hoc or unsigned: a new item trusts this build's cdhash. Carries
    /// the fixed reason a migrate reports.
    AdHoc(&'static str),
}

/// Why an ad-hoc binary does not re-pin.
pub(crate) const AD_HOC_REASON: &str = "this trusty-secrets binary has no Developer ID \
     signature, so a rewritten Keychain item would trust this build only; run `tctl install` \
     to sign it, then `tm secrets migrate` again";

/// The Developer ID requirement: an Apple-anchored chain whose intermediate
/// is the Developer ID CA and whose leaf is a Developer ID Application cert.
#[cfg(target_os = "macos")]
const DEVELOPER_ID: &str = "anchor apple generic and certificate 1[field.1.2.840.113635.100.6.2.6] \
     exists and certificate leaf[field.1.2.840.113635.100.6.1.13] exists";

/// This process's signing; any Security framework failure reads as ad-hoc,
/// which only skips the re-pin.
#[cfg(target_os = "macos")]
pub(crate) fn current() -> CallerSigning {
    use security_framework::os::macos::code_signing::{Flags, SecCode, SecRequirement};
    let signed = DEVELOPER_ID
        .parse::<SecRequirement>()
        .and_then(|requirement| {
            SecCode::for_self(Flags::NONE)?.check_validity(Flags::NONE, &requirement)
        })
        .is_ok();
    if signed {
        CallerSigning::Designated
    } else {
        CallerSigning::AdHoc(AD_HOC_REASON)
    }
}

/// Off macOS there is no Keychain ACL to pin.
#[cfg(not(target_os = "macos"))]
pub(crate) fn current() -> CallerSigning {
    CallerSigning::AdHoc(AD_HOC_REASON)
}
