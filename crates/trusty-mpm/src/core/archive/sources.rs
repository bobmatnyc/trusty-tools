//! Finding the closed files an archive run uploads (#12739).
//!
//! Why: a file still being written must not be uploaded — its ledger line
//! would describe bytes the file no longer has, and the prompt-log prune would
//! then refuse it forever. Only files closed before today qualify.
//! What: [`discover`] lists Claude transcripts under every given `projects` root
//! (`<projects>/<slug>/<session>.jsonl` and
//! `<projects>/<slug>/<session>/subagents/agent-*.jsonl`) and prompt-log files
//! (`<prompt-log dir>/enriched-prompts.*.jsonl`) whose mtime is before the
//! start of `now`'s UTC day and at least `min_age_days` old. Discovery only
//! reads directory entries and metadata.
//! Test: `discover_finds_closed_transcripts_subagents_and_prompt_logs`,
//! `discover_skips_files_modified_today` (`run_tests.rs`).

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use chrono::{DateTime, Utc};

/// File-name prefix of the trusty-memory prompt log
/// (`trusty_memory::prompt_log` writes `enriched-prompts.<date>[.n].jsonl`).
pub const PROMPT_LOG_PREFIX: &str = "enriched-prompts.";

/// Key segment the prompt log is filed under, in place of a project slug.
pub const PROMPT_LOG_SLUG: &str = "trusty-memory-prompt-log";

/// What one discovered file is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceKind {
    /// A main-session transcript.
    Session {
        /// `~/.claude/projects/<slug>` directory name.
        slug: String,
        /// Session id (file stem).
        session: String,
    },
    /// A sub-agent transcript of `session`.
    Subagent {
        /// `~/.claude/projects/<slug>` directory name.
        slug: String,
        /// Parent session id.
        session: String,
        /// The sub-agent file stem, `agent-<id>`.
        agent: String,
        /// The parent session's transcript, which may not exist.
        parent: PathBuf,
    },
    /// A trusty-memory prompt-log file.
    PromptLog,
}

/// One closed file to archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceFile {
    /// Absolute path.
    pub path: PathBuf,
    /// What it is.
    pub kind: SourceKind,
    /// Modification time, Unix seconds.
    pub mtime_unix: i64,
    /// Size in bytes.
    pub size: u64,
}

impl SourceFile {
    /// The file's manifest identity, known without reading the file.
    ///
    /// Why (#12739, F2): the object key carries a date read from the file, so
    /// it cannot be the manifest identity if an unchanged file is to be
    /// skipped before it is read. This id is built from the path alone.
    /// What: `claude/<slug>/<session>.jsonl`,
    /// `claude/<slug>/<session>/subagents/<agent>.jsonl`, or
    /// `prompt-log/<file name>`.
    /// Test: `second_run_with_no_changes_reads_no_source`.
    pub fn manifest_id(&self) -> String {
        match &self.kind {
            SourceKind::Session { slug, session } => format!("claude/{slug}/{session}.jsonl"),
            SourceKind::Subagent {
                slug,
                session,
                agent,
                ..
            } => format!("claude/{slug}/{session}/subagents/{agent}.jsonl"),
            SourceKind::PromptLog => format!("prompt-log/{}", file_name(&self.path)),
        }
    }
}

/// List every closed transcript and prompt-log file.
///
/// What: see the module docs. Each of `claude_projects` is a Claude
/// `projects` directory (tm's managed config dir and `~/.claude`); a file
/// reached through more than one root (a symlink, or the same root named
/// twice) is listed once, by canonical path. A directory that does not exist
/// contributes nothing; an entry whose metadata cannot be read is skipped.
/// The result is sorted by path so runs are deterministic.
/// Test: `discover_finds_closed_transcripts_subagents_and_prompt_logs`,
/// `discover_skips_files_modified_today`, `discover_reads_both_roots_once`.
pub fn discover(
    claude_projects: &[PathBuf],
    prompt_log_dir: &Path,
    now: DateTime<Utc>,
    min_age_days: u32,
) -> Vec<SourceFile> {
    let cutoff = closed_cutoff(now, min_age_days);
    let mut out = Vec::new();
    for root in claude_projects {
        discover_transcripts(root, cutoff, &mut out);
    }
    for entry in read_entries(prompt_log_dir) {
        let name = file_name(&entry);
        if name.starts_with(PROMPT_LOG_PREFIX) && name.ends_with(".jsonl") {
            push_if_closed(&mut out, entry, SourceKind::PromptLog, cutoff);
        }
    }
    // #12739 (F1): the same file under two roots is archived once.
    let mut seen = std::collections::HashSet::new();
    out.retain(|f| seen.insert(std::fs::canonicalize(&f.path).unwrap_or_else(|_| f.path.clone())));
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out
}

/// Add every closed session and sub-agent transcript under one `projects` root.
fn discover_transcripts(claude_projects: &Path, cutoff: i64, out: &mut Vec<SourceFile>) {
    for project in read_dirs(claude_projects) {
        let slug = file_name(&project);
        for entry in read_entries(&project) {
            if entry.is_dir() {
                let session = file_name(&entry);
                let parent = project.join(format!("{session}.jsonl"));
                for agent_file in read_entries(&entry.join("subagents")) {
                    let name = file_name(&agent_file);
                    let Some(agent) = name
                        .strip_suffix(".jsonl")
                        .filter(|stem| stem.starts_with("agent-"))
                    else {
                        continue;
                    };
                    let kind = SourceKind::Subagent {
                        slug: slug.clone(),
                        session: session.clone(),
                        agent: agent.to_string(),
                        parent: parent.clone(),
                    };
                    push_if_closed(out, agent_file.clone(), kind, cutoff);
                }
            } else if let Some(session) = file_name(&entry).strip_suffix(".jsonl") {
                let kind = SourceKind::Session {
                    slug: slug.clone(),
                    session: session.to_string(),
                };
                push_if_closed(out, entry.clone(), kind, cutoff);
            }
        }
    }
}

/// The latest mtime a closed file may have: before today (UTC) and at least
/// `min_age_days` before `now`, whichever is earlier.
fn closed_cutoff(now: DateTime<Utc>, min_age_days: u32) -> i64 {
    let start_of_today = now
        .date_naive()
        .and_hms_opt(0, 0, 0)
        .map_or(now.timestamp(), |t| t.and_utc().timestamp());
    let by_age = now.timestamp() - i64::from(min_age_days) * 86_400;
    start_of_today.min(by_age)
}

/// Add `path` when it is a regular file modified strictly before `cutoff`.
fn push_if_closed(out: &mut Vec<SourceFile>, path: PathBuf, kind: SourceKind, cutoff: i64) {
    let Ok(meta) = std::fs::metadata(&path) else {
        return;
    };
    if !meta.is_file() {
        return;
    }
    let mtime_unix = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map_or(i64::MAX, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
    if mtime_unix < cutoff {
        out.push(SourceFile {
            path,
            kind,
            mtime_unix,
            size: meta.len(),
        });
    }
}

/// Subdirectories of `dir`, or nothing when it cannot be read.
fn read_dirs(dir: &Path) -> Vec<PathBuf> {
    read_entries(dir)
        .into_iter()
        .filter(|p| p.is_dir())
        .collect()
}

/// Entries of `dir`, or nothing when it cannot be read.
fn read_entries(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir)
        .map(|rd| rd.flatten().map(|e| e.path()).collect())
        .unwrap_or_default()
}

/// The final path component as UTF-8 (lossy).
fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}
