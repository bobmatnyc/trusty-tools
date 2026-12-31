//! The hosts a worker session's sandbox lets its Bash reach, read from data
//! (#14843, owner ruling 2026-12-31 05:15Z).
//!
//! Why: the Claude Code network filter cannot be switched off while the
//! filesystem deny stays, so a worker reaches only listed hosts. The list
//! must change without a code change.
//! What: [`DEFAULT_LIST`] is `assets/worker-allowed-domains.txt`, embedded;
//! [`override_path`] is `worker-allowed-domains.txt` in tm's config dir
//! (`~/.trusty-tools/trusty-mpm/`). [`worker_allowed_domains`] loads the
//! override when it exists and is good, else the default; [`parse_domains`]
//! is the format. Only the worker policy reads it
//! (`crate::core::worker_sandbox::worker_policy`); the agent role keeps
//! `crate::core::session_launch::ALLOWED_DOMAINS`.
//! Test: `worker_domains_tests.rs`.

use std::path::{Path, PathBuf};

/// The embedded default list, in the [`parse_domains`] format.
pub const DEFAULT_LIST: &str = include_str!("../../assets/worker-allowed-domains.txt");

/// The override file's name in tm's config dir.
pub const OVERRIDE_FILE: &str = "worker-allowed-domains.txt";

/// The hosts in `text`, one per line (#14843).
///
/// What: text after `#` is a comment; blank lines are skipped. A host is
/// lowercase ASCII letters, digits, `-` and `.`, with an optional leading
/// `*.` and an optional `:port` (1-65535), as
/// `sandbox.network.allowedDomains` accepts; a bare `*` is not a host.
///
/// # Errors
///
/// The first bad line, numbered, or "no host" for a list with none.
///
/// Test: `the_list_loads_and_skips_comments_and_blank_lines_14843`,
/// `a_bad_line_is_refused_14843`.
pub fn parse_domains(text: &str) -> Result<Vec<String>, String> {
    let mut hosts = Vec::new();
    for (n, line) in text.lines().enumerate() {
        let host = line.split('#').next().unwrap_or("").trim();
        if host.is_empty() {
            continue;
        }
        if !valid_host(host) {
            return Err(format!("line {}: `{host}` is not a host", n + 1));
        }
        hosts.push(host.to_owned());
    }
    if hosts.is_empty() {
        return Err("no host".to_owned());
    }
    Ok(hosts)
}

/// Whether `host` is one `allowedDomains` entry: `[*.]name[:port]`.
fn valid_host(host: &str) -> bool {
    let (name, port) = match host.rsplit_once(':') {
        Some((name, port)) => (name, Some(port)),
        None => (host, None),
    };
    if port.is_some_and(|p| !p.parse::<u16>().is_ok_and(|p| p != 0)) {
        return false;
    }
    let name = name.strip_prefix("*.").unwrap_or(name);
    !name.is_empty()
        && name.split('.').all(|label| {
            !label.is_empty()
                && label
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}

/// The override file's path, when tm's config dir resolves.
pub fn override_path() -> Option<PathBuf> {
    trusty_common::crate_config::crate_config_dir(crate::core::trusty_tools_config::CRATE_NAME)
        .map(|dir| dir.join(OVERRIDE_FILE))
}

/// The worker's allowed hosts: [`worker_allowed_domains_at`] over
/// [`override_path`].
///
/// Test: `the_worker_payload_carries_the_list_14843`.
pub fn worker_allowed_domains() -> Vec<String> {
    worker_allowed_domains_at(override_path().as_deref())
}

/// The hosts in the override at `path` when it exists and parses, else
/// [`DEFAULT_LIST`] (#14843).
///
/// What: a missing file uses the default quietly (debug log); an unreadable,
/// bad or empty one logs a warning naming it and uses the default. Never an
/// empty list.
/// Test: `a_bad_or_missing_override_falls_back_to_the_default_14843`,
/// `a_good_override_replaces_the_default_14843`.
pub fn worker_allowed_domains_at(path: Option<&Path>) -> Vec<String> {
    let default = || parse_domains(DEFAULT_LIST).expect("the embedded worker host list parses");
    let Some(path) = path else {
        tracing::debug!("#14843: no tm config dir; the default worker host list applies");
        return default();
    };
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            tracing::debug!(
                "#14843: no {}; the default worker host list applies",
                path.display()
            );
            return default();
        }
        Err(e) => {
            tracing::warn!(
                "#14843: {} cannot be read ({e}); the default worker host list applies",
                path.display()
            );
            return default();
        }
    };
    parse_domains(&text).unwrap_or_else(|why| {
        tracing::warn!(
            "#14843: {} is bad ({why}); the default worker host list applies",
            path.display()
        );
        default()
    })
}

#[cfg(test)]
#[path = "worker_domains_tests.rs"]
mod tests;
