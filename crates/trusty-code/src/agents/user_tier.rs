//! The user-level agent tier: Claude Code's and trusty-mpm's agents (#12707).
//!
//! Why: the roster trusty-mpm deploys into its managed config folder, and a
//! Claude Code user dir named by `CLAUDE_CONFIG_DIR` or the install file
//! (never an implicit `~/.claude`, #12779), must reach tcode's catalog. They sit below
//! the project's own agents directory and above the bundled roster.
//! What: [`resolve_user_agent`] finds one name across the ordered user-tier
//! directories; [`discover_user_agents`] lists them, first directory winning a
//! name. A malformed file is skipped with a `warn` and the lookup falls through
//! to the next directory, then to the bundled roster. A trusty-mpm-deployed
//! copy of a bundled roster agent is skipped too ([`is_framework_roster_copy`]),
//! so the roster keeps tcode's model and grant overrides. `BASE-*` templates
//! are never listed. Read-only.
//! Test: `agents::user_tier_tests::*`.

use std::path::{Path, PathBuf};

use trusty_agents_common::agents::metadata::agent_metadata_from_str;
use trusty_agents_common::agents::provenance::Provenance;

use super::{AgentConfig, discover_agents, md_loader};

/// The process's user-tier agent directories, highest precedence first.
///
/// What: `crate::paths::mpm::user_tier_dirs("agents")`.
pub fn process_user_agent_dirs() -> Vec<PathBuf> {
    crate::paths::mpm::user_tier_dirs("agents")
}

/// Load `<dir>/<name>.md` from the first user-tier directory where it parses.
///
/// What: `None` when no directory holds a parseable file of that name. A file
/// that fails to parse is logged at `warn` and skipped.
/// Test: `agents::user_tier_tests::user_agent_appears_when_project_and_bundled_miss`,
/// `agents::user_tier_tests::malformed_user_agent_is_skipped_not_fatal`.
pub fn resolve_user_agent(dirs: &[PathBuf], name: &str) -> Option<(PathBuf, AgentConfig)> {
    dirs.iter().find_map(|dir| {
        let path = dir.join(format!("{name}.md"));
        if !path.is_file() || is_framework_roster_copy(&path, name) {
            return None;
        }
        load_or_warn(&path, name).map(|cfg| (path, cfg))
    })
}

/// Every parseable user-tier agent, first directory winning a name, sorted.
///
/// Test: `agents::user_tier_tests::claude_user_dir_beats_mpm_config_dir`.
pub fn discover_user_agents(dirs: &[PathBuf]) -> Vec<(String, PathBuf, AgentConfig)> {
    let mut out: Vec<(String, PathBuf, AgentConfig)> = Vec::new();
    for dir in dirs {
        for (name, path) in discover_agents(dir) {
            // #12707: `BASE-*` are extends-sources, never catalog entries.
            if out.iter().any(|(n, _, _)| *n == name)
                || super::protocol::is_base_agent(&name)
                || is_framework_roster_copy(&path, &name)
            {
                continue;
            }
            if let Some(cfg) = load_or_warn(&path, &name) {
                out.push((name, path, cfg));
            }
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// Whether `path` is trusty-mpm's deployed copy of a bundled roster agent.
///
/// Why (#12707): the bundled roster carries tcode-only overrides — the
/// `ROSTER_MODEL_OVERRIDES` model, the `ROSTER_FLOOR` grant and the
/// unrestricted roster grant — that a deployed copy loaded through
/// `load_md_agent` would drop. Skipping the copy lets the bundle answer, so
/// the result is the bundled agent by construction. An operator's own file
/// (any other provenance, or none) still overrides.
/// What: `true` when `name` is a `DEFAULT_AGENTS` name and the file's front
/// matter declares `provenance: framework-owned`. An unreadable file is
/// `false`; the load that follows reports it.
/// Test: `agents::user_tier::user_tier_tests::framework_roster_copy_keeps_the_ergo_override_and_floor`,
/// `agents::user_tier::user_tier_tests::framework_research_copy_keeps_the_unrestricted_grant`,
/// `agents::user_tier::user_tier_tests::user_authored_roster_name_still_overrides`.
pub fn is_framework_roster_copy(path: &Path, name: &str) -> bool {
    // #12707: ignore ASCII case — case-insensitive APFS opens `engineer.md`
    // for `Engineer`.
    if !crate::assets::DEFAULT_AGENTS
        .iter()
        .any(|a| a.name().eq_ignore_ascii_case(name))
    {
        return false;
    }
    let Ok(raw) = std::fs::read_to_string(path) else {
        return false;
    };
    let skip = agent_metadata_from_str(&raw).provenance == Some(Provenance::FrameworkOwned);
    if skip {
        tracing::debug!(
            path = %path.display(),
            "user-tier '{name}' is a framework-owned roster copy; the bundled agent answers"
        );
    }
    skip
}

/// Parse one user-tier agent file, logging and skipping a failure.
fn load_or_warn(path: &Path, name: &str) -> Option<AgentConfig> {
    md_loader::load_md_agent(path)
        .inspect_err(|e| {
            tracing::warn!(
                path = %path.display(),
                "skipping user-level agent '{name}': {e}"
            );
        })
        .ok()
}

#[cfg(test)]
#[path = "user_tier_tests.rs"]
mod user_tier_tests;
