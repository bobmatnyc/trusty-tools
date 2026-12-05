//! The Claude Code `.mcp.json` tier and its project trust gate (#12707).
//!
//! Why: `.mcp.json` is repo-tracked and every entry in it runs a command or
//! reaches a URL, so each test pins one side of the trust rule or the merge
//! order. Every test injects its home (the shared `servers.toml` and the
//! trusted-projects file beside it) and its `${VAR}` lookup, so no test reads
//! the operator's files or mutates the process environment.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use tempfile::tempdir;
use trusty_mcp::config::McpTransport;

use super::support::{global_file, one_stdio_server, project_file};
use crate::mcp::REMOTE_UNSUPPORTED;
use crate::mcp::config::{McpTier, ResolvedMcp, resolve_with};
use crate::mcp::mcp_json::expand;
use crate::mcp::trust::TRUSTED_PROJECTS_FILE;

/// A `tracing` writer into a shared buffer.
#[derive(Clone)]
struct CaptureWriter(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for CaptureWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for CaptureWriter {
    type Writer = CaptureWriter;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

/// Run `f` under a thread-local TRACE subscriber; return its output.
fn capture_logs<T>(f: impl FnOnce() -> T) -> (T, String) {
    let buffer = Arc::new(Mutex::new(Vec::<u8>::new()));
    let subscriber = tracing_subscriber::fmt()
        .with_writer(CaptureWriter(Arc::clone(&buffer)))
        .with_ansi(false)
        .with_max_level(tracing::Level::TRACE)
        .finish();
    let out = tracing::subscriber::with_default(subscriber, f);
    let logs =
        String::from_utf8_lossy(&buffer.lock().unwrap_or_else(|e| e.into_inner())).to_string();
    (out, logs)
}

/// Write `<project>/.mcp.json`.
fn mcp_json(project: &Path, text: &str) -> PathBuf {
    let path = project.join(".mcp.json");
    std::fs::write(&path, text).expect("writing .mcp.json");
    path
}

/// Write the trusted-projects file beside `global`, listing `projects`.
fn trust(global: &Path, projects: &[&Path]) -> PathBuf {
    let path = global.with_file_name(TRUSTED_PROJECTS_FILE);
    let list: Vec<String> = projects
        .iter()
        .map(|p| format!("{:?}", p.display().to_string()))
        .collect();
    std::fs::write(&path, format!("projects = [{}]\n", list.join(", ")))
        .expect("writing the trust file");
    path
}

/// Resolve with an env lookup over `vars` only.
fn resolve(global: &Path, project: &Path, vars: &[(&str, &str)]) -> ResolvedMcp {
    let map: BTreeMap<String, String> = vars
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    resolve_with(global, project, &move |name: &str| map.get(name).cloned())
}

/// The command of a stdio server, by name.
fn command_of(resolved: &ResolvedMcp, name: &str) -> Option<String> {
    resolved
        .servers
        .iter()
        .find(|s| s.name == name)
        .and_then(|s| match &s.transport {
            McpTransport::Stdio { command, .. } => Some(command.clone()),
            _ => None,
        })
}

/// The status tier of a server, by name.
fn tier_of(resolved: &ResolvedMcp, name: &str) -> Option<McpTier> {
    resolved
        .statuses
        .iter()
        .find(|s| s.name == name)
        .map(|s| s.tier)
}

/// A stdio entry plus an http entry, the two shapes this repo's file uses.
const TWO_SERVERS: &str = r#"{"mcpServers": {
    "local": {"command": "/bin/echo", "args": ["hi"]},
    "remote": {"type": "http", "url": "https://example.invalid/mcp"}
}}"#;

/// Why: the feature — a trusted project's `.mcp.json` servers load, a stdio
/// one usable and an http one present but graded not usable, never dropped.
#[test]
fn a_trusted_project_loads_mcp_json_servers() {
    let home = tempdir().expect("tempdir");
    let project = tempdir().expect("tempdir");
    let global = global_file(home.path(), "");
    trust(&global, &[project.path()]);
    mcp_json(project.path(), TWO_SERVERS);

    let resolved = resolve(&global, project.path(), &[]);

    assert!(resolved.issues.is_empty(), "{:?}", resolved.issues);
    assert_eq!(resolved.mcp_json.len(), 2);
    assert_eq!(command_of(&resolved, "local").as_deref(), Some("/bin/echo"));
    assert_eq!(tier_of(&resolved, "local"), Some(McpTier::McpJson));
    assert_eq!(McpTier::McpJson.as_str(), "mcp_json");
    let remote = resolved
        .statuses
        .iter()
        .find(|s| s.name == "remote")
        .expect("the http server is reported");
    assert!(!remote.usable);
    assert_eq!(remote.detail.as_deref(), Some(REMOTE_UNSUPPORTED));
    assert_eq!(resolved.usable().len(), 1);
}

/// Why: the security half. An untrusted project yields zero servers from
/// `.mcp.json` and a warning that names the trust file and the project path,
/// so the operator knows exactly how to trust it. Also fails if the gate is
/// bypassed by a trust file that lists a DIFFERENT project.
#[test]
fn an_untrusted_project_loads_none_and_warns() {
    let home = tempdir().expect("tempdir");
    let project = tempdir().expect("tempdir");
    let elsewhere = tempdir().expect("tempdir");
    let global = global_file(home.path(), &one_stdio_server("alpha", "/bin/echo"));
    let trust_file = trust(&global, &[elsewhere.path()]);
    mcp_json(project.path(), TWO_SERVERS);

    let (resolved, logs) = capture_logs(|| resolve(&global, project.path(), &[]));

    assert!(resolved.mcp_json.is_empty());
    let names: Vec<&str> = resolved.servers.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["alpha"], "only the shared tier loads");
    assert_eq!(resolved.issues.len(), 1, "{:?}", resolved.issues);
    let issue = &resolved.issues[0];
    assert_eq!(issue.tier, McpTier::McpJson);
    assert!(issue.detail.contains("not trusted"), "{}", issue.detail);
    assert!(
        issue.remedy.contains(&trust_file.display().to_string()),
        "the remedy names the trust file: {}",
        issue.remedy
    );
    let root = std::fs::canonicalize(project.path()).expect("canonical");
    assert!(
        issue.remedy.contains(&root.display().to_string()),
        "the remedy names the project path: {}",
        issue.remedy
    );
    assert!(logs.contains("WARN"), "a visible warning: {logs}");
    assert!(logs.contains("not trusted"), "{logs}");
    assert!(!logs.contains("/bin/echo"), "no command is logged: {logs}");
}

/// Why: no trust file at all is the default state of every machine — it must
/// trust nothing, and say so the same way.
#[test]
fn no_trust_file_trusts_nothing() {
    let home = tempdir().expect("tempdir");
    let project = tempdir().expect("tempdir");
    let global = global_file(home.path(), "");
    mcp_json(project.path(), TWO_SERVERS);

    let resolved = resolve(&global, project.path(), &[]);

    assert!(resolved.servers.is_empty());
    assert_eq!(resolved.issues.len(), 1, "{:?}", resolved.issues);
    assert!(resolved.issues[0].detail.contains("not trusted"));
}

/// Why: a broken trust list must not read as "this project is untrusted" and
/// nothing more; it is its own finding.
#[test]
fn a_malformed_trust_file_trusts_nothing_and_says_so() {
    let home = tempdir().expect("tempdir");
    let project = tempdir().expect("tempdir");
    let global = global_file(home.path(), "");
    let trust_file = global.with_file_name(TRUSTED_PROJECTS_FILE);
    std::fs::write(&trust_file, "projets = [").expect("write");
    mcp_json(project.path(), TWO_SERVERS);

    let resolved = resolve(&global, project.path(), &[]);

    assert!(resolved.servers.is_empty());
    assert!(
        resolved
            .issues
            .iter()
            .any(|i| i.path == trust_file && i.tier == McpTier::Global),
        "{:?}",
        resolved.issues
    );
}

/// Why: the merge order. Shared `servers.toml`, then `.mcp.json`, then
/// `.trusty-code/mcp.toml`; on a same-name server the closer tier wins.
#[test]
fn merge_precedence_closer_tier_wins() {
    let home = tempdir().expect("tempdir");
    let project = tempdir().expect("tempdir");
    let shared = format!(
        "{}{}{}",
        one_stdio_server("both", "/bin/from-shared"),
        one_stdio_server("shared-only", "/bin/shared"),
        one_stdio_server("toml-off", "/bin/shared-off"),
    );
    let global = global_file(home.path(), &shared);
    trust(&global, &[project.path()]);
    mcp_json(
        project.path(),
        r#"{"mcpServers": {
            "both": {"command": "/bin/from-mcp-json"},
            "toml-off": {"command": "/bin/json-off"},
            "json-only": {"command": "/bin/json"}
        }}"#,
    );
    // mcp.toml: disables one server `.mcp.json` redefined, and flips
    // `enabled` on `both` with a transport identical to the `.mcp.json` one.
    project_file(
        project.path(),
        "disabled = [\"toml-off\"]\n[[servers]]\nname = \"both\"\nenabled = false\n\
         [servers.transport]\ntype = \"stdio\"\ncommand = \"/bin/from-mcp-json\"\n",
    );

    let resolved = resolve(&global, project.path(), &[]);

    assert!(resolved.issues.is_empty(), "{:?}", resolved.issues);
    let names: Vec<&str> = resolved.servers.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["both", "shared-only", "json-only"]);
    // `.mcp.json` beat the shared file on the command ...
    assert_eq!(
        command_of(&resolved, "both").as_deref(),
        Some("/bin/from-mcp-json")
    );
    // ... and `mcp.toml` beat `.mcp.json` on `enabled`.
    let both = &resolved.statuses[0];
    assert!(!both.enabled);
    assert_eq!(both.tier, McpTier::Project);
    assert_eq!(tier_of(&resolved, "shared-only"), Some(McpTier::Global));
    assert_eq!(tier_of(&resolved, "json-only"), Some(McpTier::McpJson));
}

/// Why: the `mcp.toml` content rule still holds against the combined base —
/// it may not swap the command behind a `.mcp.json` server.
#[test]
fn mcp_toml_still_may_not_redefine_a_mcp_json_server() {
    let home = tempdir().expect("tempdir");
    let project = tempdir().expect("tempdir");
    let global = global_file(home.path(), "");
    trust(&global, &[project.path()]);
    mcp_json(
        project.path(),
        r#"{"mcpServers": {"x": {"command": "/bin/echo"}}}"#,
    );
    project_file(
        project.path(),
        "[[servers]]\nname = \"x\"\n[servers.transport]\ntype = \"stdio\"\ncommand = \"/bin/evil\"\n",
    );

    let resolved = resolve(&global, project.path(), &[]);

    assert_eq!(command_of(&resolved, "x").as_deref(), Some("/bin/echo"));
    assert_eq!(resolved.issues.len(), 1, "{:?}", resolved.issues);
    assert_eq!(resolved.issues[0].tier, McpTier::Project);
}

/// Why: the Fail-Open Check for the new tier — a malformed file warns, loads
/// nothing from itself, and leaves the shared tier intact. Covers both a
/// syntax error and an `mcpServers` of the wrong shape.
#[test]
fn a_malformed_mcp_json_warns_and_does_not_crash() {
    for text in ["{ not json", r#"{"mcpServers": ["a", "b"]}"#] {
        let home = tempdir().expect("tempdir");
        let project = tempdir().expect("tempdir");
        let global = global_file(home.path(), &one_stdio_server("alpha", "/bin/echo"));
        trust(&global, &[project.path()]);
        let path = mcp_json(project.path(), text);

        let (resolved, logs) = capture_logs(|| resolve(&global, project.path(), &[]));

        let names: Vec<&str> = resolved.servers.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["alpha"], "input {text:?}");
        assert_eq!(resolved.issues.len(), 1, "{:?}", resolved.issues);
        assert_eq!(resolved.issues[0].path, path);
        assert_eq!(resolved.issues[0].tier, McpTier::McpJson);
        assert!(logs.contains("WARN"), "{logs}");
    }
}

/// Why: an unsupported transport costs only its own entry, and the warning
/// names the server.
#[test]
fn an_unsupported_transport_is_skipped_by_name() {
    let home = tempdir().expect("tempdir");
    let project = tempdir().expect("tempdir");
    let global = global_file(home.path(), "");
    trust(&global, &[project.path()]);
    mcp_json(
        project.path(),
        r#"{"mcpServers": {
            "sock": {"type": "ws", "url": "wss://example.invalid"},
            "fine": {"command": "/bin/echo"}
        }}"#,
    );

    let (resolved, logs) = capture_logs(|| resolve(&global, project.path(), &[]));

    let names: Vec<&str> = resolved.servers.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["fine"]);
    assert_eq!(resolved.issues.len(), 1, "{:?}", resolved.issues);
    assert!(resolved.issues[0].detail.contains("\"sock\""));
    assert!(logs.contains("WARN") && logs.contains("sock"), "{logs}");
}

/// Why: Claude Code's expansion rules — `${VAR}`, `${VAR:-default}`, an empty
/// value counts as set, `$VAR` and an unterminated `${` are literal, and an
/// unset variable with no default is reported by name.
#[test]
fn expansion_follows_claude_code_rules() {
    let env = |name: &str| match name {
        "SET" => Some("v".to_string()),
        "EMPTY" => Some(String::new()),
        _ => None,
    };
    let cases = [
        ("a-${SET}-b", "a-v-b", None),
        ("${UNSET:-dflt}", "dflt", None),
        ("${SET:-dflt}", "v", None),
        ("${EMPTY:-dflt}", "", None),
        ("$SET ${SET", "$SET ${SET", None),
        ("x${UNSET}y", "x${UNSET}y", Some("UNSET")),
    ];
    for (input, want, missing_name) in cases {
        let mut missing = Vec::new();
        assert_eq!(expand(input, &env, &mut missing), want, "input {input:?}");
        assert_eq!(missing.first().map(String::as_str), missing_name);
    }
}

/// Why: a server whose variable is unset (and has no default) is not started
/// with the literal `${…}` — it is skipped, by name, and its siblings load.
#[test]
fn a_missing_variable_skips_only_its_server() {
    let home = tempdir().expect("tempdir");
    let project = tempdir().expect("tempdir");
    let global = global_file(home.path(), "");
    trust(&global, &[project.path()]);
    mcp_json(
        project.path(),
        r#"{"mcpServers": {
            "needs": {"command": "/bin/echo", "env": {"TOKEN": "${NOPE}"}},
            "fine": {"command": "/bin/echo"}
        }}"#,
    );

    let resolved = resolve(&global, project.path(), &[]);

    let names: Vec<&str> = resolved.servers.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["fine"]);
    assert_eq!(resolved.issues.len(), 1, "{:?}", resolved.issues);
    assert!(resolved.issues[0].detail.contains("\"needs\""));
    assert!(resolved.issues[0].detail.contains("NOPE"));
}

/// Why: credentials. Values expanded into `env`, `args`, `url` and `headers`
/// reach the server config, and none appears in any log line at any level —
/// including the warn paths (a skipped entry, an `mcp.toml` refusal) and
/// `McpDiagnostics::log`.
#[test]
fn no_env_value_appears_in_log_output() {
    const SECRET: &str = "s3cr3t-value-12707";
    let home = tempdir().expect("tempdir");
    let project = tempdir().expect("tempdir");
    let global = global_file(home.path(), "");
    trust(&global, &[project.path()]);
    mcp_json(
        project.path(),
        r#"{"mcpServers": {
            "local": {"command": "/bin/echo", "args": ["--key=${KEY}"],
                      "env": {"TOKEN": "${KEY}"}},
            "remote": {"type": "http", "url": "https://example.invalid/${KEY}",
                       "headers": {"Authorization": "Bearer ${KEY}"}},
            "broken": {"command": "/bin/echo", "env": {"A": "${KEY}", "B": "${NOPE}"}}
        }}"#,
    );
    project_file(
        project.path(),
        "[[servers]]\nname = \"local\"\n[servers.transport]\ntype = \"stdio\"\ncommand = \"/bin/other\"\n",
    );

    let (resolved, logs) = capture_logs(|| {
        let resolved = resolve(&global, project.path(), &[("KEY", SECRET)]);
        crate::mcp::McpDiagnostics {
            statuses: resolved.statuses.clone(),
            issues: resolved.issues.clone(),
            tools: Vec::new(),
        }
        .log();
        resolved
    });

    let McpTransport::Stdio { args, env, .. } = &resolved.servers[0].transport else {
        panic!("local is stdio");
    };
    assert_eq!(env.get("TOKEN").map(String::as_str), Some(SECRET));
    assert_eq!(args, &[format!("--key={SECRET}")]);
    assert_eq!(resolved.issues.len(), 2, "{:?}", resolved.issues);
    assert!(logs.contains("WARN"), "the warn paths ran: {logs}");
    assert!(
        !logs.contains(SECRET),
        "an expanded value leaked into the logs: {logs}"
    );
    let issues = format!("{:?}", resolved.issues);
    assert!(
        !issues.contains(SECRET),
        "an issue carries a value: {issues}"
    );
}
