//! Credential redaction and the 8 KiB prompt-excerpt cap (design §3).
//!
//! Why: an event stores a prompt excerpt, and a brief can quote a credential.
//! The design text points at the `pm_guard_secret_*` detectors in trusty-mpm;
//! depending on trusty-mpm from here would create a cycle once trusty-mpm
//! depends on this crate, so the guard carries its own detector set (#10892,
//! PM ruling). #12739 moved that set, unchanged, into
//! `trusty_common::credentials::shape_redact` so trusty-mpm's archive can use
//! it without depending on this unpublished crate; [`redact`] and
//! [`Redacted`] are re-exported from there.
//! What: [`redact`] replaces each credential shape with `[REDACTED:<kind>]`;
//! [`excerpt`] redacts, then caps the result on a char boundary.
//! Test: `each_detector_redacts_its_shape`, `excerpt_is_capped_after_redaction`.

// #12739: the detectors moved to trusty-common; same patterns, same order.
pub use trusty_common::credentials::shape_redact::{Redacted, redact};

/// Maximum stored excerpt length in bytes, measured after redaction.
pub const EXCERPT_MAX_BYTES: usize = 8 * 1024;

/// A stored prompt excerpt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Excerpt {
    /// Redacted text, at most [`EXCERPT_MAX_BYTES`] bytes.
    pub text: String,
    /// True when the redacted text was cut.
    pub truncated: bool,
    /// True when any detector matched.
    pub redacted: bool,
}

/// Redacts `prompt`, then caps it at [`EXCERPT_MAX_BYTES`] on a char boundary.
///
/// Why: capping first could cut a credential in half and leave a prefix the
/// detectors no longer recognise.
/// Test: `excerpt_is_capped_after_redaction`, `excerpt_cap_respects_char_boundary`.
pub fn excerpt(prompt: &str) -> Excerpt {
    let Redacted { text, redacted } = redact(prompt);
    Excerpt {
        truncated: text.len() > EXCERPT_MAX_BYTES,
        text: cap_bytes(&text, EXCERPT_MAX_BYTES).to_owned(),
        redacted,
    }
}

/// Cuts `text` to at most `max` bytes on a char boundary.
pub(crate) fn cap_bytes(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut cut = max;
    while !text.is_char_boundary(cut) {
        cut -= 1;
    }
    &text[..cut]
}
