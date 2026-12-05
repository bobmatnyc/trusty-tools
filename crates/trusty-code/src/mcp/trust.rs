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
//! #12707: the Claude Code `.mcp.json` tier is gated by PROJECT, not by
//! content, because every entry in it adds a command or URL. Its servers load
//! only when the operator has listed the project in the trusted-projects file
//! beside the shared server file ([`trusted_projects_path`]), which, like that
//! file, only the operator writes. An untrusted project gets ZERO servers from
//! `.mcp.json` and one [`McpIssue`] saying how to trust it
//! ([`mcp_json_refusal`]). The `mcp.toml` rule above is unchanged.
//!
//! Test: `super::tests::trust_tests` — the whole module;
//! `super::tests::mcp_json_tests` for the `.mcp.json` gate.

use std::path::{Path, PathBuf};

use serde::Deserialize;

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

/// The trusted-projects file's name, beside the shared `servers.toml`.
///
/// Test: `super::tests::mcp_json_tests::a_trusted_project_loads_mcp_json_servers`.
pub const TRUSTED_PROJECTS_FILE: &str = "trusted-projects.toml";

/// Where the operator lists projects whose `.mcp.json` may run commands.
///
/// Why: derived from the shared server file's path, so the injected home a
/// test passes covers both files and no test reads the operator's real one.
/// What: `<dir of servers.toml>/trusted-projects.toml`.
pub fn trusted_projects_path(global_path: &Path) -> PathBuf {
    global_path.with_file_name(TRUSTED_PROJECTS_FILE)
}

/// The trusted-projects file, as written.
///
/// What: `projects = ["/abs/path/to/repo", …]`. `deny_unknown_fields`, so a
/// misspelled key is a visible finding rather than a silently empty list.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct TrustedProjects {
    #[serde(default)]
    projects: Vec<PathBuf>,
}

/// Whether `project_root` is listed in the trusted-projects file.
///
/// Why: #12707 — the single place the `.mcp.json` trust decision is made.
/// What: an absent file trusts nothing, with no issue. An unreadable or
/// unparseable file trusts nothing, WITH an issue, so a broken trust list
/// cannot be mistaken for an untrusted project. A listed path matches only the
/// EXACT project root, after both sides are canonicalised (a symlinked tempdir
/// or `..` still matches); a parent directory does not trust its children.
/// Test: `super::tests::mcp_json_tests::a_trusted_project_loads_mcp_json_servers`,
/// `super::tests::mcp_json_tests::an_untrusted_project_loads_none_and_warns`,
/// `super::tests::mcp_json_tests::a_malformed_trust_file_trusts_nothing_and_says_so`.
pub fn project_is_trusted(trust_file: &Path, project_root: &Path) -> (bool, Option<McpIssue>) {
    let Ok(raw) = std::fs::read_to_string(trust_file) else {
        return (false, None);
    };
    let listed = match toml::from_str::<TrustedProjects>(&raw) {
        Ok(listed) => listed,
        Err(e) => {
            tracing::warn!(
                path = %trust_file.display(),
                error = %e,
                "mcp: the trusted-projects file could not be read; trusting no project",
            );
            return (
                false,
                Some(McpIssue {
                    tier: McpTier::Global,
                    path: trust_file.to_path_buf(),
                    detail: format!("the trusted-projects file could not be read: {e}"),
                    remedy: "Fix the TOML (`projects = [\"/path/to/repo\"]`). Until then no \
                             project's `.mcp.json` servers are loaded."
                        .to_string(),
                }),
            );
        }
    };
    let root = canonical(project_root);
    let trusted = listed.projects.iter().any(|p| canonical(p) == root);
    (trusted, None)
}

/// The finding for an untrusted project whose `.mcp.json` declares servers.
///
/// Why: an untrusted `.mcp.json` must be visible, not merely ignored — the
/// operator expects the servers an MPM session in the same repo gets.
/// What: logs one `warn` and returns one [`McpIssue`] naming the servers (names
/// only, never a command or value) and the exact line that trusts the project,
/// in the same reason-plus-remedy shape as [`gate`]'s refusals.
/// Test: `super::tests::mcp_json_tests::an_untrusted_project_loads_none_and_warns`.
pub fn mcp_json_refusal(
    mcp_json_path: &Path,
    trust_file: &Path,
    project_root: &Path,
    names: &[&str],
) -> McpIssue {
    let root = canonical(project_root);
    tracing::warn!(
        path = %mcp_json_path.display(),
        servers = ?names,
        trust_file = %trust_file.display(),
        "mcp: this project is not trusted; its .mcp.json servers were not loaded",
    );
    McpIssue {
        tier: McpTier::McpJson,
        path: mcp_json_path.to_path_buf(),
        detail: format!(
            "this project is not trusted, so none of its `.mcp.json` servers {names:?} were loaded"
        ),
        remedy: format!(
            "To trust this project, add its path to {}, a file only you write: \
             projects = [{:?}]. Do this only for a repository whose `.mcp.json` commands \
             you are willing to run.",
            trust_file.display(),
            root.display().to_string(),
        ),
    }
}

/// `path` canonicalised, or as given when it does not resolve.
fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}
