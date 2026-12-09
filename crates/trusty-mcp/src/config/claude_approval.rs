//! Claude Code's own approval state for a project's `.mcp.json` (#7892, #12707).
//!
//! Why: trusty-mpm hands `<cwd>/.mcp.json` to Claude Code's native approval
//! flow — `enableAllProjectMcpServers`, `enabledMcpjsonServers` /
//! `disabledMcpjsonServers`, or the interactive prompt (#7892). `tcode` must
//! load a project's `.mcp.json` servers under that SAME decision, not a second
//! trust store (#12707). trusty-code cannot depend on trusty-mpm, so the pure
//! resolver lives here and both crates call it.
//!
//! What: [`project_mcp_state`] is trusty-mpm's diagnostic read, moved
//! unchanged from `trusty_mpm::core::project_mcp_approval`: fail-quiet, and it
//! consults the repo-tracked `<cwd>/.claude/settings*.json` tiers because
//! Claude Code itself does. [`operator_approval_tiers`] is the stricter read
//! `tcode` gates on: only the operator-owned tiers in the managed config dir,
//! the `projects` record matched on the literal AND the canonical cwd, and an
//! unreadable or unparseable file is an error rather than "no information".
//! [`resolve_approval`] is the first-match precedence rule the diagnostic read
//! uses; `tcode` gates on [`resolve_operator_approval`], where a refusal in any
//! tier is final.
//!
//! ONE CAVEAT WORTH SAYING PLAINLY: tm's non-interactive panes run
//! `--dangerously-skip-permissions`, and a non-interactive Claude Code session
//! cannot show the `.mcp.json` prompt at all — for those sessions
//! [`Approval::Prompt`] means "connects without asking", not "waits". `tcode`
//! does NOT follow that posture: it loads only [`Approval::Enabled`].
//! Test: `crates/trusty-mpm/src/core/project_mcp_approval_tests.rs`;
//! `crates/trusty-code/src/mcp/tests/mcp_json_tests.rs`.

use std::path::Path;

use serde_json::Value;

use super::McpConfigError;

/// The Claude Code project-scope MCP file name.
pub const MCP_JSON: &str = ".mcp.json";

/// What Claude Code will do with one `.mcp.json` entry.
///
/// Why: three states, not two — "not yet decided" is the common one on a fresh
/// clone and reads very differently from a refusal.
/// What: `Enabled` from `enableAllProjectMcpServers` or an `enabled` list;
/// `Disabled` from a `disabled` list; `Prompt` when no tier names it.
/// Test: `crates/trusty-mpm/src/core/project_mcp_approval_tests.rs` —
/// `approval_prefers_the_project_tier`, `approval_defaults_to_prompt`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Approval {
    /// Approved — the session connects it.
    Enabled,
    /// Refused — the session does not connect it.
    Disabled,
    /// Undecided: Claude Code asks, or connects unasked in a headless pane.
    Prompt,
}

impl Approval {
    /// The one-word label `tm mcp list` and `tm doctor` print.
    ///
    /// Why: both surfaces render the same column, so the wording lives once.
    /// Test: `crates/trusty-mpm/src/core/project_mcp_approval_tests.rs` —
    /// `approval_defaults_to_prompt`.
    pub fn label(self) -> &'static str {
        match self {
            Self::Enabled => "approved",
            Self::Disabled => "refused",
            Self::Prompt => "unapproved",
        }
    }
}

/// One `.mcp.json` entry and the state Claude Code holds for it.
///
/// Test: `crates/trusty-mpm/src/core/project_mcp_approval_tests.rs` —
/// `project_mcp_state_reports_each_declared_server`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectMcpServer {
    /// The name as `.mcp.json` declares it.
    pub name: String,
    /// What Claude Code will do with it.
    pub approval: Approval,
}

/// Read `<cwd>/.mcp.json` and resolve each entry's Claude Code approval.
///
/// Why: the one place trusty-mpm's diagnostic surfaces learn what the project
/// half of the session will actually load.
/// What: an empty vector when the project declares nothing (or the file will
/// not parse); otherwise one entry per declared name, sorted, each resolved
/// against `<cwd>/.claude/settings.local.json`, `<cwd>/.claude/settings.json`
/// and `<config_dir>/settings.json` in that order, then against the per-project
/// record Claude Code keeps in `<config_dir>/.claude.json`, keyed by the
/// literal cwd.
/// Test: `crates/trusty-mpm/src/core/project_mcp_approval_tests.rs` —
/// `project_mcp_state_reports_each_declared_server`,
/// `project_mcp_state_is_empty_without_an_mcp_json`,
/// `project_mcp_state_honours_enable_all`.
pub fn project_mcp_state(cwd: &Path, config_dir: &Path) -> Vec<ProjectMcpServer> {
    let mut names = match read_json(&cwd.join(MCP_JSON)) {
        Some(v) => v
            .get("mcpServers")
            .and_then(Value::as_object)
            .map(|m| m.keys().cloned().collect::<Vec<_>>())
            .unwrap_or_default(),
        None => Vec::new(),
    };
    names.sort();
    if names.is_empty() {
        return Vec::new();
    }
    let tiers = approval_tiers(cwd, config_dir);
    names
        .into_iter()
        .map(|name| ProjectMcpServer {
            approval: resolve_approval(&name, &tiers),
            name,
        })
        .collect()
}

/// The settings objects Claude Code consults, most specific first.
///
/// Why: the precedence is Claude Code's, not tm's, so it is expressed as an
/// ordered list of whole objects and the first tier that NAMES a server wins —
/// rather than as a merged map, which would lose which tier decided.
/// What: project `settings.local.json`, project `settings.json`, the managed
/// `settings.json`, then the `projects.<cwd>` entry of the managed
/// `.claude.json` where Claude Code records prompt answers.
/// Test: `crates/trusty-mpm/src/core/project_mcp_approval_tests.rs` —
/// `approval_prefers_the_project_tier`.
fn approval_tiers(cwd: &Path, config_dir: &Path) -> Vec<Value> {
    let mut tiers: Vec<Value> = [
        cwd.join(".claude").join("settings.local.json"),
        cwd.join(".claude").join("settings.json"),
        config_dir.join("settings.json"),
    ]
    .iter()
    .filter_map(|p| read_json(p))
    .collect();
    if let Some(record) = read_json(&config_dir.join(".claude.json"))
        .and_then(|v| v.get("projects").cloned())
        .and_then(|p| p.get(cwd.to_string_lossy().as_ref()).cloned())
    {
        tiers.push(record);
    }
    tiers
}

/// The operator-owned approval tiers for `cwd`, most specific first.
///
/// Why: #12707 — `tcode` RUNS what this approves, so a repo must not be able
/// to approve itself, and a broken approval file must not read as "nothing
/// decided". Both differ deliberately from [`project_mcp_state`], which only
/// reports.
/// What: `<config_dir>/settings.json`, then the `projects` record of
/// `<config_dir>/.claude.json` keyed by the literal `cwd`, or, failing that, by
/// its canonical form. The repo-tracked `<cwd>/.claude/settings*.json` tiers
/// are NOT read. An absent file contributes nothing; a file that exists but
/// cannot be read or parsed is `Err`, naming the path.
/// Test: `crates/trusty-code/src/mcp/tests/mcp_json_tests.rs` —
/// `the_repo_tier_cannot_approve_itself`,
/// `the_project_record_matches_the_literal_and_the_canonical_cwd`,
/// `an_unreadable_approval_file_is_an_issue_and_loads_nothing`.
pub fn operator_approval_tiers(
    cwd: &Path,
    config_dir: &Path,
) -> Result<Vec<Value>, McpConfigError> {
    let mut tiers = Vec::new();
    if let Some(settings) = read_json_strict(&config_dir.join("settings.json"))? {
        tiers.push(settings);
    }
    let Some(claude) = read_json_strict(&config_dir.join(".claude.json"))? else {
        return Ok(tiers);
    };
    let projects = claude.get("projects");
    let literal = cwd.to_string_lossy();
    let canonical = std::fs::canonicalize(cwd)
        .map(|p| p.to_string_lossy().into_owned())
        .ok();
    let record = projects
        .and_then(|p| p.get(literal.as_ref()))
        .or_else(|| canonical.and_then(|c| projects.and_then(|p| p.get(c.as_str()))));
    if let Some(record) = record {
        tiers.push(record.clone());
    }
    Ok(tiers)
}

/// Resolve one name against the ordered tiers.
///
/// Why: `enableAllProjectMcpServers` is a blanket yes, but a tier that names
/// the server explicitly is more specific than a blanket flag in the SAME tier,
/// so the disabled/enabled lists are checked first within each tier.
/// Test: `crates/trusty-mpm/src/core/project_mcp_approval_tests.rs` —
/// `approval_prefers_the_project_tier`, `project_mcp_state_honours_enable_all`.
pub fn resolve_approval(name: &str, tiers: &[Value]) -> Approval {
    for tier in tiers {
        if names_server(tier, "disabledMcpjsonServers", name) {
            return Approval::Disabled;
        }
        if names_server(tier, "enabledMcpjsonServers", name) {
            return Approval::Enabled;
        }
        if tier
            .get("enableAllProjectMcpServers")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            return Approval::Enabled;
        }
    }
    Approval::Prompt
}

/// Resolve one name for a gate that RUNS what it approves.
///
/// Why: #12707 — under [`resolve_approval`]'s first-match-wins order a blanket
/// `enableAllProjectMcpServers` (or an `enabledMcpjsonServers` entry) in the
/// managed `settings.json` decides before the loop reaches the project's
/// `.claude.json` record, where a refusal at the prompt lands. A server the
/// operator refused in this project would then start.
/// What: `Disabled` when ANY tier's `disabledMcpjsonServers` names `name`,
/// whatever the other tiers enable; otherwise [`resolve_approval`], which can
/// then only answer `Enabled` or `Prompt`.
/// Test: `crates/trusty-code/src/mcp/tests/mcp_json_tests.rs` —
/// `a_project_refusal_beats_a_blanket_enable_in_settings`,
/// `a_refusal_in_one_tier_beats_an_enabled_list_in_another`,
/// `a_disabled_server_never_loads`.
pub fn resolve_operator_approval(name: &str, tiers: &[Value]) -> Approval {
    if tiers
        .iter()
        .any(|tier| names_server(tier, "disabledMcpjsonServers", name))
    {
        return Approval::Disabled;
    }
    resolve_approval(name, tiers)
}

/// Does `tier`'s `key` array contain `name`?
fn names_server(tier: &Value, key: &str, name: &str) -> bool {
    tier.get(key)
        .and_then(Value::as_array)
        .is_some_and(|list| list.iter().any(|v| v.as_str() == Some(name)))
}

/// Parse one JSON file, or `None` for anything that will not read or parse.
///
/// Why: every read in [`project_mcp_state`] is diagnostic, so a broken file
/// must degrade to "no information" rather than to an error.
/// Test: `crates/trusty-mpm/src/core/project_mcp_approval_tests.rs` —
/// `project_mcp_state_is_empty_without_an_mcp_json`.
fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

/// Parse one JSON file: `Ok(None)` when absent, `Err` when present but broken.
fn read_json_strict(path: &Path) -> Result<Option<Value>, McpConfigError> {
    let raw = match std::fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(McpConfigError::Io {
                path: path.to_path_buf(),
                source,
            });
        }
    };
    serde_json::from_str(&raw)
        .map(Some)
        .map_err(|e| McpConfigError::Parse {
            path: path.to_path_buf(),
            message: e.to_string(),
        })
}
