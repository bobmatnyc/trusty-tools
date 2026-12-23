//! The trust gate over the project tier (#5428).
//!
//! Why: `<project>/.trusty-code/mcp.toml` is REPO-TRACKED content. Honouring
//! an arbitrary `command` from it means anyone who can land a commit — or
//! anyone whose repo you clone — chooses a subprocess this harness spawns with
//! the operator's ambient credentials. That is remote code execution, and it
//! is the same vector `trusty_agents::mcp::shared::merge_mcp_json` gates
//! `.mcp.json` behind (#3266).
//!
//! What: the project tier may say WHICH of the operator's globally configured
//! servers this project uses, never WHAT a server runs. A `Disable` always
//! passes — switching a connector off can only reduce what runs. A `Set` passes
//! only when it is content-equivalent to a global entry of the same name.
//! "Content-equivalent" is exactly [`transport_equivalent`]: the identical
//! command, args and env for stdio, the identical url and headers for a remote
//! entry. Name-only matching is NOT sufficient; that would let a project keep a
//! trusted name and swap the command behind it, which is the whole attack.
//! Anything else is refused as an [`McpIssue`] whose remedy names the global
//! file — the operator's own file, which they alone write.
//!
//! An accepted `Set` contributes exactly TWO things: its `name` (which matched)
//! and its `enabled` flag. `transport` is byte-identical by construction, and
//! `extensions` is DISCARDED and replaced with the global entry's — see
//! [`gate`]. `extensions` is an uninterpreted `serde_json` map every consumer
//! reads its own semantics out of (`trusty-agents` reads `auth`, `scopes` and
//! `discover` from it), so letting a repo-tracked file write it would hand that
//! file a second, unchecked channel into consumer behaviour — the same trust
//! boundary the transport comparison draws, walked around.
//!
//! // #5428: trust-by-content per the #7422/#3033 ruling.
//!
//! #12707: the Claude Code `.mcp.json` tier is gated PER SERVER by the
//! approval state trusty-mpm already defers to (#7892) — the operator-owned
//! `settings.json` and `.claude.json` in trusty-mpm's managed Claude config
//! dir, read through `trusty_mcp::config::claude_approval`. There is no second
//! trust store. See [`mcp_json_approvals`]. The `mcp.toml` rule above is
//! unchanged.
//!
//! Test: `super::tests::trust_tests` — the whole module;
//! `super::tests::mcp_json_tests` for the `.mcp.json` gate.

use std::path::{Path, PathBuf};

use trusty_mcp::config::McpConfigError;
use trusty_mcp::config::claude_approval::{
    Approval, operator_approval_tiers, resolve_operator_approval,
};

use trusty_mcp::config::{McpServerConfig, McpServerOverride, McpTransport};

use super::config::{McpIssue, McpTier, ProjectOverrides};

/// What the operator must do to let a refused entry through.
// #11821: message text only, never read as a path; the bytes are unchanged.
const REMEDY: &str = concat!(
    "Add this server to ~/.trusty-tools/mcp/servers.toml, the file only you ", // path-literal: allow
    "write. A project may choose among the servers configured there and ",
    "disable them; it may not introduce or alter a command this harness runs.",
);

/// Whether two transports describe the SAME connection, byte for byte.
///
/// Why: the trust decision turns on content, not on a name, so this is the
/// whole comparison the gate rests on. A partial comparison — command but not
/// args, url but not headers — would leave exactly the gap the gate exists to
/// close.
/// What: variants must match, and every field within them. `BTreeMap` equality
/// covers `env` and `headers` including key order-independence and arity.
/// Test: `super::tests::trust_tests::an_identical_stdio_entry_is_equivalent`,
/// `super::tests::trust_tests::a_differing_arg_is_not_equivalent`,
/// `super::tests::trust_tests::a_differing_env_value_is_not_equivalent`,
/// `super::tests::trust_tests::http_and_sse_at_the_same_url_are_not_equivalent`.
pub fn transport_equivalent(project: &McpTransport, global: &McpTransport) -> bool {
    match (project, global) {
        (
            McpTransport::Stdio {
                command: pc,
                args: pa,
                env: pe,
            },
            McpTransport::Stdio {
                command: gc,
                args: ga,
                env: ge,
            },
        ) => pc == gc && pa == ga && pe == ge,
        (
            McpTransport::Http {
                url: pu,
                headers: ph,
            },
            McpTransport::Http {
                url: gu,
                headers: gh,
            },
        ) => pu == gu && ph == gh,
        (
            McpTransport::Sse {
                url: pu,
                headers: ph,
            },
            McpTransport::Sse {
                url: gu,
                headers: gh,
            },
        ) => pu == gu && ph == gh,
        _ => false,
    }
}

/// Split the project's table into overrides the resolver may see and refusals.
///
/// Why: the single place the repo-content trust decision is made, so no caller
/// can reach `trusty_mcp::config::resolve` with an ungated project entry.
/// What: every `disabled` name becomes a `Disable` unconditionally. Every
/// `servers` entry becomes a `Set` only when a global entry of the same name
/// exists AND [`transport_equivalent`] holds — which still lets the project
/// flip `enabled`, because that field is outside the transport. Everything else
/// is refused with an [`McpIssue`] and a `tracing::warn!`. `project_path` names
/// the file in the finding and is never read here.
///
/// An accepted `Set` is emitted with the GLOBAL entry's `extensions`, not its
/// own: only `name` and `enabled` cross the boundary. See the module doc.
///
/// Disables are emitted BEFORE sets, matching
/// `trusty_agents::assistants::mcp::McpOverrides::as_overrides`, so a name in
/// both lists resolves as the more specific `Set` under the resolver's
/// left-to-right fold.
/// Test: `super::tests::trust_tests::a_matching_set_is_accepted`,
/// `super::tests::trust_tests::a_set_with_a_new_command_is_refused`,
/// `super::tests::trust_tests::a_set_naming_no_global_server_is_refused`,
/// `super::tests::trust_tests::a_set_may_re_enable_a_disabled_global_entry`,
/// `super::tests::trust_tests::a_set_cannot_smuggle_its_own_extensions`,
/// `super::tests::trust_tests::a_disable_always_passes`.
pub fn gate(
    global: &[McpServerConfig],
    overrides: &ProjectOverrides,
    project_path: &Path,
) -> (Vec<McpServerOverride>, Vec<McpIssue>) {
    let mut accepted = Vec::with_capacity(overrides.disabled.len() + overrides.servers.len());
    let mut refused = Vec::new();

    for name in &overrides.disabled {
        accepted.push(McpServerOverride::Disable { name: name.clone() });
    }

    for server in &overrides.servers {
        let Some(matching) = global.iter().find(|g| g.name == server.name) else {
            refused.push(refusal(
                project_path,
                &server.name,
                "names a server the shared MCP server file does not define",
            ));
            continue;
        };
        if !transport_equivalent(&server.transport, &matching.transport) {
            refused.push(refusal(
                project_path,
                &server.name,
                "redefines how that server is reached, which a project may not do",
            ));
            continue;
        }
        // #5428: extensions never cross the trust boundary. `transport` is
        // already byte-identical, so this keeps the project's `name` and
        // `enabled` and nothing else it wrote.
        let mut honoured = server.clone();
        honoured.extensions = matching.extensions.clone();
        accepted.push(McpServerOverride::Set(honoured));
    }

    (accepted, refused)
}

/// One refusal, logged and returned.
///
/// What: the detail names the server and what it tried, and NOTHING of the
/// transport — an `env` value or an auth header in a log line is the leak the
/// redacted `Debug` on `McpTransport` exists to prevent, and a refusal message
/// must not reintroduce it.
fn refusal(path: &Path, server: &str, what: &str) -> McpIssue {
    tracing::warn!(
        path = %path.display(),
        server = %server,
        "mcp: refusing a project-tier MCP entry that {what}",
    );
    McpIssue {
        tier: McpTier::Project,
        path: path.to_path_buf(),
        detail: format!("the project entry {server:?} {what}; it was not loaded"),
        remedy: REMEDY.to_string(),
    }
}

/// trusty-mpm's managed Claude config dir under a `.trusty-tools` dir.
///
/// Why: #12707 — the approval state `tcode` honours is the one trusty-mpm
/// sessions use, in `<tools_dir>/trusty-mpm/claude-config`
/// (`trusty_mpm::core::trusty_tools_config::managed_claude_config_dir`).
/// trusty-code cannot depend on trusty-mpm, so the two segments are spelled
/// here and pinned against `trusty_common::install_paths::InstallPaths::tools_dir`.
/// Test: `super::tests::config_tests::mpm_approval_dir_follows_install_paths`.
pub fn mpm_claude_config_dir(tools_dir: &Path) -> PathBuf {
    tools_dir.join("trusty-mpm").join("claude-config")
}

/// The managed Claude config dir that pairs with a shared `servers.toml` path.
///
/// Why: every loader takes the `servers.toml` path, which production builds
/// from `InstallPaths::config_dir` as `<tools_dir>/mcp/servers.toml`; deriving
/// the approval dir from it keeps one injected home covering both, so no test
/// reads the operator's real files.
/// What: `<servers.toml>/../../trusty-mpm/claude-config`.
/// Test: `super::tests::config_tests::mpm_approval_dir_follows_install_paths`.
pub fn approval_dir_for(global_path: &Path) -> PathBuf {
    let tools_dir = global_path
        .parent()
        .and_then(Path::parent)
        .unwrap_or_else(|| Path::new(""));
    mpm_claude_config_dir(tools_dir)
}

/// Which `.mcp.json` servers the operator has approved, plus the findings.
///
/// Why: #12707 — the single place the `.mcp.json` trust decision is made, on
/// the state trusty-mpm defers to rather than a second store.
/// What: reads `trusty_mcp::config::claude_approval::operator_approval_tiers`
/// (operator tiers only, so a repo's `.claude/settings*.json` cannot approve
/// itself; the `projects` record matched on the literal and canonical root)
/// and resolves each name with `resolve_operator_approval`, so a
/// `disabledMcpjsonServers` entry in ANY tier refuses the server whatever
/// another tier enables. `Enabled` is returned for loading. `Disabled`
/// never loads and is logged at `debug` only, because the operator chose it.
/// `Prompt` does not load, and every such name goes into ONE [`McpIssue`]
/// saying how to approve it in trusty-mpm. An approval file that exists but
/// cannot be read or parsed approves nothing and is one issue.
/// Test: `super::tests::mcp_json_tests::an_enabled_server_loads`,
/// `super::tests::mcp_json_tests::a_disabled_server_never_loads`,
/// `super::tests::mcp_json_tests::a_project_refusal_beats_a_blanket_enable_in_settings`,
/// `super::tests::mcp_json_tests::a_refusal_in_one_tier_beats_an_enabled_list_in_another`,
/// `super::tests::mcp_json_tests::an_undecided_server_does_not_load_and_is_reported`,
/// `super::tests::mcp_json_tests::the_repo_tier_cannot_approve_itself`,
/// `super::tests::mcp_json_tests::an_unreadable_approval_file_is_an_issue_and_loads_nothing`.
pub fn mcp_json_approvals(
    approval_dir: &Path,
    project_root: &Path,
    mcp_json_path: &Path,
    names: &[&str],
) -> (Vec<String>, Vec<McpIssue>) {
    let tiers = match operator_approval_tiers(project_root, approval_dir) {
        Ok(tiers) => tiers,
        Err(e) => {
            tracing::warn!(
                error = %e,
                "mcp: the trusty-mpm approval state could not be read; no .mcp.json server is loaded",
            );
            let path = match &e {
                McpConfigError::Io { path, .. } | McpConfigError::Parse { path, .. } => {
                    path.clone()
                }
                _ => approval_dir.to_path_buf(),
            };
            return (
                Vec::new(),
                vec![McpIssue {
                    tier: McpTier::Global,
                    path,
                    detail: format!("the trusty-mpm MCP approval state could not be read: {e}"),
                    remedy: "Fix or remove that file. Until then no `.mcp.json` server is loaded."
                        .to_string(),
                }],
            );
        }
    };
    let mut approved = Vec::new();
    let mut undecided = Vec::new();
    for name in names {
        // #12707: a refusal in any operator tier is final, not first-match.
        match resolve_operator_approval(name, &tiers) {
            Approval::Enabled => approved.push((*name).to_string()),
            Approval::Disabled => {
                tracing::debug!(server = %name, "mcp: .mcp.json server refused in trusty-mpm; not loaded");
            }
            Approval::Prompt => undecided.push(*name),
        }
    }
    if undecided.is_empty() {
        return (approved, Vec::new());
    }
    tracing::warn!(
        path = %mcp_json_path.display(),
        servers = ?undecided,
        "mcp: .mcp.json servers not yet approved in trusty-mpm were not loaded",
    );
    let issue = McpIssue {
        tier: McpTier::McpJson,
        path: mcp_json_path.to_path_buf(),
        detail: format!(
            "the `.mcp.json` servers {undecided:?} are not approved for this project, so they \
             were not loaded"
        ),
        remedy: format!(
            "Approve them in a trusty-mpm session in this project (Claude Code asks once and \
             records the answer in {dir}/.claude.json), or list them in `enabledMcpjsonServers` \
             in {dir}/settings.json. tcode loads only approved servers.",
            dir = approval_dir.display(),
        ),
    };
    (approved, vec![issue])
}
