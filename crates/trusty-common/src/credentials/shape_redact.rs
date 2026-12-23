//! Credential-shape redaction: replace anything that looks like a secret.
//!
//! Why: [`super::scrub_secrets`] removes secret VALUES the process knows. Text
//! from outside the process — a prompt, a transcript — can quote a credential
//! nobody registered, so it needs a detector by shape. The detector set began
//! in `trusty-delegation-guard` (#10892); #12739 moved it here so `trusty-mpm`
//! can redact archive uploads without depending on an unpublished crate. The
//! guard re-exports [`redact`] and [`Redacted`], so its behaviour is unchanged.
//! What: a fixed list of credential-shape patterns, each replaced by
//! `[REDACTED:<kind>]`.
//! Test: `every_detector_pattern_compiles` (this file); per-detector coverage
//! in `trusty-delegation-guard`'s `tests/redaction.rs`
//! (`each_detector_redacts_its_shape`) and trusty-mpm's
//! `core::archive::body_tests::seeded_secret_never_reaches_the_body`.

use std::sync::LazyLock;

use regex::Regex;

/// (kind, pattern). Order matters: specific vendor shapes run before the
/// generic `key=value` and bearer forms so the label names the vendor.
const DETECTORS: &[(&str, &str)] = &[
    (
        "private_key",
        r"-----BEGIN [A-Z ]*PRIVATE KEY-----[\s\S]*?(?:-----END [A-Z ]*PRIVATE KEY-----|\z)",
    ),
    ("aws_access_key", r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b"),
    ("github_token", r"\bgh[pousr]_[A-Za-z0-9]{30,}"),
    ("github_pat", r"\bgithub_pat_[A-Za-z0-9_]{22,}"),
    ("anthropic_key", r"\bsk-ant-[A-Za-z0-9_\-]{20,}"),
    ("sk_key", r"\bsk-[A-Za-z0-9_\-]{20,}"),
    ("slack_token", r"\bxox[abposr]-[A-Za-z0-9\-]{10,}"),
    (
        "jwt",
        r"\beyJ[A-Za-z0-9_\-]{8,}\.[A-Za-z0-9_\-]{8,}\.[A-Za-z0-9_\-]{8,}",
    ),
    ("bearer", r"(?i)\bbearer\s+[A-Za-z0-9._~+/\-]{16,}=*"),
    // #10892: the key may sit inside an `_`-joined name (`API_TOKEN`,
    // `AWS_SECRET_ACCESS_KEY`) and may be JSON-quoted (`"password": "..."`).
    // An `=` or `:` must follow, so prose like "the token budget" is untouched.
    (
        "assignment",
        r#"(?i)["']?\b[A-Za-z0-9_]*(?:api[_-]?key|secret|token|password|passwd)[A-Za-z0-9_]*["']?\s*[:=]\s*["']?[^\s"']{8,}"#,
    ),
];

static COMPILED: LazyLock<Vec<(&'static str, Regex)>> = LazyLock::new(|| {
    DETECTORS
        .iter()
        // Literal patterns, compiled once; `every_detector_pattern_compiles`
        // pins that each one is valid.
        .map(|(kind, pat)| (*kind, Regex::new(pat).expect("static detector pattern")))
        .collect()
});

/// Result of redacting one text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Redacted {
    /// The text with every credential shape replaced.
    pub text: String,
    /// True when any detector matched.
    pub redacted: bool,
}

/// Replaces every credential shape in `input` with `[REDACTED:<kind>]`.
///
/// Test: `redacts_a_shape_and_leaves_clean_text`; every detector is covered
/// by trusty-delegation-guard's `tests/redaction.rs`.
pub fn redact(input: &str) -> Redacted {
    let mut text = input.to_owned();
    let mut redacted = false;
    for (kind, re) in COMPILED.iter() {
        if re.is_match(&text) {
            redacted = true;
            text = re
                .replace_all(&text, format!("[REDACTED:{kind}]").as_str())
                .into_owned();
        }
    }
    Redacted { text, redacted }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_detector_pattern_compiles() {
        for (kind, pat) in DETECTORS {
            assert!(Regex::new(pat).is_ok(), "{kind} pattern must compile");
        }
        assert_eq!(COMPILED.len(), DETECTORS.len());
    }

    #[test]
    fn redacts_a_shape_and_leaves_clean_text() {
        // Split so no secret scanner matches the source literal.
        let hit = redact(concat!("key AKIA", "ABCDEFGHIJKLMNOP here"));
        assert_eq!(hit.text, "key [REDACTED:aws_access_key] here");
        assert!(hit.redacted);
        let clean = redact("the token budget is fine");
        assert_eq!(clean.text, "the token budget is fine");
        assert!(!clean.redacted);
    }
}
