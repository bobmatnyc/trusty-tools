//! Write the project-local `enabledMcpjsonServers` approval for a server that
//! `tm mcp add --project` declares in `.mcp.json` (#11795).
//!
//! Why: Claude Code holds a project `.mcp.json` server at "pending approval"
//! until a person approves it, and an unattended fleet session cannot approve.
//! The bypass flags do not skip that prompt (QA, claude 2.1.341); the key
//! `enabledMcpjsonServers` in `<project>/.claude/settings.local.json` does, and
//! worktrees of the repo see it too. So the opt-in command writes the approval
//! with the entry.
//! What: [`declare_project_server`] writes the `.mcp.json` entry, then merges
//! the name into the local settings file through [`approve_project_server`].
//! The file is normally gitignored; tm only writes it and never stages it.
//! Test: `project_mcp_local_approval_tests.rs`.

use std::path::Path;

use anyhow::{Context, Result};
use serde_json::{Map, Value};

use crate::core::mcp_config;

/// Path of Claude Code's project-local settings file, relative to the project.
pub const SETTINGS_LOCAL_JSON: &str = ".claude/settings.local.json";

/// The settings key that approves named project `.mcp.json` servers.
const ENABLED_KEY: &str = "enabledMcpjsonServers";

/// The settings key that refuses named project `.mcp.json` servers.
const DISABLED_KEY: &str = "disabledMcpjsonServers";

/// What one approval write did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalApproval {
    /// The name was added to `enabledMcpjsonServers` (false: already there).
    pub added: bool,
    /// The same file's `disabledMcpjsonServers` also names the server, which
    /// Claude Code honours over the approval.
    pub also_disabled: bool,
}

/// What `tm mcp add --project` did to the two project files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProjectDeclaration {
    /// The `.mcp.json` entry was written (false: an equal entry was present).
    pub entry_changed: bool,
    /// The approval write in `.claude/settings.local.json`.
    pub approval: LocalApproval,
}

/// Declare `name` in `<workspace>/.mcp.json` and approve it locally.
///
/// Why: #11795 — an entry Claude Code never approves never connects in an
/// unattended session, so the opt-in is not done until the approval is
/// written. The entry goes first: if the approval write then fails the
/// server stays pending (closed), and the error says so.
/// What: [`mcp_config::add_project_server`], then [`approve_project_server`].
/// The approval runs even when the entry was already present, so a project
/// opted in before #11795 gains its approval on a re-run.
///
/// # Errors
///
/// Any error from either write; an approval error names the settings file.
/// Test: `declare_project_server_writes_entry_and_approval`,
/// `declare_project_server_approves_an_existing_entry`.
pub fn declare_project_server(
    workspace: &Path,
    name: &str,
    entry: Value,
) -> Result<ProjectDeclaration> {
    let entry_changed = mcp_config::add_project_server(workspace, name, entry)?;
    let approval = approve_project_server(workspace, name).with_context(|| {
        format!(
            "'{name}' is in {} but is NOT approved; Claude Code will hold it pending",
            workspace.join(mcp_config::MCP_JSON).display()
        )
    })?;
    Ok(ProjectDeclaration {
        entry_changed,
        approval,
    })
}

/// Merge `name` into `enabledMcpjsonServers` in
/// `<workspace>/.claude/settings.local.json`.
///
/// Why: #11795 — this key is the one approval Claude Code reads that an
/// unattended session can rely on. The file is the user's own, so the write
/// must never drop or replace anything already in it.
/// What: reads the file (absent or blank starts from `{}`), adds `name` to the
/// array when missing, and writes the document atomically (sibling temp file
/// and rename, no backup file left in the repo), creating `.claude/` when
/// absent. Every other key and array entry is kept. When `name` is already
/// listed nothing is written. Also reports whether the same file's
/// `disabledMcpjsonServers` names the server.
///
/// # Errors
///
/// An unreadable file, invalid JSON, a top-level value that is not an object,
/// an `enabledMcpjsonServers` that is not an array, or a failed write. On
/// every error the file is left as it was.
/// Test: `approve_creates_the_settings_file_and_dir`,
/// `approve_keeps_other_keys_and_entries`, `approve_is_idempotent`,
/// `approve_refuses_an_unparseable_file_and_leaves_it`,
/// `approve_refuses_a_non_array_enabled_key`,
/// `approve_reports_a_same_file_refusal`.
pub fn approve_project_server(workspace: &Path, name: &str) -> Result<LocalApproval> {
    let path = workspace.join(SETTINGS_LOCAL_JSON);
    let mut settings = read_settings(&path)?;
    let Some(object) = settings.as_object_mut() else {
        anyhow::bail!(
            "{} does not hold a JSON object; fix it by hand",
            path.display()
        );
    };
    let also_disabled = object
        .get(DISABLED_KEY)
        .and_then(Value::as_array)
        .is_some_and(|names| names.iter().any(|n| n.as_str() == Some(name)));
    let enabled = object
        .entry(ENABLED_KEY)
        .or_insert_with(|| Value::Array(Vec::new()));
    let Some(names) = enabled.as_array_mut() else {
        anyhow::bail!(
            "{ENABLED_KEY} in {} is not an array; fix it by hand",
            path.display()
        );
    };
    if names.iter().any(|n| n.as_str() == Some(name)) {
        return Ok(LocalApproval {
            added: false,
            also_disabled,
        });
    }
    names.push(Value::String(name.to_string()));
    write_settings(&path, &settings)?;
    Ok(LocalApproval {
        added: true,
        also_disabled,
    })
}

/// Read the settings document; absent or blank is `{}`, invalid JSON is `Err`.
fn read_settings(path: &Path) -> Result<Value> {
    match std::fs::read_to_string(path) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Value::Object(Map::new())),
        Err(err) => Err(err).with_context(|| format!("reading {}", path.display())),
        Ok(text) if text.trim().is_empty() => Ok(Value::Object(Map::new())),
        Ok(text) => serde_json::from_str(&text)
            .with_context(|| format!("{} is not valid JSON; fix it by hand", path.display())),
    }
}

/// Publish the settings document atomically, pretty-printed.
fn write_settings(path: &Path, settings: &Value) -> Result<()> {
    crate::core::home_write_fence::check(path); // #8545
    let mut text = serde_json::to_string_pretty(settings)
        .with_context(|| format!("serializing {}", path.display()))?;
    text.push('\n');
    trusty_common::atomic_file::write_atomic(path, text.as_bytes())
        .with_context(|| format!("writing {}", path.display()))
}

#[cfg(test)]
#[path = "project_mcp_local_approval_tests.rs"]
mod tests;
