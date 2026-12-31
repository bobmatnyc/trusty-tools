//! The settings tiers a worker must not rewrite, and the launch check that
//! refuses a tier that loosens the store deny (#14843 fix round, item 2).
//!
//! Why: Claude Code merges the user, project and local tiers into every
//! launch. A worker that could write one could add
//! `sandbox.excludedCommands`, an `allowRead` over the store, hooks or MCP
//! servers, and its next launch would undo its own deny.
//! What: [`worker_settings_files`] lists the files to deny writing to;
//! [`worker_tier_files`] lists the tiers a worker launch reads;
//! [`refuse_loosened_deny`] refuses a launch when one of them loosens the
//! store deny ([`loosening`]).
//! Test: `worker_sandbox_tests.rs`.

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::real_path;

/// The settings and MCP files a worker in `workspace` may not write, real
/// paths (#14843).
///
/// What: the project and local tiers (`<ws>/.claude/settings.json`,
/// `settings.local.json`), the project MCP file `<ws>/.mcp.json`, the
/// default user tier `~/.claude/settings.json` and `~/.claude.json`, and,
/// for a relocated config dir, its `settings.json` and `.claude.json`.
/// Test: `the_narrow_policy_denies_only_the_store_14843`,
/// `a_worker_cannot_write_its_settings_tiers_14843`.
pub fn worker_settings_files(
    workspace: &Path,
    home: &Path,
    config_dir: Option<&Path>,
) -> Vec<PathBuf> {
    let mut files = vec![
        workspace.join(".claude/settings.json"),
        workspace.join(".claude/settings.local.json"),
        workspace.join(".mcp.json"),
        home.join(".claude/settings.json"),
        home.join(".claude.json"),
    ];
    if let Some(dir) = config_dir {
        files.push(dir.join("settings.json"));
        files.push(dir.join(".claude.json"));
    }
    let mut files: Vec<PathBuf> = files.iter().map(PathBuf::as_path).map(real_path).collect();
    files.sort();
    files.dedup();
    files
}

/// The tier files a worker launch in `workspace` reads (#14843): the user
/// tier (`config_dir/settings.json` when relocated, else
/// `~/.claude/settings.json`), the project tier and the local tier.
///
/// What: the managed tier is not listed: it is root-owned, so the worker
/// cannot write it. The flag tier is tm's own payload and owner file, which
/// tm writes at every launch.
/// Test: `a_tier_that_loosens_the_deny_refuses_the_worker_launch_14843`.
pub fn worker_tier_files(workspace: &Path, home: &Path, config_dir: Option<&Path>) -> Vec<PathBuf> {
    let user = config_dir.map_or_else(
        || home.join(".claude/settings.json"),
        |dir| dir.join("settings.json"),
    );
    vec![
        user,
        workspace.join(".claude/settings.json"),
        workspace.join(".claude/settings.local.json"),
    ]
}

/// Refuses a worker launch when a `tiers` file loosens the deny of `store`
/// (#14843).
///
/// What: a missing file is skipped; an unreadable or non-JSON file refuses,
/// since the launch cannot prove it harmless. `home` expands `~/` in an
/// `allowRead` entry.
///
/// # Errors
///
/// The refusal, naming the file and the key.
///
/// Test: `a_tier_that_loosens_the_deny_refuses_the_worker_launch_14843`.
pub fn refuse_loosened_deny(
    tiers: &[PathBuf],
    home: &Path,
    store: &[PathBuf],
) -> Result<(), String> {
    for file in tiers {
        let raw = match std::fs::read_to_string(file) {
            Ok(raw) => raw,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(refusal(file, &format!("it cannot be read: {e}"))),
        };
        let tier: Value = serde_json::from_str(&raw)
            .map_err(|e| refusal(file, &format!("it is not JSON: {e}")))?;
        if let Some(why) = loosening(&tier, home, store) {
            return Err(refusal(file, &why));
        }
    }
    Ok(())
}

/// The refusal text for `file`.
fn refusal(file: &Path, why: &str) -> String {
    format!(
        "a worker session was not started: the settings tier {} loosens the \
         trusty-memory store deny ({why}); remove that key (#14843)",
        file.display()
    )
}

/// What in `tier` loosens the store deny, if anything (#14843).
///
/// What: `sandbox.enabled: false`, `sandbox.allowUnsandboxedCommands: true`,
/// a non-empty `sandbox.excludedCommands`, `sandbox.filesystem.disabled:
/// true`, `sandbox.allowNestedUserNamespaces: true`,
/// `sandbox.enableWeakerNestedSandbox: true`, or an `allowRead` entry over or
/// under a `store` path (`allowRead` takes precedence over `denyRead`). An
/// entry that is not absolute after `~/` expansion counts as covering.
/// Test: `a_tier_that_loosens_the_deny_refuses_the_worker_launch_14843`.
pub fn loosening(tier: &Value, home: &Path, store: &[PathBuf]) -> Option<String> {
    let at = |pointer: &str| tier.pointer(pointer);
    for (pointer, bad) in [
        ("/sandbox/enabled", Value::Bool(false)),
        ("/sandbox/allowUnsandboxedCommands", Value::Bool(true)),
        ("/sandbox/filesystem/disabled", Value::Bool(true)),
        ("/sandbox/allowNestedUserNamespaces", Value::Bool(true)),
        ("/sandbox/enableWeakerNestedSandbox", Value::Bool(true)),
    ] {
        if at(pointer) == Some(&bad) {
            return Some(format!("`{pointer}` is {bad}"));
        }
    }
    match at("/sandbox/excludedCommands") {
        None | Some(Value::Null) => {}
        Some(Value::Array(list)) if list.is_empty() => {}
        Some(other) => return Some(format!("`sandbox.excludedCommands` is {other}")),
    }
    let entries = at("/sandbox/filesystem/allowRead")
        .and_then(Value::as_array)
        .into_iter()
        .flatten();
    for entry in entries {
        let text = entry
            .as_str()
            .or_else(|| entry.get("path").and_then(Value::as_str));
        if text.is_none_or(|text| covers(text, home, store)) {
            return Some(format!("`sandbox.filesystem.allowRead` has {entry}"));
        }
    }
    None
}

/// Whether the `allowRead` entry `text` reaches a `store` path.
fn covers(text: &str, home: &Path, store: &[PathBuf]) -> bool {
    let stem = text.split(['*', '?', '[', '{']).next().unwrap_or("");
    let path = match stem.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None => PathBuf::from(stem),
    };
    if !path.is_absolute() {
        return true;
    }
    let real = real_path(&path);
    store.iter().any(|s| {
        [&path, &real]
            .iter()
            .any(|p| s.starts_with(p) || p.starts_with(s))
    })
}
