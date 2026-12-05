//! `tm archive run` — the CLI shell around `trusty_mpm::core::archive` (#12739).
//!
//! Why: the archive core takes every path as a parameter so tests never touch
//! the real home; this file is the one place that resolves the real paths and
//! the `archive:` config section.
//! What: resolves `~/.claude/projects`, the prompt-log directory (the same
//! `TRUSTY_MEMORY_PROMPT_LOG_DIR` / `<trusty-memory data root>/logs` rule
//! trusty-memory uses), the manifest cache under the framework root, and the
//! destination; runs one pass; prints a summary. Exits non-zero when the
//! config is incomplete or any file failed.
//! Test: `cli_parses_archive_run_and_dry_run`; the run itself is covered by
//! `trusty_mpm::core::archive` `run_tests.rs`.

use std::path::{Path, PathBuf};

use anyhow::Context;
use trusty_common::log_drain::ObjectStoreDestination;
use trusty_mpm::core::archive::{self, ArchiveOptions, ArchiveReport};
use trusty_mpm::core::trusty_tools_config::archive::LEDGER_FILENAME;
use trusty_mpm::core::trusty_tools_config::{TrustyToolsConfig, resolve_archive};

use crate::cli::ArchiveAction;

/// Env var trusty-memory reads for its prompt-log directory.
const PROMPT_LOG_DIR_ENV: &str = "TRUSTY_MEMORY_PROMPT_LOG_DIR";

/// Dispatch one `tm archive` action.
///
/// # Errors
/// An incomplete `archive:` section, an unresolvable path, a destination that
/// cannot connect, a manifest failure, or any per-file failure.
pub(crate) async fn run(action: ArchiveAction) -> anyhow::Result<()> {
    let ArchiveAction::Run { dry_run } = action;
    let home = dirs::home_dir().context("cannot determine the home directory")?;
    let prompt_log_dir = prompt_log_dir()?;
    let config = TrustyToolsConfig::load();
    let resolved = resolve_archive(config.archive.as_ref(), &prompt_log_dir, Some(&home))?;
    if resolved.ledger_path != prompt_log_dir.join(LEDGER_FILENAME) {
        eprintln!(
            "warning: archive.ledger_path is {}; trusty-memory reads the ledger only at {}, \
             so it will not prune any prompt-log file",
            resolved.ledger_path.display(),
            prompt_log_dir.join(LEDGER_FILENAME).display()
        );
    }
    let state_dir = trusty_mpm::core::config_base::framework_root_dir()
        .context("cannot resolve the trusty-mpm framework root")?
        .join("archive");
    let opts = ArchiveOptions {
        claude_projects: home.join(".claude").join("projects"),
        prompt_log_dir,
        ledger_path: resolved.ledger_path.clone(),
        state_dir,
        host: trusty_mpm::core::build_lease::census::host_name(),
        key_prefix: resolved.prefix.clone(),
        min_age_days: resolved.min_age_days,
        now: chrono::Utc::now(),
    };

    let report = if dry_run {
        archive::run(&opts, None).await?
    } else {
        let dest = ObjectStoreDestination::connect(&resolved.destination)
            .await
            .with_context(|| format!("connecting to {}", resolved.destination_display))?;
        archive::run(&opts, Some(&dest)).await?
    };
    print_report(
        &report,
        dry_run,
        &resolved.destination_display,
        &opts.ledger_path,
    );
    if !report.errors.is_empty() {
        anyhow::bail!("{} file(s) failed to archive", report.errors.len());
    }
    Ok(())
}

/// The prompt-log directory, resolved the way trusty-memory resolves it.
fn prompt_log_dir() -> anyhow::Result<PathBuf> {
    if let Ok(dir) = std::env::var(PROMPT_LOG_DIR_ENV)
        && !dir.trim().is_empty()
    {
        return Ok(PathBuf::from(dir));
    }
    Ok(trusty_common::data_dir::resolve_data_dir_no_create("trusty-memory")?.join("logs"))
}

/// Print what the pass did.
fn print_report(report: &ArchiveReport, dry_run: bool, destination: &str, ledger: &Path) {
    if dry_run {
        println!("dry run: nothing uploaded, nothing recorded");
        for (path, key) in &report.planned {
            println!("  {} -> {key}", path.display());
        }
    }
    println!(
        "{} closed file(s) found; {} uploaded, {} unchanged, {} failed ({destination})",
        report.considered,
        report.uploaded,
        report.skipped_unchanged,
        report.errors.len()
    );
    if !dry_run {
        println!(
            "{} bytes plain, {} bytes gzipped; ledger {}",
            report.bytes_plain,
            report.bytes_wire,
            ledger.display()
        );
    }
    for (what, why) in &report.errors {
        eprintln!("  failed: {what}: {why}");
    }
}
