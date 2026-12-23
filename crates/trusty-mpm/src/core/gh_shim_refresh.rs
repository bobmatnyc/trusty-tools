//! Re-render every existing gh shim to the current template at daemon start
//! (#12107).
//!
//! Why: [`crate::core::gh_session_shim::write_gh_shim`] runs only when a
//! pinned session launches, so a template change (#11803) never reached a pin
//! that had not spawned since the upgrade.
//! What: [`refresh_gh_shims`] walks `<state_root>/gh-shim/*/gh`, reads the
//! login, host, config dir and real gh path back out of each shim's own text,
//! and rewrites the shim through `write_gh_shim` when it differs. No gh, no
//! keyring, no network: the shim is the one on-disk record of the config dir
//! the launch proved and the real gh it found (the pin registry holds neither).
//! Test: `gh_shim_refresh_tests.rs`.

use std::path::{Path, PathBuf};

use crate::core::gh_login_verify::VerifiedLogin;
use crate::core::gh_session_shim::{
    SHIM_TOKEN_BOUND_SECS, shim_dir, shim_root, shim_script, write_gh_shim,
};

/// The header line every tm shim carries, up to the login.
const SHIM_HEADER: &str = "# trusty-mpm gh credential shim (#9750) for gh account '";

/// What one [`refresh_gh_shims`] pass did, per shim dir.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ShimRefreshReport {
    /// Shims rewritten to the current template.
    pub refreshed: Vec<PathBuf>,
    /// Shims already on the current template, left untouched.
    pub current: Vec<PathBuf>,
    /// Shims left byte-for-byte in place, each with the reason.
    pub failed: Vec<(PathBuf, String)>,
}

/// The values a shim was rendered from, read back out of its text.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ParsedShim {
    pub(crate) verified: VerifiedLogin,
    pub(crate) real_gh: PathBuf,
}

/// The text between `open` and the next `'` in `line`, or `None`.
fn single_quoted_after<'a>(line: &'a str, open: &str) -> Option<&'a str> {
    let start = line.find(open)? + open.len();
    let rest = &line[start..];
    rest.find('\'').map(|end| &rest[..end])
}

/// Read a shim's login, host, config dir and real gh back out of `text`.
///
/// Why: the refresh must not guess or re-probe any value (#12107, AC 2).
/// What: needs `#!/bin/sh`, the [`SHIM_HEADER`] line, exactly one
/// `real='<path>'` line and exactly one `auth token` line naming
/// `GH_CONFIG_DIR`, `--hostname` and `--user`. The header's login and host
/// must agree with the `auth token` line. `Err` names what is missing.
/// Test: `parse_shim_reads_back_what_shim_script_wrote`,
/// `an_unparseable_shim_is_kept_byte_for_byte_and_the_rest_refresh`.
pub(crate) fn parse_shim(text: &str) -> Result<ParsedShim, String> {
    let mut lines = text.lines();
    if lines.next() != Some("#!/bin/sh") {
        return Err("it does not start with #!/bin/sh".into());
    }
    let header = lines
        .next()
        .and_then(|l| l.strip_prefix(SHIM_HEADER))
        .ok_or("it has no trusty-mpm gh shim header")?;
    let (head_login, head_host) = header
        .strip_suffix('.')
        .and_then(|h| h.split_once("' on "))
        .ok_or("its header names no login and host")?;
    let reals: Vec<&str> = text
        .lines()
        .filter_map(|l| l.strip_prefix("real='")?.strip_suffix('\''))
        .collect();
    let [real] = reals.as_slice() else {
        return Err(format!("it has {} real='…' lines, not one", reals.len()));
    };
    let tokens: Vec<&str> = text
        .lines()
        .filter(|l| l.contains("\"$real\" auth token --hostname '"))
        .collect();
    let [token] = tokens.as_slice() else {
        return Err(format!("it has {} auth token lines, not one", tokens.len()));
    };
    let field = |open: &str| {
        single_quoted_after(token, open).ok_or_else(|| format!("its auth token line has no {open}"))
    };
    let config_dir = field("GH_CONFIG_DIR='")?;
    let host = field("--hostname '")?;
    let login = field("--user '")?;
    if login != head_login || host != head_host {
        return Err("its header and its auth token line name different accounts".into());
    }
    Ok(ParsedShim {
        verified: VerifiedLogin {
            login: login.to_string(),
            host: host.to_string(),
            config_dir: PathBuf::from(config_dir),
        },
        real_gh: PathBuf::from(real),
    })
}

/// Bring the one shim in `dir` to the current template.
///
/// What: `Ok(true)` rewritten, `Ok(false)` already current. The dir's own name
/// must be the one [`shim_dir`] derives from the parsed values, so a shim is
/// only ever rewritten in place. Every `Err` leaves the file as it was.
fn refresh_one(state_root: &Path, dir: &Path) -> Result<bool, String> {
    let target = dir.join("gh");
    let text = std::fs::read_to_string(&target)
        .map_err(|e| format!("cannot read {} ({e})", target.display()))?;
    let parsed = parse_shim(&text).map_err(|e| format!("cannot parse it: {e}"))?;
    if shim_dir(state_root, &parsed.verified) != dir {
        return Err("its login, host and config dir do not match its dir name".into());
    }
    let script = shim_script(
        &parsed.verified,
        &parsed.real_gh,
        &shim_root(state_root),
        SHIM_TOKEN_BOUND_SECS,
    )?;
    if script == text {
        return Ok(false);
    }
    write_gh_shim(
        state_root,
        &parsed.verified,
        &parsed.real_gh,
        SHIM_TOKEN_BOUND_SECS,
    )?;
    Ok(true)
}

/// Re-render every shim under `state_root` whose text is not the current
/// template; run once at daemon start (#12107).
///
/// Why: see the module docs — a template change must reach every pin, not
/// only the ones that spawn again.
/// What: each subdirectory of the shim root holding a `gh` file is refreshed
/// on its own. A shim that cannot be read, parsed, matched to its dir name or
/// written is logged at warn, left in place and never deleted; the walk goes
/// on. A missing shim root is an empty report. Writes are atomic and 0755 in a
/// 0700 dir ([`write_gh_shim`]); a current shim is not touched, so a second
/// pass changes nothing. Never fails: the report carries every failure.
/// Test: `a_pre_11803_shim_is_rerendered_to_the_current_template`,
/// `a_second_refresh_leaves_content_and_mtime_unchanged`,
/// `an_unparseable_shim_is_kept_byte_for_byte_and_the_rest_refresh`,
/// `a_failed_write_keeps_the_original_and_the_rest_refresh`,
/// `a_shim_whose_dir_name_disagrees_is_kept`,
/// `a_missing_shim_root_is_an_empty_report`.
pub fn refresh_gh_shims(state_root: &Path) -> ShimRefreshReport {
    let root = shim_root(state_root);
    let mut report = ShimRefreshReport::default();
    let entries = match std::fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return report,
        Err(e) => {
            let why = format!("cannot list {} ({e})", root.display());
            tracing::warn!("gh shim refresh: {why}; no shim was refreshed");
            report.failed.push((root, why));
            return report;
        }
    };
    let mut dirs: Vec<PathBuf> = entries
        .filter_map(|entry| match entry {
            Ok(entry) => Some(entry),
            Err(e) => {
                tracing::warn!(
                    "gh shim refresh: cannot read an entry of {}: {e}",
                    root.display()
                );
                None
            }
        })
        .filter(|entry| entry.file_type().is_ok_and(|t| t.is_dir()))
        .map(|entry| entry.path())
        .filter(|dir| dir.join("gh").exists())
        .collect();
    dirs.sort();
    for dir in dirs {
        match refresh_one(state_root, &dir) {
            Ok(true) => {
                tracing::info!(
                    "gh shim refresh: rewrote {} to the current template",
                    dir.display()
                );
                report.refreshed.push(dir);
            }
            Ok(false) => report.current.push(dir),
            Err(why) => {
                tracing::warn!("gh shim refresh: kept {} unchanged: {why}", dir.display());
                report.failed.push((dir, why));
            }
        }
    }
    report
}

// The fixtures set unix modes; tm's shim is a POSIX `sh` script.
#[cfg(all(test, unix))]
#[path = "gh_shim_refresh_tests.rs"]
mod gh_shim_refresh_tests;
