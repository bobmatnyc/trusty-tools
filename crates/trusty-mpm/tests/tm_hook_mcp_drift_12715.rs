//! End-to-end proof of the stale-MCP-server notice (#12715).
//!
//! Why: only the built binary proves the prompt hook records the launch
//! version, re-probes the installed binary on the next prompt, and tells the
//! session when the binary was replaced under its running server.
//! What: a scratch `$HOME`, a `.claude.json` naming a `trusty-browser` stdio
//! server, and a fake `trusty-fake-mcp` on `PATH` whose `--version` the test
//! replaces between `tm hook --turn-task` prompts. The fix-round tests (H1-H4)
//! run the hooks under a fake `claude` — `/bin/bash` linked as `claude` — so
//! the hook identifies its `claude` and the fake server is that `claude`'s child.
//! #13370: every hook runs under a roomy probe budget (`BUDGET_ENV`); the
//! timeout tests replace the server with one that never answers `--version`.
//! Test: `cargo test -p trusty-mpm --test integration tm_hook_mcp_drift_12715::`.

use crate::common;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The env var naming the hook's `--version` probe budget, in milliseconds.
const BUDGET_ENV: &str = "TRUSTY_MPM_MCP_PROBE_BUDGET_MS";

/// #13370: the budget every test runs under, so a loaded host never times a
/// fast fake server out; the timeout tests override it with [`TIGHT_BUDGET_MS`].
const ROOMY_BUDGET_MS: &str = "60000";

/// #13370: a budget the never-answering fake server always outlives.
const TIGHT_BUDGET_MS: &str = "200";

/// The `--version`/`serve` body of a fake server reporting `version`.
fn server_script(version: &str) -> String {
    format!(
        "#!/bin/sh\nif [ \"$1\" = serve ]; then i=0; while [ $i -lt 120 ]; do sleep 1; \
         i=$((i+1)); done; exit 0; fi\necho 'trusty-browser-mcp {version}'\n"
    )
}

/// A fake server whose `--version` does not answer for 30 s, past any budget
/// the tests set: the probe times out on every host, loaded or idle.
fn hung_script(version: &str) -> String {
    format!("#!/bin/sh\nsleep 30\necho 'trusty-browser-mcp {version}'\n")
}

/// Install (by rename) a `trusty-fake-mcp` whose `--version` prints `version`.
fn install(bin: &Path, version: &str) {
    install_body(bin, &server_script(version));
}

/// Install (by rename) a `trusty-fake-mcp` with the script `body`.
fn install_body(bin: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt as _;
    let tmp = bin.join(".new");
    std::fs::write(&tmp, body).expect("write fake server");
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    std::fs::rename(&tmp, bin.join("trusty-fake-mcp")).expect("rename");
}

/// The scratch layout: home, bin dir, config dir with the server, project.
struct Fixture {
    home: tempfile::TempDir,
    bin: PathBuf,
    config: PathBuf,
    project: PathBuf,
}

fn fixture() -> Fixture {
    let home = tempfile::tempdir().expect("home");
    let bin = home.path().join("bin");
    let config = home.path().join("claude-config");
    let project = home.path().join("project");
    for d in [&bin, &config, &project] {
        std::fs::create_dir_all(d).expect("mkdir");
    }
    let user = serde_json::json!({"mcpServers": {
        "trusty-browser": {"type": "stdio", "command": "trusty-fake-mcp", "args": []}
    }});
    std::fs::write(config.join(".claude.json"), user.to_string()).expect("write config");
    Fixture {
        home,
        bin,
        config,
        project,
    }
}

/// `PATH` with the fixture's bin dir first.
fn path_env(f: &Fixture) -> String {
    format!(
        "{}:{}",
        f.bin.display(),
        std::env::var("PATH").unwrap_or_default()
    )
}

/// Apply the hook environment to `cmd`; `config` false leaves
/// `CLAUDE_CONFIG_DIR` unset.
fn hook_env<'a>(cmd: &'a mut Command, f: &Fixture, config: bool) -> &'a mut Command {
    common::isolate_spawned_tm(cmd, f.home.path());
    cmd.current_dir(&f.project)
        .env("PATH", path_env(f))
        .env("CLAUDE_PROJECT_DIR", &f.project)
        .env("TRUSTY_MPM_SOCKET", f.home.path().join("no-daemon.sock"))
        // #13370: a 1.5 s default budget times out under parallel load.
        .env(BUDGET_ENV, ROOMY_BUDGET_MS)
        .env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("TRUSTY_MPM_CONFIG_DIR")
        .env_remove("TMUX_PANE")
        .env_remove("DATG_SESSION")
        .env_remove("DBATG_SESSION")
        .env_remove("TRUSTY_MPM_DISABLE_HOOKS")
        .env_remove("CLAUDE_MPM_SUB_AGENT");
    if config {
        cmd.env("CLAUDE_CONFIG_DIR", &f.config);
    }
    cmd
}

/// A `UserPromptSubmit` payload for `session`.
fn prompt_payload(f: &Fixture, session: &str) -> serde_json::Value {
    serde_json::json!({
        "hook_event_name": "UserPromptSubmit",
        "session_id": session,
        "cwd": f.project,
        "prompt": "open a tab",
    })
}

/// One prompt through `tm hook --turn-task`, not under a `claude`; stdout.
fn prompt_with(f: &Fixture, session: &str, config: bool) -> String {
    prompt_budget(f, session, config, ROOMY_BUDGET_MS)
}

/// [`prompt_with`] under a probe budget of `budget_ms`.
fn prompt_budget(f: &Fixture, session: &str, config: bool, budget_ms: &str) -> String {
    let mut cmd = common::tm_command_in(f.home.path());
    hook_env(&mut cmd, f, config)
        .env(BUDGET_ENV, budget_ms)
        .args(["hook", "--turn-task"]);
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn `tm hook --turn-task`");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(prompt_payload(f, session).to_string().as_bytes())
        .expect("write stdin");
    let out = child.wait_with_output().expect("wait");
    assert!(out.status.success(), "the hook exits 0: {out:?}");
    String::from_utf8(out.stdout).expect("utf-8 stdout")
}

fn prompt(f: &Fixture) -> String {
    prompt_with(f, "s-12715", true)
}

/// Run `script` (bash) under a fake `claude` process. `$TM` is the tm binary,
/// `$BIN` the fake server dir, `$P` a dir of payload files the caller wrote,
/// `$OUT` where the script writes outputs. Returns `$OUT`.
fn under_claude(f: &Fixture, payloads: &[(&str, serde_json::Value)], script: &str) -> PathBuf {
    let dir = f.home.path().join("fake-claude");
    let out = f.home.path().join("out");
    let p = f.home.path().join("payloads");
    for d in [&dir, &out, &p] {
        std::fs::create_dir_all(d).expect("mkdir");
    }
    let claude = dir.join("claude");
    std::os::unix::fs::symlink("/bin/bash", &claude).expect("symlink /bin/bash");
    for (name, payload) in payloads {
        std::fs::write(p.join(name), payload.to_string()).expect("payload");
    }
    let body = format!("{script}\nfor s in $SERVERS; do kill $s 2>/dev/null; done\nexit 0\n");
    let script_file = f.home.path().join("run.sh");
    std::fs::write(&script_file, body).expect("script");
    let mut cmd = Command::new(&claude);
    hook_env(&mut cmd, f, true)
        .arg(&script_file)
        .env("TM", common::tm_bin())
        .env("BIN", &f.bin)
        .env("P", &p)
        .env("OUT", &out);
    let status = cmd.status().expect("run fake claude");
    assert!(status.success(), "fake claude exits 0");
    out
}

/// The notice text in a hook's stdout, `None` when it printed nothing.
fn notice(stdout: &str) -> Option<String> {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return None;
    }
    let out: serde_json::Value =
        serde_json::from_str(trimmed).unwrap_or_else(|e| panic!("{e}: {stdout:?}"));
    out["systemMessage"].as_str().map(str::to_owned)
}

fn read(out: &Path, name: &str) -> String {
    std::fs::read_to_string(out.join(name)).unwrap_or_else(|e| panic!("{name}: {e}"))
}

/// Bash that installs `version` over the fake server with a fresh mtime, as
/// `cargo install` does.
fn reinstall_sh(version: &str) -> String {
    format!(
        "cp \"$P/server-{version}\" \"$BIN/.up\" && chmod 755 \"$BIN/.up\" \
         && mv \"$BIN/.up\" \"$BIN/trusty-fake-mcp\""
    )
}

#[test]
fn a_server_older_than_the_installed_binary_gets_a_notice_at_the_next_prompt() {
    let f = fixture();
    install(&f.bin, "0.7.0");
    assert_eq!(prompt(&f).trim(), "", "the launch prompt only records");
    let records = f
        .home
        .path()
        .join(".trusty-tools/trusty-mpm/mcp-launch-versions");
    assert!(records.is_dir(), "launch records at {}", records.display());
    install(&f.bin, "0.11.0");
    let stdout = prompt(&f);
    let text = notice(&stdout).expect("a notice");
    for needle in [
        "trusty-browser",
        "running 0.7.0",
        "0.11.0 is installed",
        "`/mcp`",
    ] {
        assert!(text.contains(needle), "notice lacks {needle}: {text}");
    }
    let out: serde_json::Value = serde_json::from_str(stdout.trim()).expect("json");
    assert_eq!(out["hookSpecificOutput"]["additionalContext"], text);
}

#[test]
fn equal_versions_get_no_notice() {
    let f = fixture();
    install(&f.bin, "0.11.0");
    assert_eq!(prompt(&f).trim(), "");
    install(&f.bin, "0.11.0");
    assert_eq!(prompt(&f).trim(), "", "same version, no notice");
}

/// Write the fake server body for `version` where [`reinstall_sh`] reads it.
fn stage(f: &Fixture, version: &str) {
    let p = f.home.path().join("payloads");
    std::fs::create_dir_all(&p).expect("mkdir");
    std::fs::write(p.join(format!("server-{version}")), server_script(version)).expect("stage");
}

// #12715 H1: after the server reconnects (a new process from the installed
// binary), the notice clears.
#[test]
fn a_reconnected_server_clears_the_notice() {
    let f = fixture();
    install(&f.bin, "0.7.0");
    stage(&f, "0.11.0");
    let a = prompt_payload(&f, "s-h1");
    let script = format!(
        "SERVERS=\n\"$BIN/trusty-fake-mcp\" serve & SERVERS=\"$SERVERS $!\"\nsleep 1\n\
         \"$TM\" hook --turn-task < \"$P/a\" > \"$OUT/1\"\nsleep 2\n{up}\n\
         \"$TM\" hook --turn-task < \"$P/a\" > \"$OUT/2\"\n\
         for s in $SERVERS; do kill $s; wait $s 2>/dev/null; done\nsleep 2\n\
         \"$BIN/trusty-fake-mcp\" serve & SERVERS=\"$!\"\nsleep 1\n\
         \"$TM\" hook --turn-task < \"$P/a\" > \"$OUT/3\"",
        up = reinstall_sh("0.11.0")
    );
    let out = under_claude(&f, &[("a", a)], &script);
    assert_eq!(notice(&read(&out, "1")), None, "launch");
    let stale = notice(&read(&out, "2")).expect("stale before the reconnect");
    assert!(stale.contains("running 0.7.0"), "{stale}");
    assert_eq!(notice(&read(&out, "3")), None, "reconnected: no notice");
}

// #12715 H2: `/clear` (SessionEnd reason clear, then a new session id on the
// same `claude`) keeps the launch version of the servers still running.
#[test]
fn clear_keeps_the_launch_version_of_the_running_server() {
    let f = fixture();
    install(&f.bin, "0.7.0");
    stage(&f, "0.11.0");
    let a = prompt_payload(&f, "s-h2a");
    let b = prompt_payload(&f, "s-h2b");
    let end = serde_json::json!({"hook_event_name": "SessionEnd", "session_id": "s-h2a",
        "reason": "clear", "cwd": f.project});
    let start = serde_json::json!({"hook_event_name": "SessionStart", "session_id": "s-h2b",
        "source": "clear", "cwd": f.project});
    let script = format!(
        "\"$TM\" hook --turn-task < \"$P/a\" > \"$OUT/1\"\n{up}\n\
         \"$TM\" --url http://127.0.0.1:1 hook < \"$P/end\" > /dev/null 2>&1\n\
         \"$TM\" --url http://127.0.0.1:1 hook < \"$P/start\" > /dev/null 2>&1\n\
         \"$TM\" hook --turn-task < \"$P/b\" > \"$OUT/2\"",
        up = reinstall_sh("0.11.0")
    );
    let out = under_claude(
        &f,
        &[("a", a), ("b", b), ("end", end), ("start", start)],
        &script,
    );
    assert_eq!(notice(&read(&out, "1")), None, "launch");
    let after = notice(&read(&out, "2")).expect("stale after /clear");
    assert!(after.contains("running 0.7.0"), "{after}");
}

// #12715 H3: a prompt whose `claude` cannot be identified keeps the record
// and still reports the stale server.
#[test]
fn an_unidentified_claude_keeps_the_record_and_the_notice() {
    let f = fixture();
    install(&f.bin, "0.7.0");
    let a = prompt_payload(&f, "s-h3");
    let out = under_claude(
        &f,
        &[("a", a)],
        "\"$TM\" hook --turn-task < \"$P/a\" > \"$OUT/1\"",
    );
    assert_eq!(notice(&read(&out, "1")), None, "launch under claude");
    install(&f.bin, "0.11.0");
    let text = notice(&prompt_with(&f, "s-h3", true)).expect("not hidden");
    assert!(text.contains("running 0.7.0"), "{text}");
}

// #12715 H4: with CLAUDE_CONFIG_DIR unset, `$HOME/.claude.json` and its
// `projects[cwd].mcpServers` are read.
#[test]
fn the_default_claude_json_is_read_when_claude_config_dir_is_unset() {
    let f = fixture();
    install(&f.bin, "0.7.0");
    let entry = serde_json::json!({"type": "stdio", "command": "trusty-fake-mcp"});
    let mut config = serde_json::json!({"mcpServers": {"trusty-top": entry}});
    config["projects"] = serde_json::json!({});
    config["projects"][f.project.to_string_lossy().as_ref()] =
        serde_json::json!({"mcpServers": {"trusty-local": entry}});
    std::fs::write(f.home.path().join(".claude.json"), config.to_string()).expect("write");
    assert_eq!(prompt_with(&f, "s-h4", false).trim(), "", "launch");
    install(&f.bin, "0.11.0");
    let text = notice(&prompt_with(&f, "s-h4", false)).expect("a notice");
    for needle in ["`trusty-top`", "`trusty-local`"] {
        assert!(text.contains(needle), "notice lacks {needle}: {text}");
    }
}

// #12715 N1: a tarball-style install keeps the build's old mtime; the server
// started before the install is still stale and keeps its notice.
#[test]
fn a_backdated_install_keeps_the_notice() {
    let f = fixture();
    install(&f.bin, "0.7.0");
    stage(&f, "0.11.0");
    let a = prompt_payload(&f, "s-n1");
    let script = "SERVERS=\n\"$BIN/trusty-fake-mcp\" serve & SERVERS=\"$SERVERS $!\"\nsleep 1\n\
         \"$TM\" hook --turn-task < \"$P/a\" > \"$OUT/1\"\nsleep 2\n\
         cp \"$P/server-0.11.0\" \"$BIN/.up\" && chmod 755 \"$BIN/.up\" \
         && touch -t 200001010000 \"$BIN/.up\" && mv \"$BIN/.up\" \"$BIN/trusty-fake-mcp\"\n\
         \"$TM\" hook --turn-task < \"$P/a\" > \"$OUT/2\"";
    let out = under_claude(&f, &[("a", a)], script);
    assert_eq!(notice(&read(&out, "1")), None, "launch");
    let text = notice(&read(&out, "2")).expect("the old server is still stale");
    assert!(text.contains("running 0.7.0"), "{text}");
}

// #13370: a `--version` probe that times out at the next prompt is reported as
// "could not verify", never passed as "no drift".
#[test]
fn a_probe_timeout_at_the_next_prompt_raises_a_could_not_verify_notice() {
    let f = fixture();
    install(&f.bin, "0.7.0");
    assert_eq!(prompt_with(&f, "s-13370a", true).trim(), "", "launch");
    install_body(&f.bin, &hung_script("0.11.0"));
    let stdout = prompt_budget(&f, "s-13370a", true, TIGHT_BUDGET_MS);
    let text = notice(&stdout).expect("a could-not-verify notice, not a silent pass");
    for needle in ["`trusty-browser`", "could not verify", "within 200 ms"] {
        assert!(text.contains(needle), "notice lacks {needle}: {text}");
    }
}

// #13370: a probe that times out at launch is neither a notice-free launch nor
// a server dropped from the record: the next prompt still reports it.
#[test]
fn a_probe_timeout_at_launch_is_reported_and_not_recorded_as_a_pass() {
    let f = fixture();
    install_body(&f.bin, &hung_script("0.7.0"));
    let launch = prompt_budget(&f, "s-13370b", true, TIGHT_BUDGET_MS);
    let text = notice(&launch).expect("the launch timeout is reported");
    for needle in ["`trusty-browser`", "could not verify", "within 200 ms"] {
        assert!(
            text.contains(needle),
            "launch notice lacks {needle}: {text}"
        );
    }
    install(&f.bin, "0.11.0");
    let next = notice(&prompt_with(&f, "s-13370b", true)).expect("still unverified, not cached");
    for needle in [
        "`trusty-browser`",
        "could not read the version it launched with",
        "0.11.0 is installed",
    ] {
        assert!(next.contains(needle), "next notice lacks {needle}: {next}");
    }
}

/// #13377: a fake server whose `--version` answers, then leaves a grandchild
/// holding its stdout open past the bounded run's drain wait. The grandchild's
/// pid is appended to `holder.pids` beside the script, for [`PipeHolderGuard`].
fn pipe_holder_script(version: &str) -> String {
    format!(
        "#!/bin/sh\n(sleep 10 & echo $! >>\"$(dirname \"$0\")/holder.pids\")\n\
         echo 'trusty-browser-mcp {version}'\n"
    )
}

/// #13377: on drop, pass or panic, SIGKILLs every pipe holder listed in the
/// fixture's `holder.pids`. The hook's bounded run normally kills it first;
/// init reaps it either way, since its parent shell has exited.
struct PipeHolderGuard(PathBuf);

impl PipeHolderGuard {
    fn new(f: &Fixture) -> Self {
        Self(f.bin.join("holder.pids"))
    }
}

impl Drop for PipeHolderGuard {
    fn drop(&mut self) {
        let pids = std::fs::read_to_string(&self.0).unwrap_or_default();
        for pid in pids.lines().filter_map(|l| l.trim().parse::<u32>().ok()) {
            let pid = pid.to_string();
            // An already-killed pid may be recycled: kill only a `sleep`.
            let comm = Command::new("ps")
                .args(["-o", "comm=", "-p", &pid])
                .output();
            if comm.is_ok_and(|o| String::from_utf8_lossy(&o.stdout).trim().ends_with("sleep")) {
                let _ = Command::new("kill").args(["-9", &pid]).status();
            }
        }
    }
}

/// #13377: assert the notice in `stdout` reports `trusty-browser` as
/// unverified and names the `PipeHeldOpen` arm.
fn assert_pipe_held_open_notice(stdout: &str) {
    let text = notice(stdout).expect("a could-not-verify notice, not a silent pass");
    for needle in ["`trusty-browser`", "could not verify", "PipeHeldOpen"] {
        assert!(text.contains(needle), "notice lacks {needle}: {text}");
    }
}

// #13377: a probe whose stdout stays held open at the next prompt is reported
// as "could not verify", never passed as "no drift".
#[test]
fn a_pipe_held_open_probe_at_the_next_prompt_raises_a_could_not_verify_notice() {
    let f = fixture();
    let _holder = PipeHolderGuard::new(&f);
    install(&f.bin, "0.7.0");
    assert_eq!(prompt_with(&f, "s-13377a", true).trim(), "", "launch");
    install_body(&f.bin, &pipe_holder_script("0.11.0"));
    assert_pipe_held_open_notice(&prompt_with(&f, "s-13377a", true));
}

// #13377: a probe whose stdout stays held open at launch is reported, and the
// server is kept unverified rather than dropped from the record.
#[test]
fn a_pipe_held_open_probe_at_launch_is_reported_and_not_recorded_as_a_pass() {
    let f = fixture();
    let _holder = PipeHolderGuard::new(&f);
    install_body(&f.bin, &pipe_holder_script("0.7.0"));
    assert_pipe_held_open_notice(&prompt_with(&f, "s-13377b", true));
    install(&f.bin, "0.11.0");
    let next = notice(&prompt_with(&f, "s-13377b", true)).expect("still unverified, not cached");
    for needle in [
        "`trusty-browser`",
        "could not read the version it launched with",
        "0.11.0 is installed",
    ] {
        assert!(next.contains(needle), "next notice lacks {needle}: {next}");
    }
}
