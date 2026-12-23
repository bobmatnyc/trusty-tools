//! The Claude Code `.mcp.json` tier: reading and decoding a project's file (#12707).
//!
//! Why: an MPM session gets the servers in the repo's `.mcp.json`, and a
//! `tcode` run in the same checkout did not. This module reads that file so
//! the two harnesses see the same connectors. The file is REPO-TRACKED, so
//! nothing it declares runs until [`super::trust::mcp_json_approvals`] finds
//! it approved in trusty-mpm's Claude Code approval state; the order of operations lives in
//! [`super::config::resolve_with`].
//!
//! What: [`read_entries`] parses the document and returns its raw
//! `mcpServers` entries. [`decode`] turns each entry into a
//! `trusty_mcp::config::McpServerConfig` through the shared decoder
//! (`trusty_mcp::config::read_mcp_servers`), ONE entry at a time, so an entry
//! with an unsupported transport is skipped with a warning naming it and the
//! rest still load. [`expand`] applies Claude Code's `${VAR}` and
//! `${VAR:-default}` expansion to `command`, `args`, `env` values, `url` and
//! `headers` values. Expanded values are never logged; a finding names the
//! server and the variable, never a value.
//!
//! Test: `super::tests::mcp_json_tests` — the whole module.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value};
use trusty_mcp::config::{McpServerConfig, McpTransport};

use super::config::{McpIssue, McpTier};

/// The Claude Code project-scope MCP file, read from the project root.
///
/// Test: `super::tests::mcp_json_tests::an_enabled_server_loads`.
pub const MCP_JSON_FILE: &str = ".mcp.json";

/// A variable lookup: the process environment in production, a map in tests.
pub type EnvLookup<'a> = &'a dyn Fn(&str) -> Option<String>;

/// The path of `.mcp.json` for `project_root`.
pub fn path_for(project_root: &Path) -> PathBuf {
    project_root.join(MCP_JSON_FILE)
}

/// Read `<project>/.mcp.json` and return its raw `mcpServers` entries.
///
/// Why: the trust decision needs only to know whether the file declares
/// anything, so decoding and expansion wait until the project is trusted.
/// What: an absent file is no entries and no issue. A file that is not valid
/// JSON, or whose `mcpServers` is not an object, is no entries WITH an
/// [`McpIssue`] and a `tracing::warn!` naming the path. A document without
/// `mcpServers` is no entries and no issue. Never panics, never `Err`.
/// Test: `super::tests::mcp_json_tests::a_malformed_mcp_json_warns_and_does_not_crash`.
pub fn read_entries(path: &Path) -> (Vec<(String, Value)>, Vec<McpIssue>) {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return (Vec::new(), Vec::new());
    };
    let document: Value = match serde_json::from_str(&raw) {
        Ok(document) => document,
        Err(e) => {
            // serde_json's message carries a line and column, never content.
            return (
                Vec::new(),
                vec![issue(
                    path,
                    format!("`.mcp.json` is not valid JSON: {e}"),
                    "Fix the JSON. Until then no server from this file is loaded.",
                )],
            );
        }
    };
    match document.get("mcpServers") {
        None => (Vec::new(), Vec::new()),
        Some(Value::Object(map)) => (
            map.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
            Vec::new(),
        ),
        Some(_) => (
            Vec::new(),
            vec![issue(
                path,
                "`.mcp.json` has an `mcpServers` value that is not an object".to_string(),
                "Make `mcpServers` a map of server name to entry. Until then no server \
                 from this file is loaded.",
            )],
        ),
    }
}

/// Decode and expand every entry, skipping each one that cannot be used.
///
/// Why: one bad entry must cost only itself, as the spawn layer already does
/// for a server that fails to start.
/// What: each entry goes through `read_mcp_servers` alone. An entry the shared
/// decoder rejects (an unsupported `type` such as `ws`, a missing `command`)
/// is skipped with an issue naming the server. An entry that references an
/// unset variable with no default is skipped with an issue naming the server
/// and the variable — Claude Code does not start such a server either.
/// Test: `super::tests::mcp_json_tests::an_unsupported_transport_is_skipped_by_name`,
/// `super::tests::mcp_json_tests::a_missing_variable_skips_only_its_server`.
pub fn decode(
    path: &Path,
    entries: &[(String, Value)],
    env: EnvLookup<'_>,
) -> (Vec<McpServerConfig>, Vec<McpIssue>) {
    let mut servers = Vec::with_capacity(entries.len());
    let mut issues = Vec::new();
    for (name, entry) in entries {
        let mut one = Map::new();
        one.insert(name.clone(), entry.clone());
        let mut decoded = match trusty_mcp::config::read_mcp_servers(&Value::Object(one)) {
            Ok(decoded) => decoded,
            Err(e) => {
                issues.push(skipped(path, name, &e.to_string()));
                continue;
            }
        };
        for mut server in decoded.drain(..) {
            let mut missing = Vec::new();
            expand_transport(&mut server.transport, env, &mut missing);
            if missing.is_empty() {
                servers.push(server);
            } else {
                missing.sort();
                missing.dedup();
                let what = format!("references unset variables with no default: {missing:?}");
                issues.push(skipped(path, name, &what));
            }
        }
    }
    (servers, issues)
}

/// Expand every string field Claude Code expands, collecting unset names.
fn expand_transport(transport: &mut McpTransport, env: EnvLookup<'_>, missing: &mut Vec<String>) {
    match transport {
        McpTransport::Stdio {
            command,
            args,
            env: vars,
        } => {
            *command = expand(command, env, missing);
            for arg in args.iter_mut() {
                *arg = expand(arg, env, missing);
            }
            for value in vars.values_mut() {
                *value = expand(value, env, missing);
            }
        }
        McpTransport::Http { url, headers } | McpTransport::Sse { url, headers } => {
            *url = expand(url, env, missing);
            for value in headers.values_mut() {
                *value = expand(value, env, missing);
            }
        }
        // A transport added to trusty-mcp later carries no field this
        // expansion knows; it reaches the grader as-is.
        _ => {}
    }
}

/// Claude Code's `${VAR}` / `${VAR:-default}` expansion of one string.
///
/// Why: a `.mcp.json` written for Claude Code commonly says
/// `"env": {"TOKEN": "${TOKEN}"}`. Passed through literally, that would
/// OVERWRITE the inherited real token with the text `${TOKEN}`.
/// What: each `${…}` is replaced by the variable's value when it is set (an
/// empty value counts as set), else by the text after `:-` when present, else
/// left as written and its name pushed onto `missing`. `$VAR` without braces
/// and an unterminated `${` are left untouched, as in Claude Code.
/// Test: `super::tests::mcp_json_tests::expansion_follows_claude_code_rules`.
pub fn expand(input: &str, env: EnvLookup<'_>, missing: &mut Vec<String>) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find("${") {
        let after = &rest[start + 2..];
        let Some(end) = after.find('}') else {
            break;
        };
        out.push_str(&rest[..start]);
        let inner = &after[..end];
        let (name, default) = match inner.split_once(":-") {
            Some((name, default)) => (name, Some(default)),
            None => (inner, None),
        };
        match (env(name), default) {
            (Some(value), _) => out.push_str(&value),
            (None, Some(default)) => out.push_str(default),
            (None, None) => {
                missing.push(name.to_string());
                out.push_str(&rest[start..start + 2 + end + 1]);
            }
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}

/// One skipped entry, logged and returned. Names the server, never a value.
fn skipped(path: &Path, server: &str, why: &str) -> McpIssue {
    tracing::warn!(
        path = %path.display(),
        server = %server,
        reason = %why,
        "mcp: skipping a `.mcp.json` server",
    );
    McpIssue {
        tier: McpTier::McpJson,
        path: path.to_path_buf(),
        detail: format!("the `.mcp.json` server {server:?} was skipped: {why}"),
        remedy: "Correct that entry. The other servers in the file are unaffected.".to_string(),
    }
}

/// A whole-file finding, logged and returned.
fn issue(path: &Path, detail: String, remedy: &str) -> McpIssue {
    tracing::warn!(path = %path.display(), detail = %detail, "mcp: `.mcp.json` could not be used");
    McpIssue {
        tier: McpTier::McpJson,
        path: path.to_path_buf(),
        detail,
        remedy: remedy.to_string(),
    }
}
