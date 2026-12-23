//! The `archive:` config section and its resolution (#12739).
//!
//! Why: `tm archive run` uploads Claude transcripts and the trusty-memory
//! prompt log to one S3 bucket through one named AWS profile. A run with no
//! bucket or no profile has nowhere to go, and it must fail loudly rather than
//! report success having uploaded nothing.
//! What: [`ArchiveConfig`] is the on-disk shape; [`resolve_archive`] turns it
//! into a [`ResolvedArchive`] (a parsed `s3://` destination, the ledger path,
//! the minimum file age) or an [`ArchiveConfigError`].
//! Test: `archive_config_tests.rs`.
//!
//! ```yaml
//! archive:
//!   bucket: my-archive-bucket
//!   prefix: ""                 # optional key prefix above `v1/`
//!   aws_profile: trusty-archive
//!   ledger_path: <prompt-log dir>/.archive-ledger.jsonl   # optional; no other value
//!   min_age_days: 1            # optional
//! ```

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use trusty_common::log_drain::DestinationUri;

/// Default minimum file age, in days, before a file is archived.
pub const DEFAULT_MIN_AGE_DAYS: u32 = 1;

/// Ledger file name inside the prompt-log directory.
///
/// Must equal `trusty_memory::prompt_log::ARCHIVE_LEDGER_FILENAME`: the
/// prompt-log prune reads the ledger only at this name in its own directory.
/// trusty-mpm does not depend on trusty-memory in a default build, so the name
/// is restated here.
pub const LEDGER_FILENAME: &str = ".archive-ledger.jsonl";

/// The `archive:` section of `~/.trusty-tools/trusty-mpm/config.yaml`.
///
/// Why: the bucket, key prefix and AWS profile are per-machine operator
/// choices, set once and read by an unattended daily job.
/// What: every field optional on disk; [`resolve_archive`] supplies defaults
/// and refuses a missing bucket or profile.
/// Test: `archive_section_round_trips`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ArchiveConfig {
    /// S3 bucket name. Required.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bucket: Option<String>,
    /// Key prefix above `v1/`. Default: none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix: Option<String>,
    /// Named profile in `~/.aws/config` the upload signs with. Required.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aws_profile: Option<String>,
    /// Ledger path. Only `<prompt-log dir>/.archive-ledger.jsonl` is accepted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ledger_path: Option<PathBuf>,
    /// Minimum file age in days. Default: [`DEFAULT_MIN_AGE_DAYS`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_age_days: Option<u32>,
}

/// A runnable archive configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedArchive {
    /// The parsed `s3://bucket/prefix?profile=…` destination.
    pub destination: DestinationUri,
    /// Display form of the destination, for the run summary.
    pub destination_display: String,
    /// The key prefix, `/`-trimmed, possibly empty.
    pub prefix: String,
    /// Where confirmed uploads are recorded.
    pub ledger_path: PathBuf,
    /// Minimum file age in days.
    pub min_age_days: u32,
}

/// Why an `archive:` section cannot run.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[non_exhaustive]
pub enum ArchiveConfigError {
    /// No `archive.bucket`.
    #[error(
        "archive.bucket is not set in trusty-mpm's config.yaml \
         (`<config dir>/.trusty-tools/trusty-mpm/config.yaml`); \
         `tm archive run` has nowhere to upload"
    )]
    MissingBucket,
    /// No `archive.aws_profile`.
    #[error(
        "archive.aws_profile is not set in trusty-mpm's config.yaml \
         (`<config dir>/.trusty-tools/trusty-mpm/config.yaml`); \
         `tm archive run` signs only with a named profile"
    )]
    MissingProfile,
    /// A value that cannot be part of an `s3://` URI.
    #[error("archive.{field} `{value}` contains a character not allowed there (`/?&=#` or space)")]
    BadValue {
        /// Which key.
        field: &'static str,
        /// The value as written.
        value: String,
    },
    /// `archive.min_age_days: 0`.
    #[error("archive.min_age_days must be at least 1")]
    ZeroMinAge,
    /// `archive.ledger_path` names a place trusty-memory never reads.
    #[error(
        "archive.ledger_path is {}, but trusty-memory reads the ledger only at {}; \
         remove the key or set it to that path",
        configured.display(),
        expected.display()
    )]
    LedgerPathNotDefault {
        /// The path as configured, `~` expanded.
        configured: PathBuf,
        /// `<prompt-log dir>/.archive-ledger.jsonl`.
        expected: PathBuf,
    },
    /// The assembled URI did not parse.
    #[error("archive destination did not parse: {0}")]
    Uri(String),
}

/// Resolve the `archive:` section into a runnable plan.
///
/// Why: one place decides defaults and refusals, so the CLI and its tests
/// cannot disagree.
/// What: requires `bucket` and `aws_profile`; trims `prefix` of `/`; fixes
/// `ledger_path` at `<prompt_log_dir>/.archive-ledger.jsonl` (a configured
/// value, `~` expanded against `home`, must equal it) and defaults
/// `min_age_days` to 1. Builds and parses
/// `s3://<bucket>[/<prefix>]?profile=<profile>`.
/// Test: `missing_bucket_is_refused`, `missing_profile_is_refused`,
/// `defaults_fill_the_ledger_and_age`, `uri_hostile_values_are_refused`,
/// `non_default_ledger_path_is_refused`.
///
/// # Errors
/// [`ArchiveConfigError`] naming the first problem found.
pub fn resolve_archive(
    section: Option<&ArchiveConfig>,
    prompt_log_dir: &Path,
    home: Option<&Path>,
) -> Result<ResolvedArchive, ArchiveConfigError> {
    let empty = ArchiveConfig::default();
    let section = section.unwrap_or(&empty);
    let bucket = non_empty(section.bucket.as_deref()).ok_or(ArchiveConfigError::MissingBucket)?;
    let profile =
        non_empty(section.aws_profile.as_deref()).ok_or(ArchiveConfigError::MissingProfile)?;
    check_value("bucket", bucket, "/?&=# ")?;
    check_value("aws_profile", profile, "/?&=# ")?;
    let prefix = section
        .prefix
        .as_deref()
        .unwrap_or("")
        .trim()
        .trim_matches('/')
        .to_string();
    check_value("prefix", &prefix, "?&=# ")?;
    let min_age_days = section.min_age_days.unwrap_or(DEFAULT_MIN_AGE_DAYS);
    if min_age_days == 0 {
        return Err(ArchiveConfigError::ZeroMinAge);
    }
    // #12739: trusty-memory reads the ledger only at its default place, so a
    // ledger written anywhere else would block every prompt-log prune.
    let ledger_path = prompt_log_dir.join(LEDGER_FILENAME);
    if let Some(p) = &section.ledger_path {
        let configured = expand_tilde(p, home);
        if configured != ledger_path {
            return Err(ArchiveConfigError::LedgerPathNotDefault {
                configured,
                expected: ledger_path,
            });
        }
    }
    let path_part = if prefix.is_empty() {
        bucket.to_string()
    } else {
        format!("{bucket}/{prefix}")
    };
    let uri = format!("s3://{path_part}?profile={profile}");
    let destination =
        DestinationUri::parse(&uri).map_err(|e| ArchiveConfigError::Uri(e.to_string()))?;
    Ok(ResolvedArchive {
        destination,
        destination_display: format!("s3://{path_part} (profile {profile})"),
        prefix,
        ledger_path,
        min_age_days,
    })
}

/// The trimmed value, or `None` when absent or blank.
fn non_empty(v: Option<&str>) -> Option<&str> {
    v.map(str::trim).filter(|s| !s.is_empty())
}

/// Refuse a value carrying any of `forbidden`.
fn check_value(
    field: &'static str,
    value: &str,
    forbidden: &str,
) -> Result<(), ArchiveConfigError> {
    if value.chars().any(|c| forbidden.contains(c)) {
        return Err(ArchiveConfigError::BadValue {
            field,
            value: value.to_string(),
        });
    }
    Ok(())
}

/// Expand a leading `~/` against `home`; any other path is returned as-is.
fn expand_tilde(path: &Path, home: Option<&Path>) -> PathBuf {
    match (path.strip_prefix("~"), home) {
        (Ok(rest), Some(home)) => home.join(rest),
        _ => path.to_path_buf(),
    }
}

#[cfg(test)]
#[path = "archive_config_tests.rs"]
mod tests;
