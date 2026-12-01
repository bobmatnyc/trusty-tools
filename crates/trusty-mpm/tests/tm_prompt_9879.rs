//! `tm prompt` end to end against a fake `claude` (#9879).
//!
//! Why: the headless run must deploy what `tm launch` deploys, hand `claude`
//! the PM prompt in print mode, print only a successful result, exit non-zero
//! on every failure, kill a hung child, and leave no session record.
//! What: each case runs the built `tm prompt` under a scratch `$HOME` with a
//! fake `claude` first on `PATH` and both daemon transports pointed at the
//! #10459 stub. The fake records its argv and stdin, then follows the mode
//! written beside it: `success`, `error`, `exit` or `hang`.
//! Test: this file IS the test.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use crate::architect_version_refusal_10459::StubDaemon;
use crate::common::tm_command_in;

const FAKE_CLAUDE: &str = r#"#!/bin/sh
[ "$1" = --version ] && { echo '2.1.400 (Claude Code)'; exit 0; }
here=$(dirname "$0")
printf '%s\n' "$@" > "$here/argv"
echo $$ > "$here/pid"
mode=$(cat "$here/mode")
if [ "$mode" = hang ]; then exec sleep 300; fi
cat > "$here/stdin"
echo '{"type":"system","subtype":"init"}'
case "$mode" in
  success) echo '{"type":"result","subtype":"success","is_error":false,"result":"PONG","session_id":"s-9879","total_cost_usd":0.01,"duration_ms":42}' ;;
  error) echo '{"type":"result","subtype":"error_during_execution","is_error":true,"result":"it broke"}'; exit 1 ;;
  exit) echo 'claude blew up' >&2; exit 3 ;;
esac
"#;

struct Scratch {
    _guard: tempfile::TempDir,
    root: PathBuf,
    home: PathBuf,
    project: PathBuf,
    bin: PathBuf,
}

impl Scratch {
    fn new(mode: &str) -> Self {
        let guard = tempfile::Builder::new()
            .prefix("tm-test-9879-")
            .tempdir_in("/tmp")
            .expect("scratch");
        let root = guard.path().canonicalize().expect("canonical");
        let home = root.join("home");
        let project = root.join("project");
        let bin = root.join("bin");
        for dir in [&home, &project, &bin] {
            std::fs::create_dir_all(dir).expect("mkdir");
        }
        let status = Command::new("git")
            .args(["init", "-q", "-b", "main"])
            .current_dir(&project)
            .status()
            .expect("git init");
        assert!(status.success(), "git init");
        // See #10248
        trusty_common::exec_stub::write_executable(&bin.join("claude"), FAKE_CLAUDE)
            .expect("fake claude");
        std::fs::write(bin.join("mode"), mode).expect("mode");
        Self {
            _guard: guard,
            root,
            home,
            project,
            bin,
        }
    }

    /// Run `tm prompt <project> <args>` with `stdin`; returns the output and
    /// every call the stub daemon saw.
    fn tm(&self, args: &[&str], stdin: &str) -> (Output, Vec<String>) {
        let sock = self.root.join("sock");
        std::fs::create_dir_all(&sock).expect("sock dir");
        let daemon = StubDaemon::start(&sock);
        let path = format!(
            "{}:{}",
            self.bin.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let mut cmd = tm_command_in(&self.home);
        for key in [
            "TRUSTY_SANDBOX",
            "CLAUDE_CONFIG_DIR",
            "TRUSTY_MPM_REPOS_ROOT",
        ] {
            cmd.env_remove(key);
        }
        cmd.arg("prompt")
            .arg(&self.project)
            .args(args)
            .env("TRUSTY_MPM_URL", &daemon.url)
            .env("TRUSTY_MPM_SOCKET", &daemon.socket)
            .env("PATH", path)
            .env("TM_DISABLE_SPAWN_DISCLAIM", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().expect("spawn tm");
        {
            use std::io::Write as _;
            let mut pipe = child.stdin.take().expect("stdin");
            pipe.write_all(stdin.as_bytes()).expect("write stdin");
        }
        let out = child.wait_with_output().expect("wait tm");
        (out, daemon.calls())
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.bin.join(name)).unwrap_or_default()
    }

    fn argv(&self) -> Vec<String> {
        self.read("argv").lines().map(str::to_owned).collect()
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// The value after `flag` in `argv`.
fn flag_value<'a>(argv: &'a [String], flag: &str) -> Option<&'a str> {
    let at = argv.iter().position(|a| a == flag)?;
    argv.get(at + 1).map(String::as_str)
}

fn assert_failed_without_result(out: &Output, code: i32, why: &str) {
    let stderr = text(&out.stderr);
    assert_eq!(out.status.code(), Some(code), "{why}; stderr: {stderr}");
    assert!(
        out.stdout.is_empty(),
        "{why} printed: {}",
        text(&out.stdout)
    );
    assert!(stderr.contains("tm prompt:"), "{why}: {stderr}");
}

#[test]
fn a_success_prints_the_result_and_exits_zero() {
    let s = Scratch::new("success");
    let (out, calls) = s.tm(&["Reply with PONG"], "");
    let stderr = text(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr: {stderr}");
    assert_eq!(text(&out.stdout), "PONG\n");
    assert_eq!(s.read("stdin"), "Reply with PONG");
    // The launch `tm launch` builds, in print mode.
    let argv = s.argv();
    for flag in [
        "-p",
        "--verbose",
        "--setting-sources",
        "--settings",
        "--dangerously-skip-permissions",
    ] {
        assert!(argv.iter().any(|a| a == flag), "{flag} missing: {argv:?}");
    }
    assert_eq!(flag_value(&argv, "--output-format"), Some("stream-json"));
    let prompt_file = flag_value(&argv, "--append-system-prompt-file").expect("PM prompt");
    assert!(
        !Path::new(prompt_file).exists(),
        "the PM prompt file is removed after the run"
    );
    assert!(
        s.project.join(".claude").is_dir(),
        "the framework was deployed"
    );
    // Acceptance 4: nothing registered, so no session outlives the run.
    assert_eq!(
        calls,
        Vec::<String>::new(),
        "tm prompt talked to the daemon"
    );
}

#[test]
fn a_stdin_prompt_and_json_output() {
    let s = Scratch::new("success");
    let (out, _) = s.tm(&["-", "--json"], "from stdin\n");
    assert_eq!(out.status.code(), Some(0), "stderr: {}", text(&out.stderr));
    assert_eq!(s.read("stdin"), "from stdin\n");
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).expect("one JSON object");
    assert_eq!(v["result"], "PONG");
    assert_eq!(v["is_error"], false);
    assert_eq!(v["cost_usd"], 0.01);
    assert_eq!(v["session_id"], "s-9879");
    assert_eq!(v["duration_ms"], 42);
}

#[test]
fn an_error_result_exits_nonzero_and_prints_no_result() {
    let s = Scratch::new("error");
    let (out, _) = s.tm(&["go", "--json"], "");
    assert_failed_without_result(&out, 1, "an error result");
    assert!(text(&out.stderr).contains("it broke"));
}

#[test]
fn a_nonzero_claude_exit_fails_with_its_stderr() {
    let s = Scratch::new("exit");
    let (out, _) = s.tm(&["go"], "");
    assert_failed_without_result(&out, 1, "a non-zero exit");
    assert!(text(&out.stderr).contains("claude blew up"));
}

#[test]
fn a_hung_claude_is_killed_on_timeout() {
    let s = Scratch::new("hang");
    let started = Instant::now();
    let (out, _) = s.tm(&["go", "--timeout-secs", "1"], "");
    assert!(started.elapsed() < Duration::from_secs(60));
    assert_failed_without_result(&out, 124, "a timeout");
    let pid: i32 = s.read("pid").trim().parse().expect("fake claude pid");
    // tm reaped its child before it exited, so the pid names no process.
    let alive = Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(Stdio::null())
        .status()
        .expect("kill -0");
    assert!(!alive.success(), "claude pid {pid} survived the timeout");
}

#[test]
fn an_empty_prompt_is_refused_before_anything_runs() {
    let s = Scratch::new("success");
    let (out, _) = s.tm(&[], "   \n");
    assert_failed_without_result(&out, 2, "an empty prompt");
    assert!(s.argv().is_empty(), "claude was started");
}
