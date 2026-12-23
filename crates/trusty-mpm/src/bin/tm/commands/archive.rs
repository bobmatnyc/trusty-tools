//! `tm archive run` — the CLI shell around `trusty_mpm::core::archive` (#12739).
//!
//! Why: the archive core takes every path as a parameter so tests never touch
//! the real home; this file is the one place that resolves the real paths and
//! the `archive:` config section.
//! What: resolves the Claude `projects` roots, the prompt-log directory (the same
//! `TRUSTY_MEMORY_PROMPT_LOG_DIR` / `<trusty-memory data root>/logs` rule
//! trusty-memory uses), the local manifest and machine id under the framework
//! root, and the
//! destination; runs one pass; prints a summary. Exits non-zero when the
//! config is incomplete or any file failed.
//! Test: `cli_parses_archive_run_and_dry_run`; the run itself is covered by
//! `trusty_mpm::core::archive` `run_tests.rs`.

use std::path::{Path, PathBuf};

use anyhow::Context;
use trusty_common::log_drain::ObjectStoreDestination;
use trusty_mpm::core::archive::{self, ArchiveOptions, ArchiveReport};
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
    let state_dir = trusty_mpm::core::config_base::framework_root_dir()
        .context("cannot resolve the trusty-mpm framework root")?
        .join("archive");
    // #12739 (M3): a dry run never mints the id; it shows a placeholder.
    let machine_id = archive::machine::machine_id(&state_dir, !dry_run)
        .with_context(|| format!("writing the machine id under {}", state_dir.display()))?
        .unwrap_or_else(|| "unassigned".to_string());
    let opts = ArchiveOptions {
        claude_projects: claude_projects_roots(&home),
        prompt_log_dir,
        ledger_path: resolved.ledger_path.clone(),
        manifest_path: archive::manifest_path(&state_dir, &resolved.destination_display),
        machine_id,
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

/// Every Claude `projects` directory a transcript can live in (#12739, F1).
///
/// Why: tm-launched sessions run with `CLAUDE_CONFIG_DIR` pointing at tm's
/// managed config dir, so their transcripts are not under `~/.claude`. The
/// launchd job has no `CLAUDE_CONFIG_DIR`, so the managed dir is resolved
/// from the framework layout, not from the environment.
/// What: the managed `claude-config/projects`, `$CLAUDE_CONFIG_DIR/projects`
/// when set, and `~/.claude/projects`. Discovery dedupes files by canonical
/// path, so overlapping roots are harmless.
fn claude_projects_roots(home: &Path) -> Vec<PathBuf> {
    let mut roots = vec![
        trusty_mpm::core::paths::FrameworkPaths::default()
            .managed_claude_config_dir()
            .join("projects"),
    ];
    if let Some(dir) = trusty_mpm::core::session_record::claude_config_dir_override() {
        roots.push(dir.join("projects"));
    }
    roots.push(home.join(".claude").join("projects"));
    roots.dedup();
    roots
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
