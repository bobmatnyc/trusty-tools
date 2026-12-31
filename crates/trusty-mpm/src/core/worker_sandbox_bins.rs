//! The binaries an unsandboxed process runs for a worker session, which the
//! worker may not replace (#14843, critic H1).
//!
//! Why: Claude Code runs hooks, the status line and MCP servers outside the
//! seatbelt, and the daemons (`tm`, `trusty-memory`, `trusty-memory-admin`,
//! `trusty-search`) run unconfined. A worker that could overwrite one of
//! those files, repoint a symlink to one, or put a file of the same name in
//! an earlier `PATH` directory would run its own code outside the sandbox at
//! the next hook call or daemon start.
//! What: [`protected_binaries`] returns every path to deny writing to: for a
//! bare name, `<dir>/<name>` in each `PATH` and `daemon_path_dirs` directory
//! up to and including the first match (all of them when none matches); for
//! the match or a path, each symlink on the way (its parent's real path plus
//! its own name, so it cannot be repointed) and the final real file. A
//! command that does not resolve is logged, never skipped quietly.
//!
//! NAMED GAP: code run outside the sandbox from user-writable places. Only
//! the PROGRAM of a hook, status-line or MCP command is protected. These stay
//! writable and run outside the seatbelt: the command's arguments (a script
//! path passed to it), interpreter scripts (`bash x.sh`, `node x.js`,
//! `python x.py` protect only the interpreter), programs behind a wrapper
//! (`env FOO=1 prog`, `sh -c '…'`), the `npx` and `uvx` package caches, and
//! the hooks and MCP servers of Claude Code plugins. Renaming a parent
//! directory of a protected path, or creating a missing `PATH` directory as
//! a link elsewhere, may not be covered by these path denies; the proof
//! kit's rename probe decides it.
//! Test: `the_hook_binary_real_path_is_in_deny_write_14843`,
//! `an_mcp_server_binary_is_in_deny_write_14843`,
//! `a_shadow_ahead_of_the_match_is_in_deny_write_14843`.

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
/// [`DAEMON_BINARIES`] name. A bare name adds its [`shadow_paths`]; the
/// match, or a path, resolves through [`link_chain`]. Sorted, without
/// duplicates.
/// Test: `the_hook_binary_real_path_is_in_deny_write_14843`,
/// `an_mcp_server_binary_is_in_deny_write_14843`,
/// `a_shadow_ahead_of_the_match_is_in_deny_write_14843`.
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
    for name in DAEMON_BINARIES {
        programs.push(name.to_owned());
    }
    let dirs = search_dirs(std::env::var_os("PATH").as_deref());
    let mut shadows: Vec<PathBuf> = Vec::new();
    for program in &programs {
        let hit = if program.contains('/') {
            resolve_program(program, workspace, home)
        } else {
            shadow_paths(program, &dirs, &mut shadows)
        };
        match hit {
            Some(path) => found.push(path),
            None => {
                tracing::warn!(
                    "#14843: `{program}` did not resolve, so only its shadows are write-denied"
                )
            }
        }
    }
    let mut out: Vec<PathBuf> = found
        .iter()
        .map(PathBuf::as_path)
        .flat_map(link_chain)
        .chain(shadows)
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

/// Where a `program` with a `/` is: `~/` expanded against `home`, else a
/// path under `workspace` (Claude Code runs hooks there).
fn resolve_program(program: &str, workspace: &Path, home: &Path) -> Option<PathBuf> {
    let candidate = match program.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None => workspace.join(program),
    };
    std::fs::symlink_metadata(&candidate)
        .ok()
        .map(|_| candidate)
}

/// The directories a bare name is looked up in: each absolute entry of
/// `path`, then [`trusty_common::bin_resolve::daemon_path_dirs`], without
/// duplicates, in that order.
fn search_dirs(path: Option<&std::ffi::OsStr>) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    let live = path.map(|p| std::env::split_paths(p).collect::<Vec<_>>());
    for dir in live
        .unwrap_or_default()
        .into_iter()
        .filter(|d| d.is_absolute())
        .chain(trusty_common::bin_resolve::daemon_path_dirs())
    {
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    dirs
}

/// Push `<dir>/<name>` (as a real path) to `shadows` for each of `dirs` in
/// order, up to and including the first that holds `name`, and return that
/// match; with no match, push it for every dir and return `None`. A worker
/// can then not create a file of that name ahead of the real one (#14843,
/// H1b).
fn shadow_paths(name: &str, dirs: &[PathBuf], shadows: &mut Vec<PathBuf>) -> Option<PathBuf> {
    for dir in dirs {
        shadows.push(real_path(dir).join(name));
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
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
