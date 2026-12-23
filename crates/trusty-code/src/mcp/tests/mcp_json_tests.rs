//! The Claude Code `.mcp.json` tier and its approval gate (#12707).
//!
//! Why: `.mcp.json` is repo-tracked and every entry in it runs a command or
//! reaches a URL, so each test pins one side of the approval rule or the merge
//! order. The rule is trusty-mpm's own Claude Code approval state, so the
//! fixtures write `settings.json` and `.claude.json` into the managed config
//! dir under an injected home — `<home>/.trusty-tools/mcp/servers.toml` and
//! `<home>/.trusty-tools/trusty-mpm/claude-config/` — plus an injected
//! `${VAR}` lookup. No test reads the operator's files or mutates the process
//! environment.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tempfile::tempdir;
use trusty_mcp::config::McpTransport;

use super::support::{one_stdio_server, project_file};
use crate::mcp::REMOTE_UNSUPPORTED;
use crate::mcp::config::{McpTier, ResolvedMcp, resolve_with};
use crate::mcp::mcp_json::expand;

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

/// A TRACE subscriber writing into a fresh buffer.
fn capturing() -> (impl tracing::Subscriber + Send + Sync, Arc<Mutex<Vec<u8>>>) {
    let buffer = Arc::new(Mutex::new(Vec::<u8>::new()));
    let subscriber = tracing_subscriber::fmt()
        .with_writer(CaptureWriter(Arc::clone(&buffer)))
        .with_ansi(false)
        .with_max_level(tracing::Level::TRACE)
        .finish();
    (subscriber, buffer)
}

/// The buffer's contents as text.
fn text_of(buffer: &Arc<Mutex<Vec<u8>>>) -> String {
    String::from_utf8_lossy(&buffer.lock().unwrap_or_else(|e| e.into_inner())).to_string()
}

/// Run `f` under a thread-local TRACE subscriber; return its output.
fn capture_logs<T>(f: impl FnOnce() -> T) -> (T, String) {
    let (subscriber, buffer) = capturing();
    let out = tracing::subscriber::with_default(subscriber, f);
    (out, text_of(&buffer))
}

/// Write the shared `servers.toml` at `<home>/.trusty-tools/mcp/servers.toml`.
fn global_at(home: &Path, text: &str) -> PathBuf {
    let dir = home.join(".trusty-tools").join("mcp"); // path-literal: allow (fixture: the documented layout, named by hand)
    std::fs::create_dir_all(&dir).expect("creating the mcp dir");
    let path = dir.join("servers.toml");
    std::fs::write(&path, text).expect("writing servers.toml");
    path
}

/// trusty-mpm's managed Claude config dir for that home, created.
fn approval_dir(home: &Path) -> PathBuf {
    let dir = home
        .join(".trusty-tools")
        .join("trusty-mpm")
        .join("claude-config");
    std::fs::create_dir_all(&dir).expect("creating the approval dir");
    dir
}

/// Write the managed `settings.json`.
fn settings(home: &Path, body: Value) -> PathBuf {
    let path = approval_dir(home).join("settings.json");
    std::fs::write(&path, body.to_string()).expect("writing settings.json");
    path
}

/// Write the managed `.claude.json` with one `projects` record under `key`.
fn project_record(home: &Path, key: &Path, record: Value) -> PathBuf {
    let path = approval_dir(home).join(".claude.json");
    let body = json!({ "projects": { key.display().to_string(): record } });
    std::fs::write(&path, body.to_string()).expect("writing .claude.json");
    path
}

/// Approve every `.mcp.json` server for every project, as the operator would.
fn approve_all(home: &Path) {
    settings(home, json!({"enableAllProjectMcpServers": true}));
}

/// Write `<project>/.mcp.json`.
fn mcp_json(project: &Path, text: &str) -> PathBuf {
    let path = project.join(".mcp.json");
    std::fs::write(&path, text).expect("writing .mcp.json");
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

/// The effective server names, in order.
fn names(resolved: &ResolvedMcp) -> Vec<&str> {
    resolved.servers.iter().map(|s| s.name.as_str()).collect()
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

/// Why: the feature — servers approved in the project's `.claude.json` record
/// load, a stdio one usable and an http one present but graded not usable.
#[test]
fn an_enabled_server_loads() {
    let home = tempdir().expect("tempdir");
    let project = tempdir().expect("tempdir");
    let global = global_at(home.path(), "");
    project_record(
        home.path(),
        project.path(),
        json!({"enabledMcpjsonServers": ["local", "remote"]}),
    );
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

/// Why: a refusal is final — `disabledMcpjsonServers` beats even a blanket
/// `enableAllProjectMcpServers` in the same tier, and it is not an issue.
#[test]
fn a_disabled_server_never_loads() {
    let home = tempdir().expect("tempdir");
    let project = tempdir().expect("tempdir");
    let global = global_at(home.path(), "");
    settings(
        home.path(),
        json!({"enableAllProjectMcpServers": true, "disabledMcpjsonServers": ["local"]}),
    );
    mcp_json(project.path(), TWO_SERVERS);

    let resolved = resolve(&global, project.path(), &[]);

    assert_eq!(names(&resolved), ["remote"]);
    assert!(resolved.issues.is_empty(), "{:?}", resolved.issues);
}

/// Why: #12707 — a refusal at the prompt lands in the project's `.claude.json`
/// record, a later tier than `settings.json`; a blanket enable there must not
/// start a server the operator refused in this project.
#[test]
fn a_project_refusal_beats_a_blanket_enable_in_settings() {
    let home = tempdir().expect("tempdir");
    let project = tempdir().expect("tempdir");
    let global = global_at(home.path(), "");
    approve_all(home.path());
    project_record(
        home.path(),
        project.path(),
        json!({"disabledMcpjsonServers": ["local"]}),
    );
    mcp_json(project.path(), TWO_SERVERS);

    let resolved = resolve(&global, project.path(), &[]);

    assert_eq!(names(&resolved), ["remote"]);
    assert!(command_of(&resolved, "local").is_none());
    assert!(resolved.issues.is_empty(), "{:?}", resolved.issues);
}

/// Why: #12707 — the same rule for an explicit `enabledMcpjsonServers` entry in
/// one tier and a refusal in another: the refusal wins.
#[test]
fn a_refusal_in_one_tier_beats_an_enabled_list_in_another() {
    let home = tempdir().expect("tempdir");
    let project = tempdir().expect("tempdir");
    let global = global_at(home.path(), "");
    settings(
        home.path(),
        json!({"enabledMcpjsonServers": ["local", "remote"]}),
    );
    project_record(
        home.path(),
        project.path(),
        json!({"disabledMcpjsonServers": ["remote"]}),
    );
    mcp_json(project.path(), TWO_SERVERS);

    let resolved = resolve(&global, project.path(), &[]);

    assert_eq!(names(&resolved), ["local"]);
    assert!(resolved.issues.is_empty(), "{:?}", resolved.issues);
}

/// Why: an undecided server must not run — `tcode` has no prompt — and the
/// operator must learn which server and how to approve it in trusty-mpm.
#[test]
fn an_undecided_server_does_not_load_and_is_reported() {
    let home = tempdir().expect("tempdir");
    let project = tempdir().expect("tempdir");
    let global = global_at(home.path(), &one_stdio_server("alpha", "/bin/echo"));
    settings(home.path(), json!({"enabledMcpjsonServers": ["local"]}));
    let path = mcp_json(project.path(), TWO_SERVERS);

    let (resolved, logs) = capture_logs(|| resolve(&global, project.path(), &[]));

    assert_eq!(names(&resolved), ["alpha", "local"]);
    assert_eq!(resolved.issues.len(), 1, "{:?}", resolved.issues);
    let issue = &resolved.issues[0];
    assert_eq!(issue.tier, McpTier::McpJson);
    assert_eq!(issue.path, path);
    assert!(issue.detail.contains("\"remote\""), "{}", issue.detail);
    assert!(!issue.detail.contains("\"local\""), "{}", issue.detail);
    assert!(issue.remedy.contains("trusty-mpm"), "{}", issue.remedy);
    assert!(
        issue.remedy.contains("enabledMcpjsonServers"),
        "{}",
        issue.remedy
    );
    assert!(logs.contains("WARN") && logs.contains("remote"), "{logs}");
}

/// Why: a clone must not approve itself. `enableAllProjectMcpServers` in the
/// repo's own `.claude/settings.json` or `settings.local.json` is ignored.
#[test]
fn the_repo_tier_cannot_approve_itself() {
    let home = tempdir().expect("tempdir");
    let project = tempdir().expect("tempdir");
    let global = global_at(home.path(), "");
    let repo_claude = project.path().join(".claude");
    std::fs::create_dir_all(&repo_claude).expect("mkdir");
    for file in ["settings.json", "settings.local.json"] {
        std::fs::write(
            repo_claude.join(file),
            json!({"enableAllProjectMcpServers": true, "enabledMcpjsonServers": ["local"]})
                .to_string(),
        )
        .expect("write");
    }
    mcp_json(project.path(), TWO_SERVERS);

    let resolved = resolve(&global, project.path(), &[]);

    assert!(resolved.servers.is_empty(), "{:?}", names(&resolved));
    assert_eq!(resolved.issues.len(), 1, "{:?}", resolved.issues);
    assert!(
        resolved.issues[0].detail.contains("not approved"),
        "{}",
        resolved.issues[0].detail
    );
}

/// Why: Claude Code may record the project under the path the session was
/// started from or under its canonical form; either key must match. A symlink
/// makes the two differ on every platform.
#[test]
#[cfg(unix)]
fn the_project_record_matches_the_literal_and_the_canonical_cwd() {
    let real = tempdir().expect("tempdir");
    let canonical = std::fs::canonicalize(real.path()).expect("canonical");
    for keyed_by_canonical in [false, true] {
        let home = tempdir().expect("tempdir");
        let link = home.path().join("checkout-link");
        std::os::unix::fs::symlink(real.path(), &link).expect("symlink");
        assert_ne!(link, canonical, "the literal and canonical cwd differ");
        let global = global_at(home.path(), "");
        let key = if keyed_by_canonical {
            &canonical
        } else {
            &link
        };
        project_record(
            home.path(),
            key,
            json!({"enabledMcpjsonServers": ["local"]}),
        );
        mcp_json(real.path(), TWO_SERVERS);

        let resolved = resolve(&global, &link, &[]);

        assert_eq!(
            names(&resolved),
            ["local"],
            "keyed by canonical: {keyed_by_canonical}"
        );
    }
}

/// Why: a broken approval file must not read as "nothing decided" or as
/// "everything approved" — it approves nothing and is a finding naming the
/// file. Covers a file that does not parse and one that cannot be read.
#[test]
fn an_unreadable_approval_file_is_an_issue_and_loads_nothing() {
    for unreadable in [false, true] {
        let home = tempdir().expect("tempdir");
        let project = tempdir().expect("tempdir");
        let global = global_at(home.path(), "");
        project_record(
            home.path(),
            project.path(),
            json!({"enabledMcpjsonServers": ["local", "remote"]}),
        );
        let broken = approval_dir(home.path()).join("settings.json");
        if unreadable {
            // A directory where the file belongs: read fails with EISDIR.
            std::fs::create_dir_all(&broken).expect("mkdir");
        } else {
            std::fs::write(&broken, "{ not json").expect("write");
        }
        mcp_json(project.path(), TWO_SERVERS);

        let resolved = resolve(&global, project.path(), &[]);

        assert!(resolved.servers.is_empty(), "{:?}", names(&resolved));
        assert_eq!(resolved.issues.len(), 1, "{:?}", resolved.issues);
        assert_eq!(resolved.issues[0].path, broken, "unreadable: {unreadable}");
    }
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
    let global = global_at(home.path(), &shared);
    approve_all(home.path());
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
    assert_eq!(names(&resolved), ["both", "shared-only", "json-only"]);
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
    let global = global_at(home.path(), "");
    approve_all(home.path());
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
        let global = global_at(home.path(), &one_stdio_server("alpha", "/bin/echo"));
        approve_all(home.path());
        let path = mcp_json(project.path(), text);

        let (resolved, logs) = capture_logs(|| resolve(&global, project.path(), &[]));

        assert_eq!(names(&resolved), ["alpha"], "input {text:?}");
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
    let global = global_at(home.path(), "");
    approve_all(home.path());
    mcp_json(
        project.path(),
        r#"{"mcpServers": {
            "sock": {"type": "ws", "url": "wss://example.invalid"},
            "fine": {"command": "/bin/echo"}
        }}"#,
    );

    let (resolved, logs) = capture_logs(|| resolve(&global, project.path(), &[]));

    assert_eq!(names(&resolved), ["fine"]);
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
    let global = global_at(home.path(), "");
    approve_all(home.path());
    mcp_json(
        project.path(),
        r#"{"mcpServers": {
            "needs": {"command": "/bin/echo", "env": {"TOKEN": "${NOPE}"}},
            "fine": {"command": "/bin/echo"}
        }}"#,
    );

    let resolved = resolve(&global, project.path(), &[]);

    assert_eq!(names(&resolved), ["fine"]);
    assert_eq!(resolved.issues.len(), 1, "{:?}", resolved.issues);
    assert!(resolved.issues[0].detail.contains("\"needs\""));
    assert!(resolved.issues[0].detail.contains("NOPE"));
}

/// Why: credentials. Values expanded into `command`, `env`, `args`, `url` and
/// `headers` reach the server config, and none appears in any log line at any
/// level or in any finding — including the warn paths (a skipped entry, an
/// `mcp.toml` refusal), a spawn failure of a command carrying the value
/// (through `connect_within`), and `McpDiagnostics::log`.
#[tokio::test(flavor = "current_thread")]
async fn no_env_value_appears_in_log_output() {
    const SECRET: &str = "s3cr3t-value-12707";
    let home = tempdir().expect("tempdir");
    let project = tempdir().expect("tempdir");
    let global = global_at(home.path(), "");
    approve_all(home.path());
    mcp_json(
        project.path(),
        r#"{"mcpServers": {
            "ghost": {"command": "/nonexistent/${KEY}/mcp-server"},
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

    // Thread-local, and a current-thread runtime keeps every await on it.
    let (subscriber, buffer) = capturing();
    let guard = tracing::subscriber::set_default(subscriber);
    let resolved = resolve(&global, project.path(), &[("KEY", SECRET)]);
    let ghost = resolved
        .servers
        .iter()
        .find(|s| s.name == "ghost")
        .expect("the ghost server resolved");
    assert_eq!(
        command_of(&resolved, "ghost").as_deref(),
        Some(format!("/nonexistent/{SECRET}/mcp-server").as_str())
    );
    let reason = crate::mcp::spawn::connect_within(ghost, std::time::Duration::from_secs(5))
        .await
        .err()
        .expect("a missing binary is refused");
    let mut statuses = resolved.statuses.clone();
    for status in statuses.iter_mut().filter(|s| s.name == "ghost") {
        status.usable = false;
        status.detail = Some(reason.clone());
    }
    crate::mcp::McpDiagnostics {
        statuses,
        issues: resolved.issues.clone(),
        tools: Vec::new(),
    }
    .log();
    drop(guard);
    let logs = text_of(&buffer);

    let local = resolved
        .servers
        .iter()
        .find(|s| s.name == "local")
        .expect("local resolved");
    let McpTransport::Stdio { args, env, .. } = &local.transport else {
        panic!("local is stdio");
    };
    assert_eq!(env.get("TOKEN").map(String::as_str), Some(SECRET));
    assert_eq!(args, &[format!("--key={SECRET}")]);
    assert_eq!(resolved.issues.len(), 2, "{:?}", resolved.issues);
    assert!(logs.contains("WARN"), "the warn paths ran: {logs}");
    assert!(
        !reason.contains(SECRET),
        "the spawn failure reason carries a value: {reason}"
    );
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
