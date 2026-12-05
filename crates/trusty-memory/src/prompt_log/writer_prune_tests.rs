//! Error-arm regression tests for the ledger-gated prune (#12739).
//!
//! Each test forges a prompt-log file dated 90 days ago with a 2-day
//! retention window, sets up one ledger state, writes one entry (which runs
//! the prune), and asserts whether the old file survived. Before #12739 the
//! prune deleted every such file, so every "survives" test here fails against
//! that code.

use std::path::{Path, PathBuf};

use chrono::{Datelike, Utc};

use super::super::archive_ledger::{
    ARCHIVE_LEDGER_FILENAME, PrunePolicy, prune_policy_from, sha256_file,
};
use super::super::config::{DEFAULT_MAX_BYTES, PromptLogConfig, PromptLogEntry};
use super::PromptLogger;

/// A logs dir holding one stale prompt-log file; returns (logs dir, file, name).
fn stale_fixture(root: &Path) -> (PathBuf, PathBuf, String) {
    let logs = root.join("logs");
    std::fs::create_dir_all(&logs).expect("logs dir");
    let date = Utc::now()
        .date_naive()
        .checked_sub_days(chrono::Days::new(90))
        .expect("stale date");
    let name = format!(
        "enriched-prompts.{:04}-{:02}-{:02}.jsonl",
        date.year(),
        date.month(),
        date.day()
    );
    let path = logs.join(&name);
    std::fs::write(&path, "{\"stale\": true}\n").expect("stale file");
    (logs, path, name)
}

/// Write one entry through a 2-day-retention, archive-gated logger.
fn log_once(logs: &Path) {
    log_once_with(logs, PrunePolicy::ArchiveConfirmed);
}

/// Write one entry through a 2-day-retention logger, which runs the prune.
fn log_once_with(logs: &Path, prune_policy: PrunePolicy) {
    PromptLogger::from_config(PromptLogConfig {
        enabled: true,
        dir: logs.to_path_buf(),
        max_bytes: DEFAULT_MAX_BYTES,
        retention_days: 2,
        hash_prompts: false,
        prune_policy,
    })
    .log(PromptLogEntry::new(
        "UserPromptSubmit",
        "prompt-context-facts",
        "test-palace",
        "trigger",
        "injection",
    ));
}

#[test]
fn old_file_without_ledger_line_survives() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (logs, stale, _) = stale_fixture(tmp.path());
    // A ledger exists, but only for some other file.
    std::fs::write(
        logs.join(ARCHIVE_LEDGER_FILENAME),
        "{\"file\":\"enriched-prompts.2000-01-01.jsonl\",\"sha256\":\"00\"}\n",
    )
    .expect("ledger");
    log_once(&logs);
    assert!(stale.exists(), "a file the ledger does not name must stay");
}

#[test]
fn old_file_survives_with_no_ledger_at_all() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (logs, stale, _) = stale_fixture(tmp.path());
    log_once(&logs);
    assert!(stale.exists(), "no ledger means nothing was confirmed");
}

#[test]
fn old_file_with_mismatched_sha_survives() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (logs, stale, name) = stale_fixture(tmp.path());
    std::fs::write(
        logs.join(ARCHIVE_LEDGER_FILENAME),
        format!(
            "{{\"file\":\"{name}\",\"sha256\":\"{}\"}}\n",
            "ab".repeat(32)
        ),
    )
    .expect("ledger");
    log_once(&logs);
    assert!(
        stale.exists(),
        "a sha256 that differs from the bytes must not confirm"
    );
}

#[test]
fn old_file_survives_an_unreadable_ledger() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (logs, stale, _) = stale_fixture(tmp.path());
    // A directory at the ledger path: present, but not readable as a file.
    std::fs::create_dir_all(logs.join(ARCHIVE_LEDGER_FILENAME)).expect("ledger dir");
    log_once(&logs);
    assert!(stale.exists(), "an unreadable ledger confirms nothing");
}

#[test]
fn old_file_survives_a_malformed_ledger() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (logs, stale, name) = stale_fixture(tmp.path());
    let sha = sha256_file(&stale).expect("hash");
    // The right name and sha, but the line is cut off mid-object.
    std::fs::write(
        logs.join(ARCHIVE_LEDGER_FILENAME),
        format!("{{\"file\":\"{name}\",\"sha256\":\"{sha}\n"),
    )
    .expect("ledger");
    log_once(&logs);
    assert!(stale.exists(), "a malformed line confirms nothing");
}

#[test]
fn old_file_with_confirmed_line_is_deleted() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (logs, stale, name) = stale_fixture(tmp.path());
    let sha = sha256_file(&stale).expect("hash");
    std::fs::write(
        logs.join(ARCHIVE_LEDGER_FILENAME),
        format!("{{\"file\":\"{name}\",\"sha256\":\"{sha}\",\"key\":\"v1/h/p/x.gz\"}}\n"),
    )
    .expect("ledger");
    log_once(&logs);
    assert!(!stale.exists(), "a confirmed upload may be pruned");
    assert!(
        logs.join(ARCHIVE_LEDGER_FILENAME).exists(),
        "the prune never removes the ledger itself"
    );
}

/// Ruling (c), no-archive arm: age alone decides, with no ledger at all.
#[test]
fn age_only_policy_prunes_without_a_ledger() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (logs, stale, _) = stale_fixture(tmp.path());
    log_once_with(&logs, PrunePolicy::AgeOnly);
    assert!(!stale.exists(), "no archive configured: the age prune runs");
}

/// Ruling (c), no-archive arm, error path: an old entry that cannot be
/// removed is warned about and skipped; the rest of the pass still runs.
#[test]
fn age_only_policy_survives_an_unremovable_entry() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (logs, stale, name) = stale_fixture(tmp.path());
    // A directory named like an older log file: `remove_file` fails on it.
    let blocked = logs.join(name.replace(".jsonl", ".1.jsonl"));
    std::fs::create_dir_all(&blocked).expect("blocking dir");
    log_once_with(&logs, PrunePolicy::AgeOnly);
    assert!(blocked.exists(), "the unremovable entry is left alone");
    assert!(!stale.exists(), "the pass goes on past the failure");
}

/// Ruling (c): the trusty-mpm config decides the policy. No config or no
/// `archive:` section keeps the age prune; a section, or a config that cannot
/// be read or parsed, gates on the ledger.
#[test]
fn prune_policy_follows_the_archive_section() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let cfg = tmp.path().join("config.yaml");
    assert_eq!(prune_policy_from(None), PrunePolicy::AgeOnly);
    assert_eq!(
        prune_policy_from(Some(&cfg)),
        PrunePolicy::AgeOnly,
        "no file"
    );

    std::fs::write(&cfg, "log_drain:\n  uri: file:///tmp/x\n").expect("write");
    assert_eq!(
        prune_policy_from(Some(&cfg)),
        PrunePolicy::AgeOnly,
        "no section"
    );
    std::fs::write(&cfg, "archive:\n").expect("write");
    assert_eq!(
        prune_policy_from(Some(&cfg)),
        PrunePolicy::AgeOnly,
        "null section"
    );

    std::fs::write(&cfg, "archive:\n  bucket: b\n  aws_profile: p\n").expect("write");
    assert_eq!(prune_policy_from(Some(&cfg)), PrunePolicy::ArchiveConfirmed);

    std::fs::write(&cfg, "archive: [unclosed\n").expect("write");
    assert_eq!(
        prune_policy_from(Some(&cfg)),
        PrunePolicy::ArchiveConfirmed,
        "unparseable: keep files"
    );
    let unreadable = tmp.path().join("dir.yaml");
    std::fs::create_dir_all(&unreadable).expect("dir");
    assert_eq!(
        prune_policy_from(Some(&unreadable)),
        PrunePolicy::ArchiveConfirmed,
        "unreadable: keep files"
    );
}

/// Ruling (c): the kept-files warning fires on the day's first write only,
/// never on every `log()` call.
#[test]
fn kept_files_warning_is_limited_to_the_first_write_of_the_day() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let (logs, stale, _) = stale_fixture(tmp.path());
    let today = Utc::now().date_naive();
    assert!(
        super::first_write_today(&logs, today),
        "nothing written yet"
    );
    log_once(&logs);
    assert!(stale.exists());
    assert!(
        !super::first_write_today(&logs, today),
        "after the first write, later passes stay quiet"
    );
}
