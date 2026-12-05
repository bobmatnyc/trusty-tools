//! Claude Code `tools:` -> trusty-code allowlist translation (#8129).
//!
//! Why: an agent `.md` authored for Claude Code (trusty-mpm's whole roster,
//! and anything a user imports with `tcode paths import`) declares its grant
//! in Claude Code's vocabulary — `Read`, `Bash`, `mcp__trusty-search`. tcode's
//! registry matches allowlist entries by EXACT name, so that vocabulary
//! intersects it at zero tools; #7683 therefore made `project_to_agent_config`
//! ignore `tools:` outright rather than gate such an agent down to nothing.
//! Ignoring it is safe but not correct: an absent allowlist means ALL tools
//! allowed, so a disk agent whose author wrote `tools: [Read]` got write, edit
//! and shell — the opposite of the grant. Translating the vocabulary is what
//! turns a dropped grant back into an enforced one.
//! What: [`claude_tools_to_tcode_allowlist`] maps each recognised Claude Code
//! tool name onto the tcode tools that serve the same capability, keeps each
//! `mcp__*` grant verbatim (#12707: the registry serves configured MCP servers
//! as `mcp__<server>__<tool>`), drops the ones tcode has no analogue for
//! (`WebFetch`, `WebSearch`), and always grants `finish_task`, which has no
//! Claude Code spelling and without which an agent cannot return a result at
//! all. [`apply_claude_tools_fallback`] serves the disk loader: it fills
//! `tools.allowed` ONLY when the document declared no `tcode_tools:` of its
//! own, so an explicit tcode allowlist always wins. #12707:
//! [`apply_roster_tools_grant`] does the same for the EMBEDDED roster, which
//! runs trusty-mpm's shared bodies and so takes trusty-mpm's grants, plus
//! `use_skill` because those bodies load skills by name.
//! Test: `tests` in this file,
//! `assets::tests::roster_agents_take_their_grant_from_their_tools_line`, and
//! `tests/paths_import_mpm_catalog_e2e.rs::imported_mpm_agents_parse_with_a_usable_tool_allowlist`.

use trusty_agents_common::agents::metadata::AgentMetadata;

use super::config::{AgentConfig, ToolsConfig};

/// Claude Code tool name -> the trusty-code tools that serve the same
/// capability, in tcode's canonical vocabulary order.
///
/// Why: a table, not a `match`, so the mapping is readable as data and a
/// reviewer can see the whole translation at once.
/// What: unmatched Claude Code names (`WebFetch`, `WebSearch`, `TodoWrite`,
/// ...) are deliberately absent — tcode hosts no equivalent, and inventing one
/// would grant a capability the author never asked for. `mcp__*` names other
/// than trusty-search need no row: [`translate`] passes them through (#12707).
/// `BashOutput`/`KillShell` fold into `bash` because tcode's
/// single `bash` tool covers running, reading and killing a command.
/// Test: `every_shared_roster_tool_name_is_translated_or_deliberately_dropped`.
const CLAUDE_TO_TCODE: &[(&str, &[&str])] = &[
    ("Read", &["read_file", "list_dir"]),
    ("Write", &["write_file", "write_files"]),
    ("Edit", &["edit"]),
    ("Grep", &["grep"]),
    ("Glob", &["glob"]),
    ("Bash", &["bash"]),
    ("BashOutput", &["bash"]),
    ("KillShell", &["bash"]),
    ("Skill", &["use_skill"]),
    ("Task", &["delegate_to_agent"]),
    ("mcp__trusty-search", &["search_code"]),
];

/// tcode's canonical tool order, used to make the translated allowlist a
/// function of the SET of granted tools rather than of declaration order.
///
/// Why: two agents granting the same capabilities must produce the same
/// allowlist, so a test can assert on it and a diff of two agents' effective
/// grants is meaningful.
/// What: the registry's tool names in the order tcode's own `.md` assets
/// declare them.
/// Test: `translation_order_is_canonical_not_declaration_order`.
const CANONICAL_ORDER: &[&str] = &[
    "read_file",
    "write_file",
    "write_files",
    "edit",
    "grep",
    "glob",
    "list_dir",
    "bash",
    "search_code",
    "use_skill",
    "delegate_to_agent",
    "finish_task",
];

/// Translate a Claude Code `tools:` grant into a trusty-code tool allowlist.
///
/// Why: see the module docs — this is what makes an imported Claude Code agent
/// carry an enforced grant instead of an ignored one.
/// What: unions the [`CLAUDE_TO_TCODE`] expansion of every recognised entry
/// with `finish_task`, de-duplicates, and emits the result in
/// [`CANONICAL_ORDER`]. An unrecognised name is dropped, not an error: a
/// Claude Code catalog carries tools tcode does not host, and refusing the
/// whole document over one of them would make the import unusable.
/// An EMPTY input yields `["finish_task"]`, preserving the author's deny-all
/// intent while leaving the agent able to return.
/// Test: `translates_the_shared_version_control_grant`,
/// `unknown_tool_names_are_dropped_not_errors`,
/// `empty_grant_still_yields_finish_task`.
pub(crate) fn claude_tools_to_tcode_allowlist(claude: &[String]) -> Vec<String> {
    translate(claude, DISK_FLOOR)
}

/// Tools every translated disk grant carries: an agent must be able to return.
const DISK_FLOOR: &[&str] = &["finish_task"];

/// Tools every translated EMBEDDED roster grant carries (#12707).
///
/// Why: the shared bodies call `Skill(skill="<name>")`, which tcode serves as
/// `use_skill`, whether or not the card lists Claude Code's `Skill`; the
/// read-only reviewer forks #12707 retired carried `use_skill` too.
const ROSTER_FLOOR: &[&str] = &["use_skill", "finish_task"];

/// The translation shared by both floors.
///
/// What: unions `floor` with the [`CLAUDE_TO_TCODE`] expansion of each
/// recognised name, in [`CANONICAL_ORDER`]. #12707: every `mcp__<server>` or
/// `mcp__<server>__<tool>` grant also passes through verbatim, sorted, after
/// the canonical tools; `ToolRegistry::gated` reads a bare server grant as
/// that server's tools. Any other unmapped name is dropped and grants
/// nothing; the dropped names are reported in one debug log per call
/// (#12707), never widened into "every tool".
/// Test: `mcp_server_grants_pass_through_verbatim`,
/// `roster_mcp_grant_keeps_that_servers_tools_after_gating`.
fn translate(claude: &[String], floor: &[&str]) -> Vec<String> {
    let mut granted: Vec<&str> = floor.to_vec();
    let mut mcp: Vec<String> = Vec::new();
    let mut dropped: Vec<&str> = Vec::new();
    for name in claude {
        let mapped = CLAUDE_TO_TCODE
            .iter()
            .find(|(claude_name, _)| claude_name.eq_ignore_ascii_case(name));
        if let Some((_, tcode)) = mapped {
            granted.extend(tcode.iter().copied());
        }
        // #12707: keep MCP grants; the registry matches them by server prefix.
        if name.len() > MCP_PREFIX.len() && name.starts_with(MCP_PREFIX) {
            mcp.push(name.clone());
        } else if mapped.is_none() {
            dropped.push(name);
        }
    }
    mcp.sort_unstable();
    mcp.dedup();
    if !dropped.is_empty() {
        tracing::debug!(
            ?dropped,
            "Claude Code tools with no trusty-code tool dropped from the grant"
        );
    }
    CANONICAL_ORDER
        .iter()
        .filter(|canonical| granted.contains(*canonical))
        .map(|t| (*t).to_string())
        .chain(mcp)
        .collect()
}

/// The prefix of a Claude Code MCP grant (`mcp__<server>`).
const MCP_PREFIX: &str = "mcp__";

/// Fill a disk-loaded agent's allowlist from its Claude Code `tools:` grant
/// when it declared no `tcode_tools:` of its own.
///
/// Why: the disk loader's call site. It stays out of
/// `md_loader::project_to_agent_config`, which tcode's own `Direct` agents
/// and plugin agents share; the embedded roster calls
/// [`apply_roster_tools_grant`] instead (#12707).
/// What: no-op when the document declared `tcode_tools:` (including a
/// deliberate `tcode_tools: []` deny-all, which reaches here as `Some(vec![])`
/// and must not be overwritten) or declared no `tools:` either. Otherwise sets
/// `config.tools.allowed` to the translation.
/// Test: `explicit_tcode_tools_wins_over_the_claude_grant`,
/// `deny_all_tcode_tools_is_not_overwritten`,
/// `absent_tools_leaves_the_allowlist_unset`.
pub(crate) fn apply_claude_tools_fallback(config: &mut AgentConfig, meta: &AgentMetadata) {
    apply_with(config, meta, claude_tools_to_tcode_allowlist);
}

/// Give an EMBEDDED roster agent the grant its own `tools:` line declares
/// (#12707, tcode parity).
///
/// Why: tcode runs trusty-mpm's shared bodies, so it takes trusty-mpm's grants
/// too. Ignoring `tools:` (#7683) left `code-critic` and `code-analyzer` with
/// `write_file`, `edit` and `bash` although their cards grant no `Edit`.
/// What: [`apply_claude_tools_fallback`]'s precedence, with [`ROSTER_FLOOR`]:
/// `tcode_tools:` wins, no `tools:` leaves the allowlist unset (every tool),
/// otherwise the translation plus `use_skill` and `finish_task`.
/// An [`UNRESTRICTED_ROSTER_AGENTS`] agent is left untouched.
/// Test: `roster_grant_adds_use_skill_and_finish_task`,
/// `roster_grant_of_only_unmapped_tools_is_not_unrestricted`,
/// `roster_agent_without_tools_line_stays_unrestricted`,
/// `assets::tests::roster_agents_take_their_grant_from_their_tools_line`,
/// `assets::tests::research_remains_unrestricted`.
pub(crate) fn apply_roster_tools_grant(config: &mut AgentConfig, meta: &AgentMetadata) {
    // See #2958
    if UNRESTRICTED_ROSTER_AGENTS.contains(&config.agent.name.as_str()) {
        return;
    }
    apply_with(config, meta, |claude| translate(claude, ROSTER_FLOOR));
}

/// Roster agents whose `tools:` line is not applied: they keep every tool.
///
/// Why: #2958: `research` builds reports rather than issuing verdicts, so it
/// stays unrestricted (#12707).
/// Test: `assets::tests::research_remains_unrestricted`.
const UNRESTRICTED_ROSTER_AGENTS: &[&str] = &["research"];

/// The precedence both callers share: `tcode_tools:` wins; no `tools:` is a
/// no-op; else `allowlist` of the `tools:` grant.
fn apply_with(
    config: &mut AgentConfig,
    meta: &AgentMetadata,
    allowlist: impl Fn(&[String]) -> Vec<String>,
) {
    if meta.tcode_tools.is_some() {
        return;
    }
    let Some(claude) = meta.tools.as_ref() else {
        return;
    };
    config.tools = Some(ToolsConfig {
        allowed: Some(allowlist(claude)),
    });
}

#[cfg(test)]
#[path = "claude_tools_tests.rs"]
mod tests;
