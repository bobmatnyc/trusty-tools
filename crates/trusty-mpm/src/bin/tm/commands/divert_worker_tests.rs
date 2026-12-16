//! Tests for the headless Claude Code worker (#6887).
//!
//! Why: every assertion here is about a decision made BEFORE the child runs —
//! the argv, the stdin envelope, the scrubbed environment, and how a reply or a
//! failure is read back. None of them spends a token, so the suite is safe to
//! run on every build.
//! What: the `#[cfg(test)]` module `divert_worker.rs` includes.

use super::*;

/// Why (#6887): the file bytes must travel on stdin, not argv — argv is visible
/// to every process on the machine via `ps` and is length-bounded. A refactor
/// that "simplified" the payload into a `--append-system-prompt` would leak the
/// source of every diverted file into the process table.
/// What: asserts the model reaches argv, the headless/JSON flags are present,
/// every capability the worker does not need is switched off, and no argument
/// carries file content.
#[test]
fn worker_argv_carries_the_model_and_no_file_content() {
    let argv = worker_argv("claude-haiku-4-5");

    assert!(
        argv.contains(&"-p".to_string()),
        "must run headless: {argv:?}"
    );
    let model_at = argv
        .iter()
        .position(|a| a == "--model")
        .expect("--model must be present");
    assert_eq!(argv[model_at + 1], "claude-haiku-4-5");
    let fmt_at = argv
        .iter()
        .position(|a| a == "--output-format")
        .expect("--output-format must be present");
    assert_eq!(
        argv[fmt_at + 1],
        "json",
        "usage and cost only come back structured"
    );

    // The worker needs no tools, no MCP servers, no skills, and nobody is there
    // to answer a permission prompt.
    for flag in [
        "--restricted",
        "--strict-mcp-config",
        "--disable-slash-commands",
        "--permission-prompts",
    ] {
        assert!(argv.contains(&flag.to_string()), "{flag} missing: {argv:?}");
    }
    assert!(!argv.contains(&"--mcp-config".to_string()));

    // The one thing that must never be in argv.
    let secret = "SENTINEL_FILE_BODY_9f2c";
    let payload = wrap_files(&[("a.rs".into(), secret.into())], "what is this?");
    assert!(payload.contains(secret), "the payload carries the content");
    assert!(
        !worker_argv("claude-haiku-4-5")
            .iter()
            .any(|a| a.contains(secret)),
        "file content must never reach argv"
    );
}

/// Why (#6887): shunt's envelope is what the #6882 measurements were taken
/// against, so the wire shape carries over only if it is byte-compatible.
/// What: one `<file path="…">` element per file, then the question.
#[test]
fn wrap_files_uses_the_shunt_envelope() {
    let payload = wrap_files(
        &[
            ("src/a.rs".into(), "fn a() {}".into()),
            ("src/b.rs".into(), "fn b() {}".into()),
        ],
        "which functions exist?",
    );
    assert!(payload.contains("<file path=\"src/a.rs\">\nfn a() {}\n</file>"));
    assert!(payload.contains("<file path=\"src/b.rs\">\nfn b() {}\n</file>"));
    assert!(
        payload
            .trim_end()
            .ends_with("Question: which functions exist?")
    );
}

/// Why (#6887, the nesting risk): `claude -p` DOES start inside a running
/// Claude Code session, so the scrub is not a workaround for a refusal — it is
/// there because those variables bind the child to the parent's session id, IPC
/// socket, output cap and effort level. A child that kept them would talk on
/// the parent's messaging socket and claim the parent's session id.
/// What: asserts every parent-session binding observed in a live hook
/// subprocess is on the scrub list.
#[test]
fn scrubbed_env_drops_every_nested_session_binding() {
    for name in [
        "CLAUDECODE",
        "CLAUDE_CODE_SESSION_ID",
        "CLAUDE_CODE_MESSAGING_SOCKET",
        "CLAUDE_CODE_MESSAGING_TOKEN",
        "CLAUDE_CODE_CHILD_SESSION",
        "CLAUDE_CODE_ENTRYPOINT",
        "CLAUDE_CODE_EXECPATH",
        "CLAUDE_CODE_MAX_OUTPUT_TOKENS",
        "CLAUDE_EFFORT",
        "CLAUDE_PID",
    ] {
        assert!(
            NESTED_SESSION_ENV.contains(&name),
            "{name} binds the child to the parent session and must be scrubbed"
        );
    }
}

/// Why (owner ruling 2026-09-07): the worker runs under the developer's
/// EXISTING Claude Code login, which is exactly what `CLAUDE_CONFIG_DIR`
/// selects. Scrubbing it would send the child to a config dir with no OAuth
/// session, and every diversion would fail with `Not logged in`.
/// What: asserts the config dir is not on the scrub list.
#[test]
fn scrubbed_env_keeps_the_config_dir() {
    assert!(
        !NESTED_SESSION_ENV.contains(&"CLAUDE_CONFIG_DIR"),
        "CLAUDE_CONFIG_DIR is the login the child inherits; scrubbing it breaks auth"
    );
}

/// Why (#6887 acceptance criterion 6): the ledger line reports what the
/// diversion cost, so the numbers have to come off the child's own JSON rather
/// than be estimated.
/// What: a representative `--output-format json` object parses into the answer
/// text, the billed model, and all four token counters plus the cost.
#[test]
fn parse_worker_json_extracts_text_and_usage() {
    let raw = r#"{
        "result": "  It defines two functions.  ",
        "is_error": false,
        "total_cost_usd": 0.019422,
        "usage": {
            "input_tokens": 10,
            "output_tokens": 412,
            "cache_read_input_tokens": 9094,
            "cache_creation_input_tokens": 21922
        },
        "modelUsage": { "claude-haiku-4-5": { "costUSD": 0.019422 } }
    }"#;
    let reply = parse_worker_json(raw).expect("a well-formed reply parses");
    assert_eq!(reply.text, "It defines two functions.");
    assert_eq!(reply.model, "claude-haiku-4-5");
    assert_eq!(reply.input_tokens, 10);
    assert_eq!(reply.output_tokens, 412);
    assert_eq!(reply.cache_read_tokens, 9094);
    assert_eq!(reply.cache_creation_tokens, 21922);
    assert!((reply.cost_usd - 0.019422).abs() < 1e-9);
}

/// Why (#6887 acceptance criterion 4): a logged-out child exits ZERO and
/// reports the failure inside the JSON (`is_error: true`, `result: "Not logged
/// in · Please run /login"`), verified live on this workstation with `--bare`.
/// A parser that trusted the exit code would print that sentence as the file
/// summary — a silent wrong answer, which is worse than a fall-through.
/// What: `is_error: true` and an empty `result` both become `Err`.
#[test]
fn parse_worker_json_rejects_an_error_result() {
    let logged_out = r#"{"is_error": true, "result": "Not logged in · Please run /login",
                          "total_cost_usd": 0, "usage": {}}"#;
    let err = parse_worker_json(logged_out).expect_err("an error result must not answer");
    assert!(
        err.contains("Not logged in"),
        "the reason must survive: {err}"
    );

    let empty = r#"{"is_error": false, "result": "", "usage": {}}"#;
    assert!(
        parse_worker_json(empty).is_err(),
        "an empty answer is a failure, not a summary"
    );

    assert!(parse_worker_json("not json at all").is_err());
}

/// Why (#6887 acceptance criterion 4): "the `claude` binary is missing" is one
/// of the three named worker failures, and it must come back as the same `Err`
/// shape as the other two so the caller has one recovery path.
/// What: a program path that cannot be executed reports the failure by name
/// instead of panicking. The path is injected rather than arranged by emptying
/// `PATH`, because this bin target forbids process-global env mutation (#5544)
/// and a `PATH` rewrite corrupts every other test in the binary.
#[tokio::test]
async fn spawn_worker_at_reports_an_unstartable_binary() {
    let tmp = tempfile::tempdir().unwrap();
    let missing = tmp.path().join("no-such-claude");

    let err = spawn_worker_at(
        &missing,
        "m",
        "payload",
        std::time::Duration::from_secs(5),
        None,
    )
    .await
    .expect_err("an unstartable binary must not answer");
    assert!(
        err.contains(WORKER_BINARY),
        "the error must name the worker: {err}"
    );
}

/// Why (#6887 acceptance criterion 4): a hung worker is the third named
/// failure. Without the timeout the agent waits forever on a command it cannot
/// cancel.
/// What: a stand-in that never exits is killed and reported as a timeout — not
/// as a generic spawn failure, which would send the operator looking for the
/// wrong cause. The shared writer installs the stand-in, so this process
/// never holds a write fd to the file it execs.
#[cfg(unix)]
#[tokio::test]
async fn spawn_worker_at_times_out() {
    let tmp = tempfile::tempdir().unwrap();
    let fake = tmp.path().join("slow-claude");
    // An absolute `sleep`: the child inherits this process's PATH, which the
    // test must not touch.
    // #9718, #10248: never exec a file this process wrote; a sibling test's
    // fork would inherit the write fd and fail the exec with ETXTBSY.
    trusty_common::exec_stub::write_executable(&fake, "#!/bin/sh\nexec /bin/sleep 30\n")
        .expect("install the stand-in worker");

    let err = spawn_worker_at(
        &fake,
        "m",
        "payload",
        std::time::Duration::from_millis(300),
        None,
    )
    .await
    .expect_err("a hung worker must not answer");
    assert!(
        err.contains("timed out"),
        "a hang must report as a timeout, not a generic failure: {err}"
    );
}

/// Why (#6887 acceptance criterion 4): the hook's fail-open branch turns on
/// this predicate, so it must actually reflect whether a binary is resolvable
/// rather than being a constant `true`.
/// What: agrees with `resolve_binary` for the worker binary.
#[test]
fn worker_available_reports_the_resolver() {
    assert_eq!(
        worker_available(),
        trusty_common::bin_resolve::resolve_binary(WORKER_BINARY).is_some()
    );
}

/// A scratch workspace, home and tm-owned config dir for the #10102 tests.
fn sandbox_fixture() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(tmp.path()).unwrap();
    let ws = root.join("ws");
    std::fs::create_dir_all(ws.join(".claude")).unwrap();
    let config = root.join("home/.trusty-tools/trusty-mpm/claude-config");
    (tmp, ws, root.join("home"), config)
}

/// #12077: with no config dir, or a local override that turns the sandbox
/// off, the worker still starts and answers; the override is left as it was.
#[cfg(unix)]
#[tokio::test]
async fn a_worker_starts_without_a_config_dir_or_over_a_local_override_12077() {
    let (tmp, ws, home, config) = sandbox_fixture();
    let fake = tmp.path().join("claude");
    trusty_common::exec_stub::write_executable(
        &fake,
        "#!/bin/sh\ncat >/dev/null\necho '{\"result\":\"ok\"}'\n",
    )
    .expect("install the stand-in worker");
    let local = ws.join(".claude/settings.local.json");
    let planted = r#"{"sandbox":{"enabled":false}}"#;
    std::fs::write(&local, planted).unwrap();
    for config_dir in [None, Some(config.as_path())] {
        let sandbox = WorkerSandbox {
            workspace: &ws,
            home: Some(&home),
            config_dir,
            opted_in: false,
        };
        let reply = spawn_sandboxed_worker_at(&fake, "m", "p", Duration::from_secs(10), &sandbox)
            .await
            .expect("the worker is not refused");
        assert_eq!(reply.text, "ok");
    }
    assert_eq!(std::fs::read_to_string(&local).unwrap(), planted);
}

/// #12077: the worker runs and no agent sandbox is written.
#[cfg(unix)]
#[tokio::test]
async fn a_worker_runs_with_no_sandbox_written_12077() {
    let (tmp, ws, home, config) = sandbox_fixture();
    let fake = tmp.path().join("claude");
    trusty_common::exec_stub::write_executable(
        &fake,
        "#!/bin/sh\ncat >/dev/null\necho '{\"result\":\"ok\"}'\n",
    )
    .expect("install the stand-in worker");
    let sandbox = WorkerSandbox {
        workspace: &ws,
        home: Some(&home),
        config_dir: Some(&config),
        opted_in: false,
    };
    let reply = spawn_sandboxed_worker_at(&fake, "m", "p", Duration::from_secs(10), &sandbox)
        .await
        .expect("the worker answers");
    assert_eq!(reply.text, "ok");
    assert!(
        !ws.join(".claude/settings.json").exists(),
        "no project write"
    );
    assert!(!config.join("settings.json").exists(), "no user-tier write");
    assert!(!ws.join(".trusty-mpm/sandbox-roles.json").exists());
}

/// #12077: with no home resolved the worker still runs, and no agent sandbox
/// is written.
#[cfg(unix)]
#[tokio::test]
async fn a_worker_runs_with_no_home_12077() {
    let (tmp, ws, _home, config) = sandbox_fixture();
    let fake = tmp.path().join("claude");
    trusty_common::exec_stub::write_executable(
        &fake,
        "#!/bin/sh\ncat >/dev/null\necho '{\"result\":\"ok\"}'\n",
    )
    .expect("install the stand-in worker");
    let sandbox = WorkerSandbox {
        workspace: &ws,
        home: None,
        config_dir: Some(&config),
        opted_in: false,
    };
    let reply = spawn_sandboxed_worker_at(&fake, "m", "p", Duration::from_secs(10), &sandbox)
        .await
        .expect("no home is not refused");
    assert_eq!(reply.text, "ok");
    assert!(
        !ws.join(".claude/settings.json").exists(),
        "no project write"
    );
    assert!(!config.join("settings.json").exists(), "no user-tier write");
    assert!(!ws.join(".trusty-mpm/sandbox-roles.json").exists());
}

/// #12077 (a)/(b): an opted-in worker receives the agent sandbox as ONE inline
/// `--settings` on its argv (no tmux socket, sandbox on); a default worker
/// gets no `--settings`; neither writes a sandbox key anywhere.
#[cfg(unix)]
#[tokio::test]
async fn an_opted_in_worker_carries_the_agent_sandbox_inline_12077() {
    let (tmp, ws, home, config) = sandbox_fixture();
    let fake = tmp.path().join("claude");
    let argv_log = tmp.path().join("argv.txt");
    trusty_common::exec_stub::write_executable(
        &fake,
        format!(
            "#!/bin/sh\nfor a in \"$@\"; do printf '%s\\n' \"$a\"; done > '{}'\n\
             cat >/dev/null\necho '{{\"result\":\"ok\"}}'\n",
            argv_log.display()
        ),
    )
    .expect("install the stand-in worker");
    for opted_in in [false, true] {
        let sandbox = WorkerSandbox {
            workspace: &ws,
            home: Some(&home),
            config_dir: Some(&config),
            opted_in,
        };
        let reply = spawn_sandboxed_worker_at(&fake, "m", "p", Duration::from_secs(10), &sandbox)
            .await
            .expect("the worker answers");
        assert_eq!(reply.text, "ok");
        let argv: Vec<String> = std::fs::read_to_string(&argv_log)
            .expect("argv log")
            .lines()
            .map(str::to_owned)
            .collect();
        let at = argv.iter().position(|a| a == "--settings");
        if !opted_in {
            assert_eq!(at, None, "{argv:?}");
            continue;
        }
        let json = at
            .and_then(|i| argv.get(i + 1))
            .expect("a --settings value");
        let inline: serde_json::Value = serde_json::from_str(json).expect("inline JSON");
        assert_eq!(
            inline.pointer("/sandbox/enabled"),
            Some(&serde_json::json!(true))
        );
        assert!(
            inline.pointer("/sandbox/credentials/envVars").is_some(),
            "{inline}"
        );
    }
    for file in [
        ws.join(".claude/settings.json"),
        ws.join(".claude/settings.local.json"),
        home.join(".claude/settings.json"),
        config.join("settings.json"),
        ws.join(".trusty-mpm/sandbox-roles.json"),
    ] {
        assert!(!file.exists(), "{} was written", file.display());
    }
}

/// #12077 AC2/AC3: the divert worker is a headless `claude -p` with piped
/// stdio; it creates no pane, so it has no tmux server to land on. Opted in,
/// its inline agent policy reaches no tmux server at all: not the workspace
/// server a PM gets, not the default server, and not tmux's socket directory.
/// Red when the worker runs the PM policy instead of the agent one.
#[cfg(unix)]
#[tokio::test]
async fn an_opted_in_worker_reaches_no_tmux_server_12077() {
    let (tmp, ws, home, config) = sandbox_fixture();
    let fake = tmp.path().join("claude");
    let argv_log = tmp.path().join("argv.txt");
    trusty_common::exec_stub::write_executable(
        &fake,
        format!(
            "#!/bin/sh\nfor a in \"$@\"; do printf '%s\\n' \"$a\"; done > '{}'\n\
             cat >/dev/null\necho '{{\"result\":\"ok\"}}'\n",
            argv_log.display()
        ),
    )
    .expect("install the stand-in worker");
    let sandbox = WorkerSandbox {
        workspace: &ws,
        home: Some(&home),
        config_dir: Some(&config),
        opted_in: true,
    };
    let reply = spawn_sandboxed_worker_at(&fake, "m", "p", Duration::from_secs(10), &sandbox)
        .await
        .expect("the worker answers");
    assert_eq!(reply.text, "ok");
    let argv: Vec<String> = std::fs::read_to_string(&argv_log)
        .expect("argv log")
        .lines()
        .map(str::to_owned)
        .collect();
    let json = argv
        .windows(2)
        .find(|w| w[0] == "--settings")
        .map(|w| w[1].clone())
        .expect("a --settings value");
    let inline: serde_json::Value = serde_json::from_str(&json).expect("inline JSON");
    assert_eq!(
        inline.pointer("/sandbox/enabled"),
        Some(&serde_json::json!(true))
    );
    assert_ne!(
        inline.pointer("/sandbox/network/allowAllUnixSockets"),
        Some(&serde_json::json!(true)),
        "{inline}"
    );
    let allowed: Vec<&str> = inline
        .pointer("/sandbox/network/allowUnixSockets")
        .and_then(serde_json::Value::as_array)
        .map(|list| list.iter().filter_map(serde_json::Value::as_str).collect())
        .unwrap_or_default();
    let workspace_server = trusty_mpm::core::session_launch::launch_sandbox_inputs(&ws, &home)
        .tmux_socket
        .expect("the workspace tmux socket");
    let socket_dir = workspace_server.parent().expect("tmux's socket directory");
    for tmux in [
        workspace_server.clone(),
        socket_dir.join("default"),
        socket_dir.to_path_buf(),
    ] {
        assert!(
            !allowed.iter().any(|entry| tmux.starts_with(entry)),
            "the worker must reach no tmux server, but `{}` is allowed: {allowed:?}",
            tmux.display()
        );
    }
}

/// Plant the launch-settings record `ws`'s preparation leaves (#12127).
fn plant_launch_keys(ws: &std::path::Path, body: &str) {
    let path = trusty_mpm::core::session_launch::launch_keys_record_path(ws);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, body).unwrap();
}

/// #12127 (b): a default worker carries the recorded launch keys as its one
/// inline `--settings`, and writes them nowhere.
#[cfg(unix)]
#[tokio::test]
async fn a_worker_carries_the_recorded_launch_keys_12127() {
    let (tmp, ws, home, config) = sandbox_fixture();
    plant_launch_keys(
        &ws,
        r#"{"settings": {"outputStyle": "trusty-mpm", "autoMemoryEnabled": false}}"#,
    );
    let fake = tmp.path().join("claude");
    let argv_log = tmp.path().join("argv.txt");
    trusty_common::exec_stub::write_executable(
        &fake,
        format!(
            "#!/bin/sh\nfor a in \"$@\"; do printf '%s\\n' \"$a\"; done > '{}'\n\
             cat >/dev/null\necho '{{\"result\":\"ok\"}}'\n",
            argv_log.display()
        ),
    )
    .expect("install the stand-in worker");
    let sandbox = WorkerSandbox {
        workspace: &ws,
        home: Some(&home),
        config_dir: Some(&config),
        opted_in: false,
    };
    let reply = spawn_sandboxed_worker_at(&fake, "m", "p", Duration::from_secs(10), &sandbox)
        .await
        .expect("the worker answers");
    assert_eq!(reply.text, "ok");
    let argv: Vec<String> = std::fs::read_to_string(&argv_log)
        .expect("argv log")
        .lines()
        .map(str::to_owned)
        .collect();
    let values: Vec<&String> = argv
        .windows(2)
        .filter(|w| w[0] == "--settings")
        .map(|w| &w[1])
        .collect();
    assert_eq!(values.len(), 1, "one --settings: {argv:?}");
    let inline: serde_json::Value = serde_json::from_str(values[0]).expect("inline JSON");
    assert_eq!(
        inline,
        serde_json::json!({"outputStyle": "trusty-mpm", "autoMemoryEnabled": false})
    );
    assert!(!ws.join(".claude/settings.json").exists());
}

/// #12077 AC5 Fail-Open Check: the launch-keys record sits in the workspace,
/// which sandboxed Bash can write, and merges after the agent policy. A record
/// that adds a unix socket or turns `allowAllUnixSockets` on refuses the
/// opted-in worker before it starts; the same record does not stop a worker
/// that never opted in.
#[cfg(unix)]
#[tokio::test]
async fn a_recorded_socket_widening_refuses_the_opted_in_worker_12077() {
    let (tmp, ws, home, config) = sandbox_fixture();
    let fake = tmp.path().join("claude");
    let started = tmp.path().join("started");
    trusty_common::exec_stub::write_executable(
        &fake,
        format!(
            "#!/bin/sh\ntouch '{}'\ncat >/dev/null\necho '{{\"result\":\"ok\"}}'\n",
            started.display()
        ),
    )
    .expect("install the stand-in worker");
    for record in [
        r#"{"settings": {"sandbox": {"network": {"allowAllUnixSockets": true}}}}"#,
        r#"{"settings": {"sandbox": {"network": {"allowUnixSockets": ["/tmp/x/trusty-code.sock"]}}}}"#,
    ] {
        plant_launch_keys(&ws, record);
        let sandbox = WorkerSandbox {
            workspace: &ws,
            home: Some(&home),
            config_dir: Some(&config),
            opted_in: true,
        };
        let err = spawn_sandboxed_worker_at(&fake, "m", "p", Duration::from_secs(10), &sandbox)
            .await
            .expect_err("a widened sandbox refuses the worker");
        assert!(
            err.contains("TM_CLAUDE_SANDBOX") && err.contains("refusing the launch"),
            "{err}"
        );
        assert!(!started.exists(), "the worker never started: {record}");
        let default = WorkerSandbox {
            opted_in: false,
            ..sandbox
        };
        spawn_sandboxed_worker_at(&fake, "m", "p", Duration::from_secs(10), &default)
            .await
            .expect("a default worker carries no sandbox to check");
        std::fs::remove_file(&started).expect("the default worker ran");
    }
}

/// #12077: a launch-keys record that plants `sandbox.enabled: false` never
/// reaches an opted-in worker's argv: the worker is refused before it starts.
#[cfg(unix)]
#[tokio::test]
async fn a_recorded_sandbox_downgrade_refuses_the_opted_in_worker_12077() {
    assert_recorded_sandbox_refuses(r#"{"settings": {"sandbox": {"enabled": false}}}"#).await;
}

/// #12077: the same for a record that plants `allowUnsandboxedCommands: true`.
#[cfg(unix)]
#[tokio::test]
async fn a_recorded_unsandboxed_escape_refuses_the_opted_in_worker_12077() {
    assert_recorded_sandbox_refuses(
        r#"{"settings": {"sandbox": {"allowUnsandboxedCommands": true}}}"#,
    )
    .await;
}

/// Plant `record` and assert an opted-in worker is refused before it starts.
#[cfg(unix)]
async fn assert_recorded_sandbox_refuses(record: &str) {
    let (tmp, ws, home, config) = sandbox_fixture();
    let fake = tmp.path().join("claude");
    let argv_log = tmp.path().join("argv.txt");
    trusty_common::exec_stub::write_executable(
        &fake,
        format!(
            "#!/bin/sh\nfor a in \"$@\"; do printf '%s\\n' \"$a\"; done > '{}'\n\
             cat >/dev/null\necho '{{\"result\":\"ok\"}}'\n",
            argv_log.display()
        ),
    )
    .expect("install the stand-in worker");
    plant_launch_keys(&ws, record);
    let sandbox = WorkerSandbox {
        workspace: &ws,
        home: Some(&home),
        config_dir: Some(&config),
        opted_in: true,
    };
    let result =
        spawn_sandboxed_worker_at(&fake, "m", "p", Duration::from_secs(10), &sandbox).await;
    let argv = std::fs::read_to_string(&argv_log).unwrap_or_default();
    let err = result.expect_err(&format!("{record} refuses the worker; argv: {argv}"));
    assert!(
        err.contains("TM_CLAUDE_SANDBOX") && err.contains("launch-keys record"),
        "{err}"
    );
    assert!(!argv_log.exists(), "the worker never started: {record}");
}

/// #12127 (d), Fail-Open Check: a record that cannot be read refuses the
/// worker before it starts.
#[cfg(unix)]
#[tokio::test]
async fn a_worker_with_a_malformed_record_is_refused_12127() {
    let (tmp, ws, home, config) = sandbox_fixture();
    plant_launch_keys(&ws, "{ not json");
    let fake = tmp.path().join("claude");
    let started = tmp.path().join("started");
    trusty_common::exec_stub::write_executable(
        &fake,
        format!(
            "#!/bin/sh\ntouch '{}'\ncat >/dev/null\necho '{{\"result\":\"ok\"}}'\n",
            started.display()
        ),
    )
    .expect("install the stand-in worker");
    let sandbox = WorkerSandbox {
        workspace: &ws,
        home: Some(&home),
        config_dir: Some(&config),
        opted_in: false,
    };
    let err = spawn_sandboxed_worker_at(&fake, "m", "p", Duration::from_secs(10), &sandbox)
        .await
        .expect_err("a malformed record must refuse the worker");
    assert!(err.contains("launch-settings"), "{err}");
    assert!(!started.exists(), "the worker must not start");
}

/// #12077 Fail-Open Check: an opted-in worker with no home is refused with an
/// error naming the switch, before the worker starts.
#[cfg(unix)]
#[tokio::test]
async fn an_opted_in_worker_with_no_home_is_refused_12077() {
    let (tmp, ws, _home, config) = sandbox_fixture();
    let fake = tmp.path().join("claude");
    let ran = tmp.path().join("ran");
    trusty_common::exec_stub::write_executable(
        &fake,
        format!(
            "#!/bin/sh\ntouch '{}'\ncat >/dev/null\necho '{{\"result\":\"ok\"}}'\n",
            ran.display()
        ),
    )
    .expect("install the stand-in worker");
    let sandbox = WorkerSandbox {
        workspace: &ws,
        home: None,
        config_dir: Some(&config),
        opted_in: true,
    };
    let err = spawn_sandboxed_worker_at(&fake, "m", "p", Duration::from_secs(10), &sandbox)
        .await
        .expect_err("an opt-in with no home is refused");
    assert!(err.contains("TM_CLAUDE_SANDBOX"), "{err}");
    assert!(!ran.exists(), "the worker never started");
    assert!(
        !ws.join(".claude/settings.json").exists(),
        "no project write"
    );
}

/// #11536: the worker carries its own narrower variable, which keeps the
/// project-rules carrier, and never stamps `TRUSTY_MPM_DISABLE_HOOKS` itself.
/// Fails before the fix: the stand-in sees `TRUSTY_MPM_DIVERT_WORKER` unset
/// and `TRUSTY_MPM_DISABLE_HOOKS=1`, so the reply reads `divert= disable=1`.
#[cfg(unix)]
#[tokio::test]
async fn a_worker_carries_the_divert_worker_variable_11536() {
    let tmp = tempfile::tempdir().unwrap();
    let fake = tmp.path().join("env-claude");
    // #9718, #10248: the shared writer installs the stand-in.
    trusty_common::exec_stub::write_executable(
        &fake,
        "#!/bin/sh\ncat >/dev/null\n\
         printf '{\"result\":\"divert=%s disable=%s\"}\\n' \
         \"$TRUSTY_MPM_DIVERT_WORKER\" \"$TRUSTY_MPM_DISABLE_HOOKS\"\n",
    )
    .expect("install the stand-in worker");
    let reply = spawn_worker_at(&fake, "m", "p", Duration::from_secs(10), None)
        .await
        .expect("the stand-in answers");
    // An operator's own export reaches the worker unchanged; tm adds none.
    let inherited = std::env::var(crate::commands::misc::DISABLE_HOOKS_ENV).unwrap_or_default();
    assert_eq!(reply.text, format!("divert=1 disable={inherited}"));
}

/// Every production source file under `dir` whose name holds `divert`.
fn divert_sources(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("read src dir") {
        let path = entry.expect("dir entry").path();
        if path.is_dir() {
            divert_sources(&path, out);
            continue;
        }
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if name.ends_with(".rs") && name.contains("divert") && !name.ends_with("tests.rs") {
            out.push(path);
        }
    }
}

/// Why (#13629 criterion 3): a read a divert worker makes through the reader
/// would be counted twice — once as `divert`, once as `summarizer` — and no
/// `TM_SAVINGS_COUNTED` env var exists to stop it. This guard fails the day a
/// divert path can reach the reader.
/// What: every production `*divert*.rs` under `src/` (at least the six of
/// today) must not name the reader binary or its savings writer; the worker
/// must not be the reader; and the worker runs `--restricted`, so its child
/// has no command-running tool to start the reader with.
#[test]
fn no_divert_path_can_reach_the_summarizer_reader() {
    const READER_NAMES: [&str; 4] = [
        "trusty-summarizer",
        "trusty_summarizer",
        "savings record",
        "record_once",
    ];
    let mut sources = Vec::new();
    divert_sources(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut sources,
    );
    assert!(
        sources.len() >= 6,
        "the scan must see every divert source, found {sources:?}"
    );
    for source in &sources {
        let text = std::fs::read_to_string(source).expect("read divert source");
        for name in READER_NAMES {
            assert!(
                !text.contains(name),
                "{} names `{name}`: a divert path can reach the summarizer reader (#13629)",
                source.display()
            );
        }
    }
    assert_ne!(WORKER_BINARY, "trusty-summarizer");
    assert!(
        worker_argv(DEFAULT_WORKER_MODEL)
            .iter()
            .any(|a| a == "--restricted"),
        "the divert worker must run without command-running tools"
    );
}
