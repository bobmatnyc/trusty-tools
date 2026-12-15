//! The tailnet guard names: `tailnet_name()` and `allowed_names()` of
//! `dashboard-serve.py` (#12717 PR3a-1).
//!
//! Why: a write or a key-names refresh whose `Origin` is the host's tailnet
//! name must be admitted exactly as the Python server decided it; the mount
//! passed no names, so `https://<name>` was refused and `/config.json` named
//! no tailnet link.
//! What: [`lookup`] finds the tailscale CLI (the first `tailscale` on `PATH`,
//! else the app bundle's), runs `status --json` bounded to
//! [`STATUS_TIMEOUT_S`], and reads `Self.DNSName` (trailing dot stripped,
//! lower-cased). Any failure (no CLI, non-zero exit, timeout, bad JSON, no
//! name) is `None`: the guard fails closed to loopback only. [`names`] is
//! `allowed_names(extra, lookup)` over the same lookup. The lookup is a seam
//! ([`Run`]) so tests supply fixture names and never run a CLI.
//! Test: `tailnet_lookup_reads_self_dnsname`, `tailnet_lookup_fails_closed`,
//! `tailnet_origin_is_admitted_for_the_looked_up_name_only`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use super::EnvFn;
use crate::dashboard::serve::guard::allowed_names;
use crate::poller::tailscale::TAILSCALE_CLI;

/// `timeout=10` of the Python's `subprocess.run`.
pub const STATUS_TIMEOUT_S: u64 = 10;

/// Runs `<cli> status --json`: its stdout when it exits 0, else `None`.
pub type Run<'a> = &'a dyn Fn(&Path) -> Option<String>;

/// The first `tailscale` executable on `path`, else the app bundle's CLI
/// when it is executable.
fn find_cli(path: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let exec = |p: &Path| {
        std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    };
    std::env::split_paths(path)
        .map(|d| d.join("tailscale"))
        .find(|p| exec(p))
        .or_else(|| {
            let bundled = PathBuf::from(TAILSCALE_CLI);
            exec(&bundled).then_some(bundled)
        })
}

/// `tailnet_name()`: this host's MagicDNS name, or `None` (fail closed).
///
/// Test: `tailnet_lookup_reads_self_dnsname`, `tailnet_lookup_fails_closed`.
pub fn lookup(cli: Option<PathBuf>, run: Run<'_>) -> Option<String> {
    let out = run(&cli?)?;
    let v: serde_json::Value = serde_json::from_str(&out).ok()?;
    let name = v.get("Self")?.get("DNSName")?.as_str()?;
    let name = name.trim_end_matches('.').to_lowercase();
    (!name.is_empty()).then_some(name)
}

/// The real `status --json` run: stdin closed, [`STATUS_TIMEOUT_S`] bound.
fn run_status(cli: &Path) -> Option<String> {
    let mut cmd = std::process::Command::new(cli);
    cmd.args(["status", "--json"]);
    let done = crate::process::run_bounded(cmd, Duration::from_secs(STATUS_TIMEOUT_S)).ok()?;
    done.status
        .success()
        .then(|| String::from_utf8_lossy(&done.stdout).into_owned())
}

/// `allowed_names(extra, lookup)` with the real CLI lookup (the process
/// `PATH` read through `env`); `extra` are `--allow-host` style names.
pub fn names(extra: &[String], env: &EnvFn) -> Vec<String> {
    let path = env("PATH").unwrap_or_default();
    let found = lookup(find_cli(&path), &run_status);
    allowed_names(extra, found.as_deref())
}

#[cfg(test)]
#[path = "tailnet_tests.rs"]
mod tests;
