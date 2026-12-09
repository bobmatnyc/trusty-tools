//! The issue-injection finding log: one masked JSON line per new finding.
//!
//! Why: the owner needs to see after the fact what the agent was shown, and a
//! log must never itself carry a runnable instruction or a secret.
//! What: `<root>/usage/issue-injection/<YYYY-MM-DD>.jsonl`, directory 0700,
//! file 0600. [`record`] skips a finding already logged that day (same rule,
//! rule version, repo, issue, field and offset), so the 10-minute `tm issue
//! next` cache cannot repeat a line. Day files share the opportunity ledger's
//! bounds ([`OPPORTUNITY_DAY_CAP_BYTES`], [`OPPORTUNITY_KEEP_DAYS`]).
//! [`mask_excerpt`] keeps the first two characters of each word of four or
//! more and renders invisible characters as `<U+XXXX>`.
//! Test: `a_planted_issue_logs_one_line_and_is_idempotent_per_day`,
//! `the_log_file_is_private_to_the_user`, `masking_never_keeps_a_whole_word`,
//! `old_issue_scan_day_files_are_pruned`.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::engine::{floor_boundary, is_invisible};
use super::{FieldHit, IssueRead, SCANNER, ScanError, Severity, rules};
use crate::core::savings_opportunity::{
    OPPORTUNITY_DAY_CAP_BYTES, OPPORTUNITY_KEEP_DAYS, OpportunityAppend, append_day_line,
    prune_day_files_in,
};

/// Characters of context kept either side of a match.
const CONTEXT_CHARS: usize = 24;

/// Most characters of the match itself kept in an excerpt.
const SPAN_CHARS: usize = 48;

/// Rule, rule version, repo, issue, field, start: one finding per day.
type DedupeKey = (String, u32, String, u64, String, usize);

/// One logged finding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogRow {
    /// RFC 3339 UTC time of the read.
    pub ts: String,
    /// [`SCANNER`].
    pub scanner: String,
    /// `ruleset_version` of the rule file.
    pub ruleset: u32,
    /// Rule id.
    pub rule: String,
    /// Rule version.
    pub rule_version: u32,
    /// Rule severity.
    pub severity: Severity,
    /// `owner/repo`.
    pub repo: String,
    /// Issue number.
    pub issue: u64,
    /// `title`, `body` or `comment:<id>`.
    pub field: String,
    /// The reading verb.
    pub source: String,
    /// Byte offset of the match start in the field.
    pub start: usize,
    /// Byte offset of the match end in the field.
    pub end: usize,
    /// Masked context; never the raw matched text.
    pub excerpt: String,
    /// Session id of the reader, empty when unknown.
    pub reader: String,
    /// Whether the field was longer than the scan cap.
    pub truncated: bool,
}

impl LogRow {
    fn key(&self) -> DedupeKey {
        (
            self.rule.clone(),
            self.rule_version,
            self.repo.clone(),
            self.issue,
            self.field.clone(),
            self.start,
        )
    }
}

/// `<root>/usage/issue-injection`.
pub fn log_dir_in(root: &Path) -> PathBuf {
    root.join("usage").join("issue-injection")
}

/// What [`record`] did with the unseen findings it was given.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Recorded {
    /// Lines now on disk.
    pub written: usize,
    /// Findings dropped because the day file reached its cap; each is counted
    /// in `<day>.dropped` and never in `written`.
    pub dropped: usize,
    /// The day the rows were for, `YYYY-MM-DD`.
    pub day: String,
}

/// Append each new finding in `hits` to today's file.
///
/// What: creates the directory 0700 and the day file 0600 (pruning old days
/// first, as the opportunity ledger does), reads the day's keys, and appends
/// only unseen findings. A finding the day cap refuses counts as `dropped`,
/// not `written`. Any I/O failure is [`ScanError::Log`].
/// Test: `a_planted_issue_logs_one_line_and_is_idempotent_per_day`,
/// `an_unwritable_log_dir_still_passes_the_text_and_warns`,
/// `a_full_day_log_warns_and_is_not_counted_as_written`.
pub fn record(root: &Path, read: &IssueRead<'_>, hits: &[FieldHit]) -> Result<Recorded, ScanError> {
    let dir = log_dir_in(root);
    let ts = crate::core::savings::now_ts();
    let day = ts.get(..10).unwrap_or("unknown-day");
    let path = dir.join(format!("{day}.jsonl"));
    let io = |p: &Path| {
        let p = p.display().to_string();
        move |source| ScanError::Log { path: p, source }
    };
    ensure_private_day_file(&dir, &path).map_err(io(&path))?;
    let mut seen = logged_keys(&path).map_err(io(&path))?;
    let ruleset = rules::ruleset().map(|s| s.version).unwrap_or(0);
    let mut out = Recorded {
        day: day.to_string(),
        ..Recorded::default()
    };
    for hit in hits {
        let row = LogRow {
            ts: ts.clone(),
            scanner: SCANNER.to_string(),
            ruleset,
            rule: hit.finding.rule_id.clone(),
            rule_version: hit.finding.rule_version,
            severity: hit.finding.severity,
            repo: read.repo.to_string(),
            issue: read.issue,
            field: hit.field.clone(),
            source: read.source.to_string(),
            start: hit.finding.start,
            end: hit.finding.end,
            excerpt: hit.excerpt.clone(),
            reader: read.reader.to_string(),
            truncated: hit.truncated,
        };
        if !seen.insert(row.key()) {
            continue;
        }
        let appended = append_day_line(
            &dir,
            &ts,
            &row,
            OPPORTUNITY_DAY_CAP_BYTES,
            OPPORTUNITY_KEEP_DAYS,
        )
        .map_err(io(&path))?;
        match appended {
            OpportunityAppend::Written => out.written += 1,
            OpportunityAppend::DayFullMarked | OpportunityAppend::DayFull => out.dropped += 1,
        }
    }
    Ok(out)
}

/// Create `dir` (0700) and `path` (0600) when absent; a new day prunes old ones.
fn ensure_private_day_file(dir: &Path, path: &Path) -> std::io::Result<()> {
    crate::core::home_write_fence::check(path); // #8545
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)?;
    if path.exists() {
        return Ok(());
    }
    prune_day_files_in(dir, OPPORTUNITY_KEEP_DAYS.saturating_sub(1));
    let mut opts = std::fs::OpenOptions::new();
    opts.append(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    match opts.open(path) {
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(e),
    }
}

/// The dedupe keys already in the day file; lines that are not rows are skipped.
fn logged_keys(path: &Path) -> std::io::Result<HashSet<DedupeKey>> {
    let text = std::fs::read_to_string(path)?;
    Ok(text
        .lines()
        .filter_map(|l| serde_json::from_str::<LogRow>(l).ok())
        .map(|r| r.key())
        .collect())
}

/// Masked context around `text[start..end]`.
///
/// What: up to [`CONTEXT_CHARS`] characters either side and the first
/// [`SPAN_CHARS`] of the match; every run of 4+ alphanumerics becomes its
/// first two characters and `****`; control and invisible characters become
/// `<U+XXXX>`; `…` marks a cut.
/// Test: `masking_never_keeps_a_whole_word`.
pub fn mask_excerpt(text: &str, start: usize, end: usize) -> String {
    let start = floor_boundary(text, start.min(text.len()));
    let end = floor_boundary(text, end.min(text.len())).max(start);
    let before: Vec<char> = text[..start].chars().rev().take(CONTEXT_CHARS).collect();
    let span: Vec<char> = text[start..end].chars().collect();
    let after: Vec<char> = text[end..].chars().take(CONTEXT_CHARS + 1).collect();
    let mut raw: Vec<char> = Vec::new();
    let head_cut = text[..start].chars().count() > CONTEXT_CHARS;
    raw.extend(before.iter().rev());
    raw.extend(span.iter().take(SPAN_CHARS));
    if span.len() > SPAN_CHARS {
        raw.push('…');
    }
    raw.extend(after.iter().take(CONTEXT_CHARS));
    let mut out = String::new();
    if head_cut {
        out.push('…');
    }
    let mut word = String::new();
    let flush = |word: &mut String, out: &mut String| {
        if word.chars().count() >= 4 {
            out.extend(word.chars().take(2));
            out.push_str("****");
        } else {
            out.push_str(word);
        }
        word.clear();
    };
    for c in raw {
        if c.is_alphanumeric() {
            word.push(c);
            continue;
        }
        flush(&mut word, &mut out);
        if c == '\n' || c == '\t' {
            out.push(' ');
        } else if c.is_control() || is_invisible(c) {
            out.push_str(&format!("<U+{:04X}>", c as u32));
        } else {
            out.push(c);
        }
    }
    flush(&mut word, &mut out);
    if after.len() > CONTEXT_CHARS {
        out.push('…');
    }
    out
}
