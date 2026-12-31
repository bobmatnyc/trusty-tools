//! The binaries an unsandboxed process runs for a worker session, which the
//! worker may not replace (#14843, critic H1).
//!
//! Why: Claude Code runs hooks, the status line and MCP servers outside the
//! seatbelt, and the daemons (`tm`, `trusty-memory`, `trusty-memory-admin`,
//! `trusty-search`) run unconfined. A worker that could overwrite one of
//! those files, or repoint a symlink to one, would run its own code outside
//! the sandbox at the next hook call or daemon start.
//! What: [`protected_binaries`] resolves each such binary and returns every
//! path to deny writing to: each symlink on the way (its parent's real path
//! plus its own name, so it cannot be repointed) and the final real file.
//! A command that does not resolve is logged, never skipped quietly.
//! Test: `the_hook_binary_real_path_is_in_deny_write_14843`,
//! `an_mcp_server_binary_is_in_deny_write_14843`.

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::real_path;

/// The daemon binaries a worker may not replace, found on `PATH`.
pub const DAEMON_BINARIES: [&str; 4] = [
    "tm",
    "trusty-memory",
    "trusty-memory-admin",
    "trusty-search",
];

/// The paths to deny writing to for the binaries an unsandboxed process runs
/// for a worker in `workspace` (#14843).
///
/// What: the program of every `command` under `hooks` and `statusLine` in
/// the user (`config_dir/settings.json`, else `~/.claude/settings.json`),
/// project and local tiers; tm's own hook binary
/// ([`crate::core::standalone::hooks::resolve_stable_hook_exe`], the one tm
/// writes into the launch payload's hooks); the program of every
/// `mcpServers` entry in `config_dir/.claude.json` (else `~/.claude.json`),
/// `<ws>/.mcp.json` and tm's session MCP file
/// ([`crate::core::session_mcp_scope::session_mcp_path`]); and each
/// [`DAEMON_BINARIES`] name on `PATH`. Each resolves through [`link_chain`].
/// Sorted, without duplicates.
/// Test: `the_hook_binary_real_path_is_in_deny_write_14843`,
/// `an_mcp_server_binary_is_in_deny_write_14843`.
pub fn protected_binaries(
    workspace: &Path,
    home: &Path,
    config_dir: Option<&Path>,
) -> Vec<PathBuf> {
    let user = config_dir.map_or_else(|| home.join(".claude"), Path::to_path_buf);
    let mut programs = Vec::new();
    for tier in [
        user.join("settings.json"),
        workspace.join(".claude/settings.json"),
        workspace.join(".claude/settings.local.json"),
    ] {
        if let Some(json) = read_json(&tier) {
            for key in ["hooks", "statusLine"] {
                collect_commands(json.get(key), &mut programs);
            }
        }
    }
    let claude_json =
        config_dir.map_or_else(|| home.join(".claude.json"), |d| d.join(".claude.json"));
    let session_mcp = crate::core::session_mcp_scope::session_mcp_path(workspace);
    for file in [
        Some(claude_json),
        Some(workspace.join(".mcp.json")),
        session_mcp,
    ]
    .into_iter()
    .flatten()
    {
        if let Some(json) = read_json(&file) {
            collect_mcp_commands(&json, &mut programs);
        }
    }
    let mut found: Vec<PathBuf> = Vec::new();
    match crate::core::standalone::hooks::resolve_stable_hook_exe(None) {
        Ok(exe) => found.push(exe),
        Err(e) => tracing::warn!(
            "#14843: tm's hook binary did not resolve, so it is not write-denied: {e}"
        ),
    }
    let path_env = std::env::var_os("PATH");
    for name in DAEMON_BINARIES {
        programs.push(name.to_owned());
    }
    for program in &programs {
        match resolve_program(program, workspace, home, path_env.as_deref()) {
            Some(path) => found.push(path),
            None => {
                tracing::warn!("#14843: `{program}` did not resolve, so it is not write-denied")
            }
        }
    }
    let mut out: Vec<PathBuf> = found
        .iter()
        .map(PathBuf::as_path)
        .flat_map(link_chain)
        .collect();
    out.sort();
    out.dedup();
    out
}

/// `file` as JSON; a missing file is `None` quietly, a bad one is logged.
fn read_json(file: &Path) -> Option<Value> {
    let raw = std::fs::read_to_string(file).ok()?;
    serde_json::from_str(&raw)
        .inspect_err(|e| {
            tracing::warn!(
                "#14843: {} is not JSON, so its commands are not write-denied: {e}",
                file.display()
            )
        })
        .ok()
}

/// The program of every `command` string anywhere under `value`.
fn collect_commands(value: Option<&Value>, out: &mut Vec<String>) {
    match value {
        Some(Value::Object(map)) => {
            for (key, item) in map {
                match (key.as_str(), item) {
                    ("command", Value::String(command)) => out.extend(program_of(command)),
                    _ => collect_commands(Some(item), out),
                }
            }
        }
        Some(Value::Array(list)) => list
            .iter()
            .for_each(|item| collect_commands(Some(item), out)),
        _ => {}
    }
}

/// The program of every server under any `mcpServers` key in `value`.
fn collect_mcp_commands(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            for (key, item) in map {
                if key == "mcpServers" {
                    collect_commands(Some(item), out);
                } else {
                    collect_mcp_commands(item, out);
                }
            }
        }
        Value::Array(list) => list.iter().for_each(|item| collect_mcp_commands(item, out)),
        _ => {}
    }
}

/// The program a shell `command` line runs: its first word, unquoted.
fn program_of(command: &str) -> Option<String> {
    let line = command.trim_start();
    let word = if let Some(rest) = line.strip_prefix('\'') {
        rest.split('\'').next()
    } else if let Some(rest) = line.strip_prefix('"') {
        rest.split('"').next()
    } else {
        line.split_whitespace().next()
    };
    word.filter(|w| !w.is_empty()).map(str::to_owned)
}

/// Where `program` is: `~/` expanded against `home`, a relative path under
/// `workspace` (Claude Code runs hooks there), a bare name on `path`.
fn resolve_program(
    program: &str,
    workspace: &Path,
    home: &Path,
    path: Option<&std::ffi::OsStr>,
) -> Option<PathBuf> {
    let candidate = match program.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None if program.contains('/') => workspace.join(program),
        None => {
            let dirs: Vec<PathBuf> = path
                .map(|p| std::env::split_paths(p).collect())
                .unwrap_or_default();
            return dirs
                .iter()
                .map(|dir| dir.join(program))
                .find(|p| p.is_file());
        }
    };
    std::fs::symlink_metadata(&candidate)
        .ok()
        .map(|_| candidate)
}

/// Every path to deny for `path`: each symlink from `path` to its target
/// (the link's parent as a real path, plus its name), then the real file.
/// A link loop or a dangling link is logged.
fn link_chain(path: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut current = path.to_path_buf();
    for _ in 0..40 {
        let is_link = std::fs::symlink_metadata(&current).is_ok_and(|m| m.file_type().is_symlink());
        if !is_link {
            break;
        }
        let parent = current.parent().unwrap_or(Path::new("/"));
        if let Some(name) = current.file_name() {
            out.push(real_path(parent).join(name));
        }
        match std::fs::read_link(&current) {
            Ok(target) => current = parent.join(target),
            Err(e) => {
                tracing::warn!("#14843: the link {} cannot be read: {e}", current.display());
                break;
            }
        }
    }
    match std::fs::canonicalize(path) {
        Ok(real) => out.push(real),
        Err(e) => tracing::warn!(
            "#14843: {} does not resolve, so only its links are write-denied: {e}",
            path.display()
        ),
    }
    out
}
