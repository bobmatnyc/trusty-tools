//! The daily LaunchAgent that runs `tm archive run` (#12739).
//!
//! Why: the archive is a one-shot command; something has to run it once a day
//! so the prompt-log prune, which waits for a confirmed upload, can proceed.
//! It follows trusty-search's log rotation: `StartCalendarInterval`, so a Mac
//! asleep at the scheduled time runs the job once on wake instead of
//! replaying missed ticks.
//! What: [`fill_archive_template`] renders the plist (label
//! `trusty_common::launchd_labels::ARCHIVE`); [`install_archive_plist_for`]
//! writes it under `~/Library/LaunchAgents/` and bootstraps it through an
//! injected [`super::plist_bootstrap::LaunchctlPort`], so a test never reaches
//! the live `gui/<uid>` domain (#3551). `tctl archive-agent` prints the plist;
//! `--install` writes and loads it.
//! Test: `archive_plist_tests.rs`.

use std::path::{Path, PathBuf};

use super::plist_bootstrap::SupervisorTarget;

/// Hour of the daily run (local time).
pub const ARCHIVE_HOUR: u32 = 4;
/// Minute of the daily run; off the hour to spread load.
pub const ARCHIVE_MINUTE: u32 = 23;

/// The plist template; `__LABEL__`, `__TM__` and `__HOME__` are filled.
///
/// No `RunAtLoad`: installing must not start an upload. No `KeepAlive`: the
/// job exits after one pass.
const ARCHIVE_PLIST_TEMPLATE: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>__LABEL__</string>
  <key>ProgramArguments</key>
  <array>
    <string>__TM__</string>
    <string>archive</string>
    <string>run</string>
  </array>
  <key>StartCalendarInterval</key>
  <dict>
    <key>Hour</key>
    <integer>__HOUR__</integer>
    <key>Minute</key>
    <integer>__MINUTE__</integer>
  </dict>
  <key>ProcessType</key>
  <string>Background</string>
  <key>StandardOutPath</key>
  <string>__HOME__/.trusty-mpm/logs/archive.stdout.log</string>
  <key>StandardErrorPath</key>
  <string>__HOME__/.trusty-mpm/logs/archive.stderr.log</string>
</dict>
</plist>
"#;

/// Render the archive LaunchAgent plist for `home` and the `tm` binary path.
///
/// Test: `archive_plist_runs_tm_archive_run_daily`,
/// `archive_plist_escapes_paths`.
pub fn fill_archive_template(home: &str, tm_path: &str) -> String {
    ARCHIVE_PLIST_TEMPLATE
        .replace("__LABEL__", trusty_common::launchd_labels::ARCHIVE)
        .replace("__TM__", &xml_escape(tm_path))
        .replace("__HOME__", &xml_escape(home))
        .replace("__HOUR__", &ARCHIVE_HOUR.to_string())
        .replace("__MINUTE__", &ARCHIVE_MINUTE.to_string())
}

/// Escape the five XML special characters in a plist `<string>` value.
fn xml_escape(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// Where the plist lives under `home`.
pub fn archive_plist_path(home: &Path) -> PathBuf {
    home.join("Library")
        .join("LaunchAgents")
        .join(format!("{}.plist", trusty_common::launchd_labels::ARCHIVE))
}

/// Write the archive plist and bootstrap it.
///
/// What: renders for `target.home` and `tm_path`, creates the log and
/// LaunchAgents directories, writes the plist, boots the label out (ignored)
/// and bootstraps it into `target.domain`. Returns the plist path.
/// Test: `install_archive_plist_for_writes_and_bootstraps_through_the_stub`,
/// `install_archive_plist_for_surfaces_a_bootstrap_failure`.
///
/// # Errors
/// A non-UTF-8 path, a directory or file that cannot be written, or a failed
/// `launchctl bootstrap`.
pub fn install_archive_plist_for(
    target: &SupervisorTarget<'_>,
    tm_path: &Path,
) -> anyhow::Result<PathBuf> {
    use anyhow::Context as _;

    let home = target
        .home
        .to_str()
        .context("home directory path is not valid UTF-8")?;
    let tm = tm_path
        .to_str()
        .context("tm binary path is not valid UTF-8")?;
    // #12739: matches the template's `__HOME__/.trusty-mpm/logs`, as `fill_template` does.
    let log_dir = target
        .home
        .join(trusty_common::install_paths::MPM_DIR_NAME)
        .join("logs");
    let plist_path = archive_plist_path(&target.home);
    std::fs::create_dir_all(&log_dir)
        .with_context(|| format!("creating log directory {}", log_dir.display()))?;
    if let Some(parent) = plist_path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating LaunchAgents dir {}", parent.display()))?;
    }
    std::fs::write(&plist_path, fill_archive_template(home, tm))
        .with_context(|| format!("writing plist to {}", plist_path.display()))?;
    target.launchctl.bootout(&target.domain, &plist_path);
    target
        .launchctl
        .bootstrap(&target.domain, &plist_path)
        .map_err(|stderr| anyhow::anyhow!("launchctl bootstrap failed: {stderr}"))?;
    Ok(plist_path)
}

/// `tctl archive-agent [--install] [--tm-path <path>]`.
///
/// Why / What: without `--install`, prints the plist and changes nothing.
/// With it, installs for the live user ([`install_archive_plist_for`] against
/// the real home, `gui/<uid>` and `launchctl`); macOS only. The `tm` path
/// defaults to the one found on `PATH`.
/// Test: not exercised directly — it is the live target #3551 keeps tests
/// away from; its logic is [`fill_archive_template`] and
/// [`install_archive_plist_for`].
///
/// # Errors
/// No home directory, no `tm` binary found, or an install failure.
pub fn run_archive_agent(install: bool, tm_path: Option<PathBuf>) -> anyhow::Result<()> {
    let home = dirs::home_dir().ok_or_else(|| anyhow::anyhow!("cannot determine home"))?;
    let tm = match tm_path {
        Some(p) => p,
        None => trusty_common::bin_resolve::resolve_binary("tm")
            .ok_or_else(|| anyhow::anyhow!("`tm` not found; pass --tm-path"))?,
    };
    if !install {
        print!(
            "{}",
            fill_archive_template(&home.to_string_lossy(), &tm.to_string_lossy())
        );
        return Ok(());
    }
    #[cfg(target_os = "macos")]
    {
        let launchctl = super::plist_bootstrap::RealLaunchctl;
        let target = SupervisorTarget::production(&launchctl)?;
        let path = install_archive_plist_for(&target, &tm)?;
        println!("installed {}", path.display());
        Ok(())
    }
    #[cfg(not(target_os = "macos"))]
    {
        anyhow::bail!("the archive LaunchAgent is macOS-only")
    }
}

#[cfg(test)]
#[path = "archive_plist_tests.rs"]
mod tests;
