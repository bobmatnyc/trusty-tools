//! Black-box CLI end-to-end test for #2060: the M1 cut-line "replay via
//! thin CLI" verb.
//!
//! Why: #2053-#2058 proved the daemon + JSON-RPC surface works over its own
//! wire (`tests/session_e2e.rs`, `tests/task_e2e.rs`), driven either
//! directly against `tcode serve` or via the small test-only `StdioSession`
//! helper. This ticket's own deliverable — the `tcode` BINARY's subcommands
//! — needs its OWN black-box proof: spawn the compiled `tcode` binary
//! (via `support::tcode_command`) exactly as a user's shell would, let it
//! do whatever it does internally (which, per #2060, is spawn its OWN
//! nested `tcode serve --stdio` child and speak JSON-RPC to it — this test
//! never touches that nested layer directly), and assert only on the
//! OUTER process's stdout/stderr/exit code. `TCODE_MOCK_LLM=echo` keeps
//! `run-task` deterministic and offline (env propagates from this outer
//! process to the CLI's own spawned nested daemon child, since it inherits
//! the environment by default). #3036, #3195: every spawn here goes through
//! `support::tcode_command`, so the child cannot reach the developer's live
//! trusty-search daemon and have it write index files into the fixture dir.
//! What: [`run_task_streams_live_events_and_reports_final_status`] is the
//! REQUIRED case — `tcode run-task python-engineer "<task>" --project <tmp>`
//! must print live tool events and a final `status=finished` line, exit 0.
//! `run_task_json_mode_prints_only_the_final_session` proves `--json`
//! suppresses the per-event lines and emits one parseable JSON document.
//! `run_task_mode_precedence_over_the_wire` (#2059) proves the three-tier
//! `HarnessMode` precedence — env var > `--mode` flag > `.claude/settings.json`
//! > default — end to end via the REAL CLI binary and its `--json` response.
//!
//! The `session`/`attach`/`cancel`/`transcript` cases moved to
//! `thin_clients_uds_10169` (#10169): those commands now dial the running
//! daemon's socket, so each case needs a daemon to dial.
//!
//! `workstream_list_on_fresh_project_reports_no_workstreams` through
//! `workstream_close_hides_from_default_list_but_include_closed_shows_it`
//! (#3296, DOC-48 §5.4) prove the `tcode workstream`/`tcode ws` family end
//! to end. UNLIKE sessions, workstreams are persisted to a flat file keyed
//! on `--project` (`crate::workstreams::path`), so these tests spawn the CLI
//! TWICE against the same `--project` and prove the SECOND invocation's
//! ephemeral daemon sees what the FIRST one persisted (create, then a
//! separate list; close, then a separate list). Each test pins `HOME` to
//! its own tempdir (`crate::workstreams::path::default_data_dir` resolves
//! `~/.trusty-code`) so the store file never touches the real developer's
//! home directory — the same sandboxing `support::home_with_user_level_agents`
//! already uses for agent resolution.
//!
//! `a_non_import_command_tightens_a_permissive_private_state_dir`,
//! `run_task_help_names_trusty_code_first_and_claude_as_fallback`, and
//! `paths_import_exits_nonzero_when_an_entry_is_refused` (#6999) close the
//! three gaps #5426's live verification found: the `0700` guarantee reached
//! only `tcode paths import`, `run-task --help` still described the
//! pre-#5426 `.claude`-only layout, and a refused import printed its refusal
//! while exiting 0.
//!
//! Test: this file IS the test; see `support` for the shared
//! `project_with_agents` fixture.

use crate::support;

use support::project_with_agents;

/// `tcode run-task <agent> "<task>" --project <tmp>` (`TCODE_MOCK_LLM=echo`)
/// must stream the PM's `delegate_to_agent` and the engineer's `bash` tool
/// events to stdout, then report `status=finished`, exiting 0.
#[test]
fn run_task_streams_live_events_and_reports_final_status() {
    let project = project_with_agents();
    let output = support::tcode_command()
        .args([
            "run-task",
            "pm",
            "say hi",
            "--project",
            &project.path().display().to_string(),
        ])
        .env("TCODE_MOCK_LLM", "echo")
        .output()
        .expect("spawn tcode run-task");

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "tcode run-task must exit 0, got {:?}\nstdout: {stdout}\nstderr: {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        stdout.contains("tool_started") && stdout.contains("delegate_to_agent"),
        "expected the PM's delegate_to_agent dispatch in stdout: {stdout}"
    );
    assert!(
        stdout.contains("tool_started") && stdout.contains("bash"),
        "expected the engineer's bash dispatch in stdout: {stdout}"
    );
    assert!(
        stdout.contains("tool_finished"),
        "expected at least one tool_finished line in stdout: {stdout}"
    );
    assert!(
        stdout.contains("status=finished"),
        "expected the final status line to report finished: {stdout}"
    );
}

/// `tcode run-task ... --json` must suppress the live per-event lines and
/// print exactly one parseable JSON document with `status: "finished"`.
#[test]
fn run_task_json_mode_prints_only_the_final_session() {
    let project = project_with_agents();
    let output = support::tcode_command()
        .args([
            "run-task",
            "pm",
            "say hi",
            "--project",
            &project.path().display().to_string(),
            "--json",
        ])
        .env("TCODE_MOCK_LLM", "echo")
        .output()
        .expect("spawn tcode run-task --json");

    assert!(
        output.status.success(),
        "tcode run-task --json must exit 0, got {:?}",
        output.status.code()
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        !stdout.contains("tool_started"),
        "--json must suppress live event lines: {stdout}"
    );
    let parsed: serde_json::Value = serde_json::from_str(stdout.trim())
        .unwrap_or_else(|e| panic!("stdout must be valid JSON: {e}: {stdout}"));
    assert_eq!(parsed["status"], "finished");
}

/// #8155: the daemon path's `--json` document carries the run's `turns`,
/// `usage`, `cost_usd` and `transcript`, as the `--legacy-in-process` report
/// does.
///
/// Why: the thin client printed only the `session.status` snapshot, so a
/// caller had no per-run cost unless it fell back to the legacy path, and the
/// ephemeral daemon took the run record with it on exit.
/// What: a `TCODE_MOCK_LLM=echo` run; asserts a non-empty `transcript` whose
/// length equals `turns`, a `usage` object with non-zero prompt tokens, and a
/// `cost_usd` key. FAILS at c69c8e01be: none of the four keys is present.
/// Test: this test.
#[test]
fn run_task_json_carries_turns_usage_cost_and_transcript() {
    let project = project_with_agents();
    let output = support::tcode_command()
        .args([
            "run-task",
            "pm",
            "say hi",
            "--project",
            &project.path().display().to_string(),
            "--json",
        ])
        .env("TCODE_MOCK_LLM", "echo")
        .output()
        .expect("spawn tcode run-task --json");

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "tcode run-task --json must exit 0, got {:?}\nstderr: {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
    let parsed: serde_json::Value = serde_json::from_str(stdout.trim())
        .unwrap_or_else(|e| panic!("stdout must be valid JSON: {e}: {stdout}"));
    let transcript = parsed["transcript"]
        .as_array()
        .unwrap_or_else(|| panic!("--json must carry a transcript array: {stdout}"));
    assert!(!transcript.is_empty(), "the run took turns: {stdout}");
    assert_eq!(
        parsed["turns"].as_u64(),
        Some(transcript.len() as u64),
        "`turns` counts the transcript: {stdout}"
    );
    assert!(
        parsed["usage"]["prompt_tokens"].as_u64().unwrap_or(0) > 0,
        "--json must carry the run's usage: {stdout}"
    );
    assert!(
        parsed.get("cost_usd").is_some(),
        "--json must carry a cost_usd key (null only when unpriced): {stdout}"
    );
}

/// Why (#12518): a typo in a Stage 1 override must fail the run, not run it
/// on the defaults and let it be counted.
/// What: `run-task` with an unreadable `TCODE_CACHE_PLACEMENT`, then an
/// unreadable `TCODE_CONTEXT_WINDOW`, exits 3 and names the variable
/// and the value on stderr. Before the fix both ran to exit 0.
/// Test: this test.
#[test]
fn run_task_fails_on_an_unreadable_override() {
    let project = project_with_agents();
    for (var, value) in [
        ("TCODE_CACHE_PLACEMENT", "system,"),
        ("TCODE_CONTEXT_WINDOW", "1_000_000"),
    ] {
        let output = support::tcode_command()
            .args(["run-task", "pm", "say hi", "--project"])
            .arg(project.path())
            .arg("--json")
            .env("TCODE_MOCK_LLM", "echo")
            .env(var, value)
            .output()
            .expect("spawn tcode run-task");
        let stderr = String::from_utf8_lossy(&output.stderr);
        // #14288: a run refused before it starts keeps status 3.
        assert_eq!(
            output.status.code(),
            Some(3),
            "{var}={value:?} must fail the run; stdout: {}",
            String::from_utf8_lossy(&output.stdout)
        );
        assert!(
            stderr.contains(var) && stderr.contains(value),
            "stderr must name {var} and {value:?}: {stderr}"
        );
    }
}

/// Why (#14288): a run cut off by the loss of its `serve --stdio` child
/// exited 3, like a run that ended in error, so nothing resumed it.
/// What: the engineer's `bash` call finds a stand-in `sh` first on `PATH`.
/// That `sh` is a direct child of the serve process. It waits on a FIFO until
/// this test has seen the call in the live events, so the run is certainly
/// followed, then records and SIGKILLs its parent. The outer process must
/// survive and exit 7, which no other outcome uses.
/// Test: this test.
#[cfg(unix)]
#[test]
fn run_task_exits_7_when_its_serve_child_dies_mid_run() {
    use std::io::{BufRead, Write};

    let project = project_with_agents();
    let stub = tempfile::tempdir().expect("stub tempdir");
    let (gate, killed) = (stub.path().join("gate"), stub.path().join("killed"));
    let made = std::process::Command::new("mkfifo")
        .arg(&gate)
        .status()
        .expect("run mkfifo");
    assert!(made.success(), "mkfifo");
    // Read and write, so neither this open nor the write below can block.
    let mut gate_tx = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&gate)
        .expect("open the gate");
    let script = format!(
        "#!/bin/sh\nread -r go < '{}'\necho \"$PPID\" > '{}'\nkill -9 \"$PPID\"\n",
        gate.display(),
        killed.display()
    );
    trusty_common::exec_stub::write_executable(&stub.path().join("sh"), script).expect("write sh");
    let inherited = std::env::var_os("PATH").expect("PATH");
    let path = std::env::join_paths(
        std::iter::once(stub.path().to_path_buf()).chain(std::env::split_paths(&inherited)),
    )
    .expect("join PATH");

    let stderr_path = stub.path().join("stderr");
    let mut tcode = support::tcode_command();
    let mut child = tcode
        .args(["run-task", "pm", "say hi", "--project"])
        .arg(project.path())
        .env("TCODE_MOCK_LLM", "echo")
        .env("PATH", path)
        .stdout(std::process::Stdio::piped())
        .stderr(std::fs::File::create(&stderr_path).expect("create the stderr file"))
        .spawn()
        .expect("spawn tcode run-task");

    let stdout = child.stdout.take().expect("piped stdout");
    let mut seen = Vec::new();
    let mut released = false;
    for line in std::io::BufReader::new(stdout).lines() {
        let line = line.expect("read stdout");
        if !released && line.contains("tool_started") && line.contains("] bash") {
            gate_tx.write_all(b"go\n").expect("release the stand-in sh");
            released = true;
        }
        seen.push(line);
    }
    let status = child.wait().expect("wait for tcode run-task");
    let stderr = std::fs::read_to_string(&stderr_path).expect("read stderr");

    assert!(
        released && killed.exists(),
        "the serve child must die during the bash call; stdout: {seen:?}\nstderr: {stderr}"
    );
    assert_eq!(
        status.code(),
        Some(7),
        "a lost serve child must have its own exit status; stdout: {seen:?}\nstderr: {stderr}"
    );
    assert!(
        stderr.contains("lost the `tcode serve --stdio` child"),
        "stderr must say why the run stopped: {stderr}"
    );
}

/// Why (#12518): a Stage 1 result must say which overrides it ran under.
/// What: `run-task --json` under a forced placement and the 1M window
/// carries `request_overrides` with both, the default beta flag and an
/// empty dropped-marker list (the mock model is not a Bedrock route).
/// Test: this test.
#[test]
fn run_task_json_reports_the_effective_overrides() {
    let project = project_with_agents();
    let output = support::tcode_command()
        .args(["run-task", "pm", "say hi", "--project"])
        .arg(project.path())
        .arg("--json")
        .env("TCODE_MOCK_LLM", "echo")
        .env("TCODE_CACHE_PLACEMENT", "tools+system")
        .env("TCODE_CONTEXT_WINDOW", "1m")
        .output()
        .expect("spawn tcode run-task --json");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let parsed: serde_json::Value = serde_json::from_str(stdout.trim())
        .unwrap_or_else(|e| panic!("stdout must be valid JSON: {e}: {stdout}"));
    assert_eq!(
        parsed["request_overrides"],
        serde_json::json!({
            "cache_placement": "system,tools",
            "context_window_1m": true,
            "bedrock_1m_beta": "context-1m-2025-08-07",
            "forced_markers_dropped": [],
        }),
        "{stdout}"
    );
}

/// Run `tcode run-task ... --json`, optionally with `--mode`, a
/// `.claude/settings.json`, and/or `TRUSTY_CODE_MODE`, returning the
/// resolved `mode` string from the parsed JSON response.
fn run_task_resolved_mode(
    project: &std::path::Path,
    cli_mode: Option<&str>,
    env_mode: Option<&str>,
) -> String {
    let mut args = vec![
        "run-task".to_string(),
        "pm".to_string(),
        "say hi".to_string(),
        "--project".to_string(),
        project.display().to_string(),
        "--json".to_string(),
    ];
    if let Some(m) = cli_mode {
        args.push("--mode".to_string());
        args.push(m.to_string());
    }

    let mut cmd = support::tcode_command();
    cmd.args(&args).env("TCODE_MOCK_LLM", "echo");
    if let Some(m) = env_mode {
        cmd.env("TRUSTY_CODE_MODE", m);
    } else {
        cmd.env_remove("TRUSTY_CODE_MODE");
    }
    let output = cmd.output().expect("spawn tcode run-task");
    assert!(
        output.status.success(),
        "tcode run-task must exit 0: {:?}\nstderr: {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let parsed: serde_json::Value = serde_json::from_str(stdout.trim())
        .unwrap_or_else(|e| panic!("stdout must be valid JSON: {e}: {stdout}"));
    parsed["mode"]
        .as_str()
        .unwrap_or_else(|| panic!("response must carry a mode string: {parsed}"))
        .to_string()
}

/// #2059's three-tier `HarnessMode` precedence, proven over the REAL wire
/// via the `tcode` CLI (not just `crate::mode::resolve_mode`'s own offline
/// unit tests, and not just `task::protocol::tests`' direct-handler-call
/// integration test): `TRUSTY_CODE_MODE` env var > `task.run`'s `mode` param
/// (here, the CLI's `--mode` flag) > `.claude/settings.json`'s
/// `code_harness.mode` > default `daily-driver`.
#[test]
fn run_task_mode_precedence_over_the_wire() {
    // 1. Nothing set anywhere -> default.
    let project = project_with_agents();
    assert_eq!(
        run_task_resolved_mode(project.path(), None, None),
        "daily-driver"
    );

    // 2. `.claude/settings.json` alone sets parity.
    std::fs::write(
        project.path().join(".claude").join("settings.json"),
        r#"{"code_harness": {"mode": "parity"}}"#,
    )
    .expect("write settings.json");
    assert_eq!(run_task_resolved_mode(project.path(), None, None), "parity");

    // 3. The CLI's `--mode` flag (task.run's `mode` param) overrides
    //    settings.json.
    assert_eq!(
        run_task_resolved_mode(project.path(), Some("daily-driver"), None),
        "daily-driver"
    );

    // 4. `TRUSTY_CODE_MODE` overrides EVERYTHING, including `--mode`.
    assert_eq!(
        run_task_resolved_mode(project.path(), Some("daily-driver"), Some("parity")),
        "parity"
    );
}

/// `tcode --version` must print the semver AND the git provenance (#2823).
///
/// Why: This is #2823's headline acceptance criterion, and the unit tests can
/// only assert on constants — they cannot prove the constants are actually
/// WIRED into clap's `--version`. Before this ticket the binary printed a bare
/// `tcode 0.2.0`, which is exactly what a `version` (no `= …`) clap attribute
/// still produces, so a regression here would be invisible to
/// `build_info`'s tests. Only spawning the real binary catches it.
/// What: Spawn the compiled binary with `--version`; assert exit 0 and that
/// stdout carries the semver plus a parenthesised `(<commit> <date>)` stamp
/// matching the compiled-in constants.
#[test]
fn version_flag_reports_build_provenance() {
    let output = support::tcode_command()
        .arg("--version")
        .output()
        .expect("spawn tcode --version");

    assert!(output.status.success(), "--version must exit 0");
    let stdout = String::from_utf8_lossy(&output.stdout);

    assert!(
        stdout.contains(env!("CARGO_PKG_VERSION")),
        "expected the semver in --version output: {stdout}"
    );
    assert!(
        stdout.contains(&format!(
            "({} {})",
            trusty_code::build_info::GIT_HASH,
            trusty_code::build_info::COMMIT_DATE
        )),
        "expected a `(<commit> <date>)` provenance stamp: {stdout}"
    );
    // Guards the pre-#2823 regression shape: a bare `tcode <semver>` line.
    assert!(
        stdout.trim() != format!("tcode {}", env!("CARGO_PKG_VERSION")),
        "--version regressed to a bare semver with no provenance: {stdout}"
    );
}

/// `tcode workstream create --name <NAME> --project <project_arg>`, run
/// against `home`, returning the newly-minted id parsed out of its
/// `created workstream <id>` confirmation line.
///
/// Why: every workstream e2e test below needs at least one persisted
/// workstream to act on; factored out so each test's setup is one line
/// instead of a repeated Command/parse block.
fn create_workstream(home: &std::path::Path, project_arg: &str, name: &str) -> String {
    let output = support::tcode_command()
        .args([
            "workstream",
            "create",
            "--name",
            name,
            "--project",
            project_arg,
        ])
        .env("HOME", home)
        .output()
        .expect("spawn tcode workstream create");
    assert!(
        output.status.success(),
        "workstream create must exit 0: {output:?}"
    );
    String::from_utf8_lossy(&output.stdout)
        .trim()
        .strip_prefix("created workstream ")
        .expect("expected the `created workstream <id>` confirmation shape")
        .to_string()
}

/// `tcode workstream list` on a project with no prior workstreams must
/// report none and exit 0 (DOC-48 AC-5.1).
#[test]
fn workstream_list_on_fresh_project_reports_no_workstreams() {
    let home = tempfile::tempdir().expect("home tempdir");
    let project = tempfile::tempdir().expect("project tempdir");
    let output = support::tcode_command()
        .args([
            "workstream",
            "list",
            "--project",
            &project.path().display().to_string(),
        ])
        .env("HOME", home.path())
        .output()
        .expect("spawn tcode workstream list");

    assert!(output.status.success(), "must exit 0: {output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("no workstreams"),
        "expected an empty-list message: {stdout}"
    );
}

/// `tcode workstream create` persists to a flat file keyed on `--project`
/// (DOC-48 §3.1) — a SEPARATE `tcode ws list` invocation against the SAME
/// project must see what a prior, already-exited invocation created. This
/// also proves the `ws` alias (DOC-48 AC-5.3).
#[test]
fn workstream_create_persists_and_ws_alias_lists_it() {
    let home = tempfile::tempdir().expect("home tempdir");
    let project = tempfile::tempdir().expect("project tempdir");
    let project_arg = project.path().display().to_string();

    create_workstream(home.path(), &project_arg, "Token rotation hardening");

    let list_output = support::tcode_command()
        .args(["ws", "list", "--project", &project_arg])
        .env("HOME", home.path())
        .output()
        .expect("spawn tcode ws list");
    assert!(
        list_output.status.success(),
        "ws list must exit 0: {list_output:?}"
    );
    let list_stdout = String::from_utf8_lossy(&list_output.stdout);
    assert!(
        list_stdout.contains("Token rotation hardening"),
        "a SEPARATE invocation against the same --project must see the persisted workstream: {list_stdout}"
    );
    assert!(
        list_stdout.contains("idle"),
        "a freshly-created workstream must show idle: {list_stdout}"
    );
}

/// `tcode workstream get <unknown-uuid>` must surface `not_found` cleanly
/// and exit nonzero.
#[test]
fn workstream_get_unknown_id_errors_cleanly() {
    let home = tempfile::tempdir().expect("home tempdir");
    let project = tempfile::tempdir().expect("project tempdir");
    let output = support::tcode_command()
        .args([
            "workstream",
            "get",
            "00000000-0000-0000-0000-000000000000",
            "--project",
            &project.path().display().to_string(),
        ])
        .env("HOME", home.path())
        .output()
        .expect("spawn tcode workstream get");

    assert!(!output.status.success(), "must exit nonzero on not_found");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("not found") || stderr.contains("-32002"),
        "expected a clear not_found error on stderr: {stderr}"
    );
}

/// `tcode workstream activate` without `--force` while a DIFFERENT
/// workstream is active must name the active workstream and suggest
/// `--force`, exiting nonzero (DOC-48 §5.2/§6.1's `ActiveConflict`
/// scenario, the ONE piece of business logic this CLI ticket's scope
/// explicitly calls out).
#[test]
fn workstream_activate_conflict_names_active_and_suggests_force() {
    let home = tempfile::tempdir().expect("home tempdir");
    let project = tempfile::tempdir().expect("project tempdir");
    let project_arg = project.path().display().to_string();

    let id_a = create_workstream(home.path(), &project_arg, "A");
    let id_b = create_workstream(home.path(), &project_arg, "B");

    let activate_a = support::tcode_command()
        .args(["workstream", "activate", &id_a, "--project", &project_arg])
        .env("HOME", home.path())
        .output()
        .expect("spawn tcode workstream activate a");
    assert!(
        activate_a.status.success(),
        "activating a with no prior active must succeed: {activate_a:?}"
    );

    let activate_b = support::tcode_command()
        .args(["workstream", "activate", &id_b, "--project", &project_arg])
        .env("HOME", home.path())
        .output()
        .expect("spawn tcode workstream activate b");
    assert!(
        !activate_b.status.success(),
        "activating b without --force while a is active must fail"
    );
    let stderr = String::from_utf8_lossy(&activate_b.stderr);
    assert!(
        stderr.contains(&id_a),
        "must name the currently-active workstream: {stderr}"
    );
    assert!(stderr.contains("--force"), "must suggest --force: {stderr}");
}

/// `tcode workstream deactivate` with no active workstream is a documented
/// no-op (DOC-48 §4.3) — must print a clear message and exit 0, never an
/// error.
#[test]
fn workstream_deactivate_with_none_active_is_a_clean_noop() {
    let home = tempfile::tempdir().expect("home tempdir");
    let project = tempfile::tempdir().expect("project tempdir");
    let output = support::tcode_command()
        .args([
            "workstream",
            "deactivate",
            "--project",
            &project.path().display().to_string(),
        ])
        .env("HOME", home.path())
        .output()
        .expect("spawn tcode workstream deactivate");

    assert!(output.status.success(), "must exit 0: {output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("no workstream is active"),
        "expected a clear no-op message: {stdout}"
    );
}

/// `tcode workstream close` then `tcode workstream list` (default) must hide
/// the closed workstream; `--include-closed` must still show it (DOC-48
/// §4.4).
#[test]
fn workstream_close_hides_from_default_list_but_include_closed_shows_it() {
    let home = tempfile::tempdir().expect("home tempdir");
    let project = tempfile::tempdir().expect("project tempdir");
    let project_arg = project.path().display().to_string();

    let id = create_workstream(home.path(), &project_arg, "Old spike");

    let close_output = support::tcode_command()
        .args(["workstream", "close", &id, "--project", &project_arg])
        .env("HOME", home.path())
        .output()
        .expect("spawn tcode workstream close");
    assert!(
        close_output.status.success(),
        "close must exit 0: {close_output:?}"
    );

    let default_list = support::tcode_command()
        .args(["workstream", "list", "--project", &project_arg])
        .env("HOME", home.path())
        .output()
        .expect("spawn tcode workstream list");
    let default_stdout = String::from_utf8_lossy(&default_list.stdout);
    assert!(
        !default_stdout.contains("Old spike"),
        "closed workstream must be hidden from the default list: {default_stdout}"
    );

    let include_closed_list = support::tcode_command()
        .args([
            "workstream",
            "list",
            "--include-closed",
            "--project",
            &project_arg,
        ])
        .env("HOME", home.path())
        .output()
        .expect("spawn tcode workstream list --include-closed");
    let include_closed_stdout = String::from_utf8_lossy(&include_closed_list.stdout);
    assert!(
        include_closed_stdout.contains("Old spike") && include_closed_stdout.contains("closed"),
        "include-closed list must show the closed workstream: {include_closed_stdout}"
    );
}

/// `tcode --help` must list the `tui` subcommand (DOC-50 AC-2.4: "the
/// command exists"). This is the cheapest possible regression guard on the
/// integration point #4424 added — the whole TUI stack was already merged
/// and only this CLI surface was missing.
#[test]
fn tui_subcommand_is_listed_in_help() {
    let output = support::tcode_command()
        .arg("--help")
        .output()
        .expect("spawn tcode --help");

    assert!(output.status.success(), "--help must exit 0: {output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("tui"),
        "`tcode --help` must list the tui subcommand: {stdout}"
    );
}

/// `tcode tui --help` must document `--projectless` (#8205).
///
/// Why: the flag is the ONLY way back to the pre-#8205 unbound session, so an
/// operator who wants one has to be able to find it without reading the
/// source. Asserting the help text (not just that the flag parses) is what
/// makes that discoverability a contract.
/// What: runs the real binary's `tui --help` and looks for the flag and the
/// homing note on `--project`.
/// Test: this test.
#[test]
fn tui_help_documents_the_projectless_opt_out() {
    let output = support::tcode_command()
        .args(["tui", "--help"])
        .output()
        .expect("spawn tcode tui --help");

    assert!(output.status.success(), "--help must exit 0: {output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("--projectless"),
        "`tcode tui --help` must list the opt-out: {stdout}"
    );
}

/// `tcode tui` auto-spawns a daemon when none is running (#4512, reversing
/// DOC-50 §4.1's deferral) — it must NEVER exit telling the operator to go
/// start one by hand — and that daemon must OUTLIVE the TUI, because it owns
/// PM lifecycle and agent dispatch (owner directive, 2026-08-01).
///
/// `TRUSTY_DATA_DIR_OVERRIDE` isolates the daemon's socket (and the spawned
/// daemon's log) into a temp directory, so this stays a genuine "no daemon
/// known" case on a developer machine that has one running. Evidence of the
/// spawn is the daemon log file the auto-spawn path opens for the child. The
/// launch itself still fails afterwards, because a test harness has no TTY for
/// the alternate screen — that is expected and unrelated, and it is precisely
/// the "the TUI exited" moment a teardown would have fired at.
///
/// Survival is read off the socket (#6637): the isolated socket is bound only
/// by OUR child, so a `health` answer there after the TUI exited is the exact
/// "our daemon came up and outlived it" signal. This test kills the daemon it
/// caused to start; nothing else will. `daemon_no_tcp_6637` checks the same
/// daemon holds no TCP listener.
///
/// `--projectless` is passed explicitly since #8205: a bare `tcode tui` now
/// homes on the repository enclosing its launch directory, which here is the
/// trusty-tools checkout the test binary runs from. This test is about the
/// SPAWN, so it asks for the unbound session it always meant, and in doing so
/// exercises the new flag through the real binary.
#[tokio::test]
async fn tui_auto_spawns_a_daemon_that_outlives_it() {
    let data_dir = tempfile::tempdir().expect("data dir tempdir");
    let output = support::tcode_command()
        .arg("tui")
        .arg("--projectless")
        .env("TRUSTY_DATA_DIR_OVERRIDE", data_dir.path())
        .stdin(std::process::Stdio::null())
        .output()
        .expect("spawn tcode tui");

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        data_dir
            .path()
            .join("trusty-code/tui-spawned-daemon.log")
            .exists(),
        "must have started a daemon of its own: {stderr}"
    );
    assert!(
        !stderr.contains("no tcode daemon found"),
        "must never bail with the old start-one-yourself message: {stderr}"
    );

    // #6637: the daemon answers on its socket only — there is no address file,
    // credential file or TCP port left to probe.
    let socket = data_dir.path().join("trusty-code/trusty-code.sock");
    let health = trusty_code::tui_client::uds_rpc::UdsRpcClient::new(&socket)
        .call("health", serde_json::json!({}))
        .await
        .expect("the spawned daemon must still answer on its socket after the TUI exited");
    let pid = health["pid"].as_u64().expect("health must report a pid") as libc::pid_t;
    // Stop the daemon before any assertion can strand it.
    // SAFETY: `pid` was just reported by a live daemon this test caused to
    // start; `kill` has no memory-safety effects.
    unsafe {
        libc::kill(pid, libc::SIGTERM);
    }
    assert_eq!(health["status"], "ok");
    assert_eq!(
        health["binding"]["state"], "projectless",
        "a --projectless TUI must have spawned a projectless daemon: {health}"
    );
    // #8164: the daemon publishes its own build sha, which is what the TUI
    // splash compares against its own to spot a stale daemon.
    assert_eq!(
        health["build"],
        trusty_code::build_info::GIT_HASH,
        "health must report the daemon's build sha: {health}"
    );
}

/// A second project runs beside the first (#4600): `tcode tui --project B`
/// while project A's daemon holds the shared socket must neither attach to A's
/// daemon (#4512) nor refuse — it starts B's own daemon on B's own socket, and
/// A's daemon keeps running.
///
/// Driven end-to-end against the REAL binary on both sides — a genuine
/// `tcode serve --project A` daemon and a real `tcode tui --project B` — with
/// ONE shared data directory, because that is what makes both processes
/// resolve the same shared socket. The TUI itself still fails afterwards for
/// want of a TTY (see `tui_auto_spawns_a_daemon_that_outlives_it`); its daemon
/// is found on B's own socket, asked for its binding and pid, and stopped by
/// this test, which caused it to start.
#[tokio::test]
async fn tui_starts_its_own_daemon_beside_another_projects() {
    use std::io::BufRead;

    let their_project = tempfile::tempdir().expect("their project");
    let our_project = tempfile::tempdir().expect("our project");
    let shared_data = tempfile::tempdir().expect("shared data dir");

    // #9139: bound so its isolation tree outlives the spawned daemon.
    let mut daemon_cmd = support::tcode_command();
    let mut daemon = daemon_cmd
        .args(["serve", "--project"])
        .arg(their_project.path())
        .env("TRUSTY_DATA_DIR_OVERRIDE", shared_data.path())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn tcode serve");

    // The socket is bound FIRST and announced on stderr before anything else
    // (#6637), so this line is the daemon's readiness signal.
    let mut reader = std::io::BufReader::new(daemon.stderr.take().expect("daemon stderr"));
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).expect("read daemon stderr") == 0 {
            panic!("daemon exited before reporting its socket");
        }
        if line.contains("tcode serve: listening on") {
            break;
        }
    }

    let output = support::tcode_command()
        .arg("tui")
        .arg("--project")
        .arg(our_project.path())
        .env("TRUSTY_DATA_DIR_OVERRIDE", shared_data.path())
        .stdin(std::process::Stdio::null())
        .output()
        .expect("spawn tcode tui");
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();

    let ours = our_project
        .path()
        .canonicalize()
        .expect("canonicalize ours");
    let shared = shared_data.path().join("trusty-code/trusty-code.sock");
    let own = trusty_code::serve::uds::project_socket_path(&shared, Some(&ours));
    let health = trusty_code::tui_client::uds_rpc::UdsRpcClient::new(&own)
        .call("health", serde_json::json!({}))
        .await;
    // Stop B's daemon before any assertion can strand it.
    if let Some(pid) = health.as_ref().ok().and_then(|h| h["pid"].as_u64()) {
        // SAFETY: `pid` was just reported by the daemon this test caused to
        // start; `kill` has no memory-safety effects.
        unsafe {
            libc::kill(pid as libc::pid_t, libc::SIGTERM);
        }
    }
    let first_still_running = matches!(daemon.try_wait(), Ok(None));
    daemon.kill().expect("stop the test daemon");
    daemon.wait().expect("reap the test daemon");

    assert!(
        !stderr.contains("serves a different project"),
        "a second project must not be refused: {stderr}"
    );
    let health = health.unwrap_or_else(|e| {
        let log = std::fs::read_to_string(
            shared_data
                .path()
                .join("trusty-code/tui-spawned-daemon.log"),
        )
        .unwrap_or_default();
        panic!("no daemon of B's own on {own:?}: {e:?}\nstderr: {stderr}\nlog: {log}")
    });
    assert_eq!(
        health["binding"]["root"],
        ours.display().to_string(),
        "B's own socket must serve B: {health}"
    );
    assert!(
        first_still_running,
        "starting B's daemon must leave A's daemon running"
    );
}

// -- #5426: trusty-code's own configuration layout --------------------------

/// A project whose agents live ONLY under `.trusty-code/agents/`, with no
/// `.claude/` directory at all.
///
/// Why: the #5426 acceptance criterion "a clean project can install and run
/// without a `.claude/` directory" needs a fixture that genuinely has none —
/// `support::project_with_agents` writes `.claude/agents/` and so cannot prove
/// it.
/// What: the same two agent configs, written under `.trusty-code/agents/`. The
/// PM is named `native-pm`, a name the EMBEDDED roster does not carry, so the
/// run can only succeed by reading the project's own directory — a `pm.md` here
/// would be satisfied by the embedded fallback and prove nothing.
/// Test: used by `run_task_works_on_a_project_with_no_claude_dir`.
fn project_with_native_agents() -> tempfile::TempDir {
    let tmp = tempfile::tempdir().expect("project tempdir");
    let agents = tmp.path().join(".trusty-code").join("agents");
    std::fs::create_dir_all(&agents).expect("mkdir agents");
    std::fs::write(
        agents.join("native-pm.md"),
        "---\nname: native-pm\nmodel: openai/gpt-4o-mini\n---\n\nYou are the PM. Delegate work to python-engineer.\n",
    )
    .expect("write native-pm.md");
    std::fs::write(
        agents.join("python-engineer.md"),
        "---\nname: python-engineer\nmodel: deepseek/deepseek-chat\n---\n\nYou are a Python engineer.\n",
    )
    .expect("write python-engineer.md");
    tmp
}

/// The whole harness runs against a project that has no `.claude/` directory.
///
/// Why: this is #5426's headline acceptance criterion, and it is the one test
/// that fails on `origin/main` for the WHOLE change rather than for one
/// resolver — there, `locate_agents_dir` defaulted to `.claude/agents`, so a
/// `.trusty-code`-only project never reached its own configuration and the run
/// died with `unknown agent 'native-pm'`.
/// What: drives the real `tcode` binary with `TCODE_MOCK_LLM=echo` against a
/// project whose agents live only under `.trusty-code/agents/`, and asserts the
/// run finishes.
/// Test: this function IS the test.
#[test]
fn run_task_works_on_a_project_with_no_claude_dir() {
    let project = project_with_native_agents();
    assert!(!project.path().join(".claude").exists());

    let output = support::tcode_command()
        .args([
            "run-task",
            "native-pm",
            "say hi",
            "--project",
            &project.path().display().to_string(),
            "--json",
        ])
        .env("TCODE_MOCK_LLM", "echo")
        .output()
        .expect("spawn tcode run-task");

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "a .trusty-code-only project must run: {:?}\nstdout: {stdout}\nstderr: {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
    let parsed: serde_json::Value = serde_json::from_str(stdout.trim())
        .unwrap_or_else(|e| panic!("stdout must be valid JSON: {e}: {stdout}"));
    assert_eq!(parsed["status"], "finished");
}

/// `tcode paths show --json` names the winning source for each entry.
///
/// Why: the diagnostic is the operator's only way to see which configuration
/// root won without reading the source.
/// What: stages `.trusty-code/agents` and `.claude/skills` and asserts the
/// reported sources differ accordingly, and that the write root is always
/// `.trusty-code`.
/// Test: this function IS the test.
#[test]
fn paths_show_reports_the_winning_source() {
    let project = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir_all(project.path().join(".trusty-code").join("agents")).expect("mkdir");
    std::fs::create_dir_all(project.path().join(".claude").join("skills")).expect("mkdir");

    let output = support::tcode_command()
        .args([
            "paths",
            "show",
            "--project",
            &project.path().display().to_string(),
            "--json",
        ])
        .output()
        .expect("spawn tcode paths show");

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "tcode paths show must exit 0: {stdout}{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let parsed: serde_json::Value = serde_json::from_str(stdout.trim())
        .unwrap_or_else(|e| panic!("stdout must be valid JSON: {e}: {stdout}"));
    assert_eq!(parsed["entries"]["agents"]["source"], "trusty-code");
    assert_eq!(parsed["entries"]["skills"]["source"], "claude");
    assert_eq!(parsed["entries"]["plugins"]["source"], "default");
    assert!(
        parsed["write_root"]
            .as_str()
            .expect("write_root")
            .ends_with(".trusty-code"),
        "the write root must always be .trusty-code: {parsed}"
    );
}

/// `tcode paths import --dry-run` prints the plan and writes nothing.
///
/// Why: a dry run that touched the tree would defeat its own purpose, and the
/// plan it prints has to match what the real run would do.
/// What: stages `.claude/agents/pm.md`, runs the dry run, and asserts the plan
/// names the target while no `.trusty-code/` directory appears.
/// Test: this function IS the test.
#[test]
fn paths_import_dry_run_writes_nothing() {
    let project = tempfile::tempdir().expect("tempdir");
    let agents = project.path().join(".claude").join("agents");
    std::fs::create_dir_all(&agents).expect("mkdir");
    std::fs::write(agents.join("pm.md"), "---\nname: pm\n---\n").expect("write");

    let output = support::tcode_command()
        .args([
            "paths",
            "import",
            "--project",
            &project.path().display().to_string(),
            "--dry-run",
        ])
        .output()
        .expect("spawn tcode paths import --dry-run");

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "must exit 0: {stdout}");
    assert!(
        stdout.contains("copy") && stdout.contains("agents/pm.md"),
        "the plan must name the target: {stdout}"
    );
    assert!(
        stdout.contains("--dry-run"),
        "the run must say it wrote nothing: {stdout}"
    );
    assert!(
        !project.path().join(".trusty-code").exists(),
        "a dry run must not create .trusty-code/"
    );
}

/// A tcode command that is NOT `paths import` tightens a permissive
/// `~/.trusty-code` (#6999).
///
/// Why: the README promised an existing permissive private-state directory is
/// tightened "on the next run", but `ensure_private_state_dir` was reachable
/// only from `tcode paths import`. A `workstream list` — which resolves the
/// same root to find its store — left a pre-existing `0755` directory `0755`.
/// What: stages `$HOME/.trusty-code` at `0755`, runs `tcode workstream list`
/// with `HOME` pinned there, and asserts every group and other bit is clear
/// afterwards. `workstream list` is chosen because it reaches the root through
/// `workstreams::path::default_data_dir`, the resolver every private-state
/// writer shares — proving the guarantee at the shared entry point rather than
/// at one subcommand.
/// Test: this function IS the test.
#[cfg(unix)]
#[test]
fn a_non_import_command_tightens_a_permissive_private_state_dir() {
    use std::os::unix::fs::PermissionsExt;

    let home = tempfile::tempdir().expect("home tempdir");
    let project = tempfile::tempdir().expect("project tempdir");
    let state = home.path().join(".trusty-code");
    std::fs::create_dir_all(&state).expect("mkdir private state");
    std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o755))
        .expect("stage a permissive private state dir");

    let output = support::tcode_command()
        .args([
            "workstream",
            "list",
            "--project",
            &project.path().display().to_string(),
        ])
        .env("HOME", home.path())
        .output()
        .expect("spawn tcode workstream list");
    assert!(
        output.status.success(),
        "workstream list must exit 0: {output:?}"
    );

    let mode = std::fs::metadata(&state)
        .expect("stat private state")
        .permissions()
        .mode();
    assert_eq!(
        mode & 0o077,
        0,
        "a non-import run must tighten ~/.trusty-code to owner-only, saw {:o}",
        mode & 0o777
    );
}

/// `tcode run-task --help` describes the `.trusty-code` layout, not the
/// pre-#5426 `.claude`-only one (#6999).
///
/// Why: the help still told operators the project root "must contain a
/// `.claude/` directory" and that agents live in `.claude/agents/<name>.md`,
/// both false since #5426 — a `.trusty-code`-only project runs.
/// What: asserts the help names `.trusty-code` for both the agent argument and
/// the project argument, keeps `.claude` only as a fallback, and no longer
/// carries the "must contain" sentence.
/// Test: this function IS the test.
#[test]
fn run_task_help_names_trusty_code_first_and_claude_as_fallback() {
    let output = support::tcode_command()
        .args(["run-task", "--help"])
        .output()
        .expect("spawn tcode run-task --help");
    assert!(output.status.success(), "--help must exit 0: {output:?}");
    let help = String::from_utf8_lossy(&output.stdout);

    assert!(
        help.contains(".trusty-code/agents/<name>.md"),
        "the agent argument must name the native agents directory: {help}"
    );
    assert!(
        help.contains(".trusty-code/"),
        "the project argument must name the native config root: {help}"
    );
    assert!(
        help.contains(".claude/"),
        "the fallback root must still be documented: {help}"
    );
    assert!(
        !help.contains("must contain a `.claude/` directory"),
        "the pre-#5426 requirement must be gone: {help}"
    );
    assert!(
        !help.contains("declared in `.claude/agents/"),
        "the pre-#5426 agent location must be gone: {help}"
    );
}

/// `tcode paths import` exits nonzero when the plan refuses an entry (#6999).
///
/// Why: a symlink escape was printed as `skip ...` and the process still exited
/// 0, so a caller scripting the migration could not tell a clean import from
/// one that silently left a credential-bearing symlink behind.
/// What: stages `.claude/agents/leak.md` as a symlink to a file outside the
/// project, runs the real import (not `--dry-run`) with `HOME` pinned, and
/// asserts the refusal is both printed AND reported as exit code
/// `cli::paths::IMPORT_REFUSED_EXIT_CODE`. Then asserts `--dry-run` on the same
/// tree reports the same code, since the preview and the run must not disagree.
/// Test: this function IS the test.
#[cfg(unix)]
#[test]
fn paths_import_exits_nonzero_when_an_entry_is_refused() {
    let home = tempfile::tempdir().expect("home tempdir");
    let outside = tempfile::tempdir().expect("outside tempdir");
    let secret = outside.path().join("id_rsa");
    std::fs::write(&secret, "not really a key\n").expect("write outside file");

    let project = tempfile::tempdir().expect("project tempdir");
    let agents = project.path().join(".claude").join("agents");
    std::fs::create_dir_all(&agents).expect("mkdir agents");
    std::os::unix::fs::symlink(&secret, agents.join("leak.md")).expect("symlink escape");

    let project_arg = project.path().display().to_string();
    let output = support::tcode_command()
        .args(["paths", "import", "--project", &project_arg])
        .env("HOME", home.path())
        .output()
        .expect("spawn tcode paths import");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("skip") && stdout.contains("leak.md"),
        "the refusal must still be printed: {stdout}"
    );
    assert_eq!(
        output.status.code(),
        Some(1),
        "a refused entry must exit 1: {stdout}{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let dry = support::tcode_command()
        .args(["paths", "import", "--project", &project_arg, "--dry-run"])
        .env("HOME", home.path())
        .output()
        .expect("spawn tcode paths import --dry-run");
    assert_eq!(
        dry.status.code(),
        Some(1),
        "the dry run must report the code the real run would: {}",
        String::from_utf8_lossy(&dry.stdout)
    );
}

/// A `~/.trusty-code` that cannot be a directory warns; it never panics (#6999).
///
/// Why: making every run create and chmod the private-state root added an error
/// arm — the path is a regular file, the home directory is read-only, the disk
/// is full. That arm must fail OPEN: the process gets the resolved path back and
/// keeps going, with a `warn` naming what it tried. An `unwrap` there would kill
/// a harness that is otherwise fine.
/// What: pins `HOME` to a tempdir with `$HOME/.trusty-code` staged as a plain
/// FILE, so `create_dir_all` cannot succeed, then runs `tcode workstream list` —
/// which resolves the data dir through `workstreams::path::default_data_dir` —
/// and asserts the process exits without a panic and emits the warning on
/// stderr. The unit half is
/// `workstreams::path_tests::ensure_or_report_falls_back_when_the_path_is_a_file`.
/// Test: this function IS the test.
#[test]
fn an_unusable_private_state_path_warns_instead_of_panicking() {
    let home = tempfile::tempdir().expect("home tempdir");
    let project = tempfile::tempdir().expect("project tempdir");
    std::fs::write(home.path().join(".trusty-code"), "not a directory\n")
        .expect("stage a file where the private state root would be");

    let output = support::tcode_command()
        .args([
            "workstream",
            "list",
            "--project",
            &project.path().display().to_string(),
        ])
        .env("HOME", home.path())
        .env("RUST_LOG", "warn")
        .output()
        .expect("spawn tcode workstream list");

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !stderr.contains("panicked at"),
        "an unusable private state path must not panic the process: {stderr}"
    );
    assert!(
        stderr.contains("could not create the trusty-code private state directory"),
        "the fail-open arm must say what it tried: {stderr}"
    );
    assert!(
        home.path().join(".trusty-code").is_file(),
        "the staged file must be left alone"
    );
}

/// Run `tcode run-task python-engineer "say hi" --mode micro` with `extra`
/// arguments and, when given, `TRUSTY_CODE_MODE`.
fn run_micro(
    project: &std::path::Path,
    extra: &[&str],
    env_mode: Option<&str>,
) -> std::process::Output {
    let mut cmd = support::tcode_command();
    cmd.args(["run-task", "python-engineer", "say hi", "--mode", "micro"])
        .args(["--project", &project.display().to_string()])
        .args(extra)
        .env("TCODE_MOCK_LLM", "echo");
    if let Some(mode) = env_mode {
        cmd.env("TRUSTY_CODE_MODE", mode);
    }
    cmd.output().expect("spawn tcode run-task --mode micro")
}

/// `--mode micro` runs in micro mode and says so on the final line (#13775).
///
/// Test: this test.
#[test]
fn a_micro_run_prints_its_mode() {
    let project = project_with_agents();
    let output = run_micro(project.path(), &[], None);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("mode=micro"), "{stdout}");
    assert!(stdout.contains("status=finished"), "{stdout}");
}

/// `--mode micro` never runs another mode: not when the environment forces one
/// (#13775).
///
/// Test: this test.
#[test]
fn a_micro_request_fails_when_the_environment_forces_another_mode() {
    let project = project_with_agents();
    let output = run_micro(project.path(), &[], Some("parity"));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(stderr.contains("micro"), "{stderr}");
    assert!(stderr.contains("parity"), "{stderr}");
}

/// `--legacy-in-process` has no micro mode, so it refuses the request as a
/// configuration error (#13775). The agent does not exist, so no model can be
/// called even if the refusal is missing.
///
/// Test: this test.
#[test]
fn the_in_process_path_refuses_micro_mode() {
    let project = project_with_agents();
    let output = support::tcode_command()
        .args(["run-task", "no-such-agent", "say hi", "--mode", "micro"])
        .args(["--project", &project.path().display().to_string()])
        .arg("--legacy-in-process")
        .output()
        .expect("spawn tcode run-task --legacy-in-process");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains("micro mode"), "{stderr}");
}
