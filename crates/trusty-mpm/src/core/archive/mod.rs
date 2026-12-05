//! `tm archive run`: copy closed transcripts and prompt logs to object storage (#12739).
//!
//! Why: Claude Code transcripts and the trusty-memory prompt log are the only
//! record of prompts and responses, and both live on one disk. The archive
//! copies them to S3 — text only, credentials removed — and records each
//! confirmed upload in a ledger, which is what lets trusty-memory prune its
//! prompt log without losing anything.
//! What: [`run`] discovers closed files ([`sources::discover`]), builds each
//! upload body ([`body`]), and hands them to
//! [`trusty_common::log_drain::run_prepared`], which skips unchanged files by
//! manifest and sha256, gzips and puts. After each confirmed put the
//! confirmation hook appends a [`ledger::LedgerLine`]. With no destination
//! (`--dry-run`) it builds every body and reports the keys, writing nothing.
//! Local source files are only read, never modified or deleted.
//! Test: `run_tests.rs`, `body_tests.rs`.
//!
//! # Object keys
//!
//! `<prefix>/v1/<host>/<project-slug>/<yyyy>/<mm>/<dd>/<session>.jsonl.gz`;
//! a sub-agent is `…/<dd>/<session>/subagents/agent-<id>.jsonl.gz` under its
//! parent session's date; the prompt log is filed under the slug
//! [`sources::PROMPT_LOG_SLUG`] and the date in its file name.

pub mod body;
pub mod ledger;
pub mod sources;

#[cfg(test)]
mod test_secrets;

use std::io::BufRead;
use std::path::{Path, PathBuf};

use chrono::{DateTime, NaiveDate, Utc};
use sha2::{Digest, Sha256};
use trusty_common::log_drain::{
    CollectedFile, DrainConfig, DrainError, DrainTarget, LogDestination, gzip_body, run_prepared,
};

use sources::{PROMPT_LOG_PREFIX, PROMPT_LOG_SLUG, SourceFile, SourceKind};

/// Key layout version, the first key segment below the prefix.
pub const KEY_VERSION: &str = "v1";

/// Files prepared and uploaded per manifest load/save round.
///
/// Bounds memory: only one batch of gzipped bodies is held at a time.
const BATCH: usize = 64;

/// Everything a run needs, with every path injectable.
///
/// Why: tests point every path at a temp dir; no test touches the real home.
#[derive(Debug, Clone)]
pub struct ArchiveOptions {
    /// `~/.claude/projects`.
    pub claude_projects: PathBuf,
    /// The trusty-memory prompt-log directory.
    pub prompt_log_dir: PathBuf,
    /// Where confirmed uploads are recorded.
    pub ledger_path: PathBuf,
    /// Local manifest cache directory.
    pub state_dir: PathBuf,
    /// Host name, before sanitising.
    pub host: String,
    /// The destination URI's key prefix, for the ledger's full key.
    pub key_prefix: String,
    /// Minimum file age in days.
    pub min_age_days: u32,
    /// The clock the closed-file test reads.
    pub now: DateTime<Utc>,
}

/// What one run did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ArchiveReport {
    /// Closed files found.
    pub considered: usize,
    /// Files put this run.
    pub uploaded: usize,
    /// Files the manifest already held.
    pub skipped_unchanged: usize,
    /// Plaintext bytes of the uploaded bodies.
    pub bytes_plain: u64,
    /// Gzipped bytes put.
    pub bytes_wire: u64,
    /// `(source path, destination-relative key)` of every prepared file.
    pub planned: Vec<(PathBuf, String)>,
    /// Per-file failures, `(path or key, message)`.
    pub errors: Vec<(String, String)>,
}

/// The drain target every archive object sits under: `v1/<host>`.
///
/// Test: `object_keys_follow_the_v1_layout`.
pub fn target(host: &str) -> DrainTarget {
    let short = host
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let safe = sanitize(&short);
    DrainTarget {
        owner: KEY_VERSION.to_string(),
        project: if safe.is_empty() {
            "unknown-host".to_string()
        } else {
            safe
        },
    }
}

/// Run one archive pass; `dest == None` is a dry run.
///
/// Why / What: see the module docs.
/// Test: `ledger_line_is_written_only_after_a_confirmed_put`,
/// `failed_put_writes_no_ledger_line`, `dry_run_uploads_and_records_nothing`,
/// `local_files_are_never_modified`, `uploaded_bytes_carry_no_seeded_secret`.
///
/// # Errors
/// [`DrainError`] when the manifest could not be read or written. Per-file
/// failures are collected in [`ArchiveReport::errors`].
pub async fn run(
    opts: &ArchiveOptions,
    dest: Option<&dyn LogDestination>,
) -> Result<ArchiveReport, DrainError> {
    let found = sources::discover(
        &opts.claude_projects,
        &opts.prompt_log_dir,
        opts.now,
        opts.min_age_days,
    );
    let mut report = ArchiveReport {
        considered: found.len(),
        ..ArchiveReport::default()
    };
    let target = target(&opts.host);
    let cfg = DrainConfig::new(&opts.state_dir);
    for chunk in found.chunks(BATCH) {
        let mut files = Vec::with_capacity(chunk.len());
        for source in chunk {
            match prepare(source) {
                Ok(file) => {
                    report.planned.push((
                        file.source_path.clone(),
                        target.object_key(&file.relative_key),
                    ));
                    files.push(file);
                }
                Err(e) => report.errors.push((source.path.display().to_string(), e)),
            }
        }
        let Some(dest) = dest else { continue };
        let uploaded_at = Utc::now().to_rfc3339();
        // #12739: the ledger line is written only from this hook, which
        // `run_prepared` calls only after the destination confirmed the put.
        let mut confirm = |file: &CollectedFile, key: &str| {
            let line = ledger::LedgerLine {
                file: file
                    .source_path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                sha256: file.sha256_plaintext.clone(),
                key: full_key(&opts.key_prefix, key),
                uploaded_at: uploaded_at.clone(),
                source: file.source_path.display().to_string(),
            };
            ledger::append(&opts.ledger_path, &line)
                .map_err(|e| format!("ledger {}: {e}", opts.ledger_path.display()))
        };
        let drained = run_prepared(&cfg, dest, &target, files, &mut confirm).await?;
        report.uploaded += drained.uploaded;
        report.skipped_unchanged += drained.skipped_unchanged;
        report.bytes_plain += drained.bytes_plain;
        report.bytes_wire += drained.bytes_wire;
        report.errors.extend(drained.errors);
    }
    Ok(report)
}

/// Read one source and build its upload: redacted body, key, source sha256.
///
/// What: the manifest identity is the relative key; `sha256_plaintext` and
/// `plaintext_len` describe the SOURCE file, so the manifest skips exactly
/// when the source is unchanged and the ledger line names the bytes on disk.
fn prepare(source: &SourceFile) -> Result<CollectedFile, String> {
    let raw = std::fs::read(&source.path).map_err(|e| e.to_string())?;
    let sha = format!("{:x}", Sha256::digest(&raw));
    let text = String::from_utf8_lossy(&raw);
    let (body, relative_key) = match &source.kind {
        SourceKind::Session { slug, session } => {
            let date = transcript_date(body::first_timestamp(&text), source.mtime_unix);
            let key = format!("{}/{date}/{session}.jsonl.gz", sanitize(slug));
            (body::transcript_body(&text), key)
        }
        SourceKind::Subagent {
            slug,
            session,
            agent,
            parent,
        } => {
            let stamp = first_timestamp_in_file(parent).or_else(|| body::first_timestamp(&text));
            let date = transcript_date(stamp, source.mtime_unix);
            let key = format!(
                "{}/{date}/{session}/subagents/{agent}.jsonl.gz",
                sanitize(slug)
            );
            (body::transcript_body(&text), key)
        }
        SourceKind::PromptLog => {
            let name = source
                .path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let date = prompt_log_date(&name).map_or_else(
                || mtime_date(source.mtime_unix),
                |d| d.format("%Y/%m/%d").to_string(),
            );
            (
                body::prompt_log_body(&text),
                format!("{PROMPT_LOG_SLUG}/{date}/{name}.gz"),
            )
        }
    };
    Ok(CollectedFile {
        relative_key,
        body: gzip_body(body.as_bytes()).map_err(|e| e.to_string())?,
        sha256_plaintext: sha,
        plaintext_len: source.size,
        mtime_unix: source.mtime_unix,
        source_path: source.path.clone(),
    })
}

/// `yyyy/mm/dd` of an RFC 3339 timestamp, else of the mtime.
fn transcript_date(stamp: Option<String>, mtime_unix: i64) -> String {
    stamp
        .and_then(|s| DateTime::parse_from_rfc3339(&s).ok())
        .map_or_else(
            || mtime_date(mtime_unix),
            |t| t.with_timezone(&Utc).format("%Y/%m/%d").to_string(),
        )
}

/// `yyyy/mm/dd` (UTC) of a Unix time.
fn mtime_date(mtime_unix: i64) -> String {
    DateTime::from_timestamp(mtime_unix, 0)
        .unwrap_or_default()
        .format("%Y/%m/%d")
        .to_string()
}

/// The date in `enriched-prompts.YYYY-MM-DD[.n].jsonl`.
fn prompt_log_date(name: &str) -> Option<NaiveDate> {
    let rest = name.strip_prefix(PROMPT_LOG_PREFIX)?;
    NaiveDate::parse_from_str(rest.get(..10)?, "%Y-%m-%d").ok()
}

/// The first `timestamp` in a file, reading at most 1,000 lines.
fn first_timestamp_in_file(path: &Path) -> Option<String> {
    let file = std::fs::File::open(path).ok()?;
    std::io::BufReader::new(file)
        .lines()
        .take(1000)
        .map_while(Result::ok)
        .find_map(|line| body::first_timestamp(&line))
}

/// Join the URI prefix onto a destination-relative key.
fn full_key(prefix: &str, key: &str) -> String {
    if prefix.is_empty() {
        key.to_string()
    } else {
        format!("{prefix}/{key}")
    }
}

/// Keep `[A-Za-z0-9._-]`; replace anything else with `-`.
fn sanitize(segment: &str) -> String {
    segment
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '-'
            }
        })
        .collect()
}

#[cfg(test)]
#[path = "run_tests.rs"]
mod run_tests;
