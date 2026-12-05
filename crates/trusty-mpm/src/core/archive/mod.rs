//! `tm archive run`: copy closed transcripts and prompt logs to object storage (#12739).
//!
//! Why: Claude Code transcripts and the trusty-memory prompt log are the only
//! record of prompts and responses, and both live on one disk. The archive
//! copies them to S3 — text only, credentials removed — and records each
//! confirmed upload in a ledger, which is what lets trusty-memory prune its
//! prompt log without losing anything.
//! What: [`run`] discovers closed files ([`sources::discover`]), skips each
//! one the local manifest says is unchanged (size and mtime) WITHOUT reading
//! it, builds the remaining upload bodies ([`body`]), and hands them to
//! [`trusty_common::log_drain::upload_prepared`], which skips by sha256, gzips
//! and puts. The manifest is a local file, loaded once per run and saved after
//! each batch that changed it; nothing ever reads the bucket, so the uploader
//! needs `s3:PutObject` only. After each confirmed put of a prompt-log file
//! the confirmation hook appends a [`ledger::LedgerLine`]. With no destination
//! (`--dry-run`) it builds every body and reports the keys, writing nothing.
//! Local source files are only read, never modified or deleted.
//! Test: `run_tests.rs`, `body_tests.rs`.
//!
//! # Object keys
//!
//! `<prefix>/v1/<host>-<machine id>/<project-slug>/<yyyy>/<mm>/<dd>/<session>.jsonl.gz`;
//! a sub-agent is `…/<dd>/<session>/subagents/agent-<id>.jsonl.gz` under its
//! parent session's date; the prompt log is filed under the slug
//! [`sources::PROMPT_LOG_SLUG`] and the date in its file name.

pub mod body;
pub mod ledger;
pub mod machine;
pub mod sources;

#[cfg(test)]
mod test_secrets;

use std::collections::{HashMap, HashSet};
use std::io::BufRead;
use std::path::{Path, PathBuf};

use chrono::{DateTime, NaiveDate, Utc};
use sha2::{Digest, Sha256};
use trusty_common::log_drain::{
    CollectedFile, DrainError, DrainTarget, LogDestination, StatDecision, gzip_body,
    load_local_manifest, save_local_manifest, upload_prepared,
};

use sources::{PROMPT_LOG_PREFIX, PROMPT_LOG_SLUG, SourceFile, SourceKind};

/// Key layout version, the first key segment below the prefix.
pub const KEY_VERSION: &str = "v1";

/// Files prepared and uploaded per manifest save.
///
/// Bounds memory: only one batch of gzipped bodies is held at a time.
const BATCH: usize = 64;

/// Everything a run needs, with every path injectable.
///
/// Why: tests point every path at a temp dir; no test touches the real home.
#[derive(Debug, Clone)]
pub struct ArchiveOptions {
    /// Every Claude `projects` directory to read: tm's managed config dir,
    /// `$CLAUDE_CONFIG_DIR/projects` when set, and `~/.claude/projects`.
    pub claude_projects: Vec<PathBuf>,
    /// The trusty-memory prompt-log directory.
    pub prompt_log_dir: PathBuf,
    /// Where confirmed prompt-log uploads are recorded.
    pub ledger_path: PathBuf,
    /// The local, authoritative manifest for this destination.
    pub manifest_path: PathBuf,
    /// Host name, before sanitising.
    pub host: String,
    /// This machine's stable id ([`machine::machine_id`]).
    pub machine_id: String,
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

/// The drain target every archive object sits under: `v1/<host>-<machine id>`.
///
/// Why (M3): two machines can share a short host name; the machine id keeps
/// their key prefixes apart.
/// Test: `object_keys_follow_the_v1_layout`,
/// `machine_id_is_stable_and_differs_between_machines`.
pub fn target(host: &str, machine_id: &str) -> DrainTarget {
    let short = host
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let safe = sanitize(&short);
    let host = if safe.is_empty() {
        "unknown-host"
    } else {
        safe.as_str()
    };
    DrainTarget {
        owner: KEY_VERSION.to_string(),
        project: format!("{host}-{}", sanitize(&machine_id.to_ascii_lowercase())),
    }
}

/// The local manifest file for one destination, under `state_dir`.
///
/// Why: a manifest describes one bucket and prefix; a second destination must
/// not inherit its skips (#6548).
/// What: `<state_dir>/manifest-<first 16 hex of sha256(destination)>.json`.
/// Test: `manifest_path_differs_per_destination`.
pub fn manifest_path(state_dir: &Path, destination: &str) -> PathBuf {
    let digest = format!("{:x}", Sha256::digest(destination.as_bytes()));
    state_dir.join(format!("manifest-{}.json", &digest[..16]))
}

/// Run one archive pass; `dest == None` is a dry run.
///
/// Why / What: see the module docs.
/// Test: `ledger_line_is_written_only_after_a_confirmed_put`,
/// `failed_put_writes_no_ledger_line`, `dry_run_uploads_and_records_nothing`,
/// `local_files_are_never_modified`, `uploaded_bytes_carry_no_seeded_secret`,
/// `second_run_with_no_changes_reads_no_source`,
/// `write_only_destination_still_uploads_and_records`.
///
/// # Errors
/// [`DrainError`] when the local manifest could not be written. Per-file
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
    let target = target(&opts.host, &opts.machine_id);
    // #12739 (F2, F3): one local manifest per run; the bucket is never read.
    let mut manifest = load_local_manifest(&opts.manifest_path);
    for chunk in found.chunks(BATCH) {
        let mut files = Vec::with_capacity(chunk.len());
        let mut keys = HashMap::new();
        let mut prompt_logs = HashSet::new();
        for source in chunk {
            let id = source.manifest_id();
            // F2: an unchanged file is skipped on its stat, before any read.
            if manifest.decide(&id, source.size, source.mtime_unix) == StatDecision::SkipUnchanged {
                report.skipped_unchanged += 1;
                continue;
            }
            match prepare(source, id) {
                Ok((file, relative_key)) => {
                    let key = target.object_key(&relative_key);
                    report.planned.push((file.source_path.clone(), key.clone()));
                    if source.kind == SourceKind::PromptLog {
                        prompt_logs.insert(file.relative_key.clone());
                    }
                    keys.insert(file.relative_key.clone(), key);
                    files.push(file);
                }
                Err(e) => report.errors.push((source.path.display().to_string(), e)),
            }
        }
        let Some(dest) = dest else { continue };
        if files.is_empty() {
            continue;
        }
        let uploaded_at = Utc::now().to_rfc3339();
        let object_key = |file: &CollectedFile| {
            keys.get(&file.relative_key)
                .cloned()
                .unwrap_or_else(|| target.object_key(&file.relative_key))
        };
        // #12739: the ledger line is written only from this hook, which
        // `upload_prepared` calls only after the destination confirmed the
        // put. Only prompt-log files go in the prompt-log ledger.
        let mut confirm = |file: &CollectedFile, key: &str| {
            if !prompt_logs.contains(&file.relative_key) {
                return Ok(());
            }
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
        let (drained, dirty) =
            upload_prepared(&mut manifest, dest, files, &object_key, &mut confirm).await;
        report.uploaded += drained.uploaded;
        report.skipped_unchanged += drained.skipped_unchanged;
        report.bytes_plain += drained.bytes_plain;
        report.bytes_wire += drained.bytes_wire;
        report.errors.extend(drained.errors);
        if dirty {
            save_local_manifest(&opts.manifest_path, &manifest)?;
        }
    }
    Ok(report)
}

/// Read one source and build its upload: redacted body, source sha256, and
/// the destination-relative key.
///
/// What: the returned file's `relative_key` is the manifest identity `id`
/// ([`SourceFile::manifest_id`]); the second element is the object key below
/// the target. `sha256_plaintext` and `plaintext_len` describe the SOURCE
/// file, so the manifest skips exactly when the source is unchanged and the
/// ledger line names the bytes on disk.
fn prepare(source: &SourceFile, id: String) -> Result<(CollectedFile, String), String> {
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
    let file = CollectedFile {
        relative_key: id,
        body: gzip_body(body.as_bytes()).map_err(|e| e.to_string())?,
        sha256_plaintext: sha,
        plaintext_len: source.size,
        mtime_unix: source.mtime_unix,
        source_path: source.path.clone(),
    };
    Ok((file, relative_key))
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
