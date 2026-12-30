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
if [ "$mode" = hangrecord ]; then
  # #9879: a run that registers, says who it is, then hangs past the timeout.
  printf '{"hook_event_name":"SessionStart","session_id":"%s","cwd":"%s","source":"startup"}' "$TM_9879_RECORD_ID" "$PWD" \
    | "$TM_9879_HOOK_BIN" hook > /dev/null 2>&1
  touch "$here/registered"
  printf '{"type":"system","subtype":"init","session_id":"%s"}\n' "$TM_9879_RECORD_ID"
  exec sleep 300
fi
if [ "$mode" = hook ]; then
  # The `--settings` body must carry a plain `<exe> hook` command; it is run
  # as the built tm, which the carrier never names (it refuses a build path).
  grep -q '"command": *"[^"]* hook"' "$(awk 'p { print; exit } $0 == "--settings" { p = 1 }' "$here/argv")" || exit 7
  printf '{"hook_event_name":"SessionStart","session_id":"11111111-2222-4333-8444-555555555555","cwd":"%s","source":"startup"}' "$PWD" \
    | "$TM_9879_HOOK_BIN" hook > /dev/null 2>&1
  mode=success
fi
if [ "$mode" = record ]; then
  # #9879 AC4: a run's hooks, each as the built tm, under one session id.
  for ev in SessionStart UserPromptSubmit SessionEnd; do
    printf '{"hook_event_name":"%s","session_id":"%s","cwd":"%s","source":"startup"}' "$ev" "$TM_9879_RECORD_ID" "$PWD" \
      | "$TM_9879_HOOK_BIN" hook > /dev/null 2>&1
  done
  cat > "$here/stdin"
  printf '{"type":"result","subtype":"success","is_error":false,"result":"PONG","session_id":"%s"}\n' "$TM_9879_RECORD_ID"
  exit 0
fi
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
        let (child, daemon) = self.start(args, stdin, &[]);
        let out = child.wait_with_output().expect("wait tm");
        (out, daemon.calls())
    }

    /// Start `tm prompt <project> <args>` with `stdin` written and closed.
    /// `env` is applied last, so it may repoint the daemon socket.
    fn start(
        &self,
        args: &[&str],
        stdin: &str,
        env: &[(&str, &Path)],
    ) -> (std::process::Child, StubDaemon) {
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
        for (key, value) in env {
            cmd.env(key, value);
        }
        let mut child = cmd.spawn().expect("spawn tm");
        {
            use std::io::Write as _;
            let mut pipe = child.stdin.take().expect("stdin");
            pipe.write_all(stdin.as_bytes()).expect("write stdin");
        }
        (child, daemon)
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
    let (out, calls) = s.tm(&["Reply with PONG", "--timeout-secs", "120"], "");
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
    // #9879 AC4: `tm prompt` itself registers nothing; the run's own
    // `SessionStart` hook records it (`a_run_is_recorded_and_ends_stopped`).
    assert!(
        !calls
            .iter()
            .any(|c| c.starts_with("POST") || c.as_str() == "mpm.sessions.register"),
        "tm prompt registered a session itself: {calls:?}"
    );
    assert!(!stderr.contains(NOT_RECORDED), "{stderr}");
}

#[test]
fn a_stdin_prompt_and_json_output() {
    let s = Scratch::new("success");
    let (out, _) = s.tm(&["-", "--json", "--timeout-secs", "120"], "from stdin\n");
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
    let (out, _) = s.tm(&["go", "--json", "--timeout-secs", "120"], "");
    assert_failed_without_result(&out, 1, "an error result");
    assert!(text(&out.stderr).contains("it broke"));
}

#[test]
fn a_nonzero_claude_exit_fails_with_its_stderr() {
    let s = Scratch::new("exit");
    let (out, _) = s.tm(&["go", "--timeout-secs", "120"], "");
    assert_failed_without_result(&out, 1, "a non-zero exit");
    assert!(text(&out.stderr).contains("claude blew up"));
}

#[test]
fn a_hung_claude_is_killed_on_timeout() {
    let s = Scratch::new("hang");
    let started = Instant::now();
    let (out, _) = s.tm(&["go", "--timeout-secs", "15"], "");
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
    let (out, _) = s.tm(&["--timeout-secs", "120"], "   \n");
    assert_failed_without_result(&out, 2, "an empty prompt");
    assert!(s.argv().is_empty(), "claude was started");
}

/// #8878: an allow-listed supervisor project is refused; no unbound Architect starts.
#[test]
fn a_supervisor_project_is_refused_before_claude_starts() {
    let s = Scratch::new("success");
    std::fs::write(
        s.project.join(".trusty-mpm.toml"),
        "profile = \"supervisor\"\n",
    )
    .expect("project config");
    let root = s.home.join(trusty_common::install_paths::MPM_DIR_NAME);
    std::fs::create_dir_all(&root).expect("framework root");
    std::fs::write(
        root.join("config.toml"),
        format!(
            "[supervisor]\nprojects = [{:?}]\n",
            s.project.display().to_string()
        ),
    )
    .expect("user config");
    let (out, _) = s.tm(&["--timeout-secs", "120", "ping"], "");
    assert_failed_without_result(&out, 1, "a supervisor project");
    assert!(
        text(&out.stderr).contains("supervisor profile"),
        "{}",
        text(&out.stderr)
    );
    assert!(s.argv().is_empty(), "claude was started");
}

/// #12077 part A: an opted-in `tm prompt` started from a pane on another tmux
/// server is refused naming the workspace server, and `claude` never starts,
/// even with `TM_WORKSPACE_TMUX=1`, which cannot move a direct child.
#[test]
fn an_opted_in_prompt_from_another_tmux_server_is_refused_12077() {
    let s = Scratch::new("success");
    let other = format!(
        "{},4242,0",
        s.root.join("tmux-other").join("default").display()
    );
    let env = [
        ("TM_CLAUDE_SANDBOX", Path::new("1")),
        ("TM_WORKSPACE_TMUX", Path::new("1")),
        ("TMUX", Path::new(&other)),
    ];
    let (child, _daemon) = s.start(&["--timeout-secs", "120", "ping"], "", &env);
    let out = child.wait_with_output().expect("wait tm");
    assert_failed_without_result(&out, 1, "a pane on another tmux server");
    let stderr = text(&out.stderr);
    let server = trusty_mpm::session_manager::launch_server::server_name_for(&s.project);
    assert!(stderr.contains(&server), "names {server}: {stderr}");
    assert!(stderr.contains("$TMUX"), "{stderr}");
    assert!(s.argv().is_empty(), "claude was started");
}

/// Signal `tm` once its fake `claude` is running; assert the run ends with
/// `code`, prints nothing, and leaves neither the child nor the prompt file.
fn assert_signal_ends_the_run(signal: &str, code: i32) {
    let s = Scratch::new("hang");
    let (child, _daemon) = s.start(&["go", "--timeout-secs", "120"], "", &[]);
    let started = Instant::now();
    while s.read("pid").trim().is_empty() {
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "claude never started"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let sent = Command::new("kill")
        .args([signal, &child.id().to_string()])
        .status()
        .expect("kill");
    assert!(sent.success(), "kill {signal}");
    let out = child.wait_with_output().expect("wait tm");
    assert_failed_without_result(&out, code, signal);
    let pid = s.read("pid").trim().to_owned();
    let alive = Command::new("kill")
        .args(["-0", &pid])
        .stderr(Stdio::null())
        .status()
        .expect("kill -0");
    assert!(!alive.success(), "claude pid {pid} survived {signal}");
    let prompt_file = flag_value(&s.argv(), "--append-system-prompt-file")
        .expect("PM prompt")
        .to_owned();
    assert!(
        !Path::new(&prompt_file).exists(),
        "{signal} left the prompt file"
    );
}

#[test]
fn sigterm_kills_claude_and_exits_143() {
    assert_signal_ends_the_run("-TERM", 143);
}

#[test]
fn sighup_kills_claude_and_exits_129() {
    assert_signal_ends_the_run("-HUP", 129);
}

/// A socket stand-in that keeps every request line and answers each with an
/// accepting JSON-RPC result.
fn recording_socket(dir: &Path) -> (PathBuf, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
    use std::io::{BufRead as _, BufReader, Write as _};
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::create_dir_all(dir).expect("socket dir");
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).expect("chmod");
    let socket = dir.join("trusty-mpm.sock");
    let listener = std::os::unix::net::UnixListener::bind(&socket).expect("bind");
    std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600)).expect("chmod");
    let lines = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = std::sync::Arc::clone(&lines);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut line = String::new();
            if BufReader::new(&stream).read_line(&mut line).is_err() {
                continue;
            }
            let id = serde_json::from_str::<serde_json::Value>(&line)
                .map(|v| v["id"].clone())
                .unwrap_or(serde_json::Value::Null);
            seen.lock().expect("lines").push(line);
            let reply = serde_json::json!({
                "jsonrpc": "2.0", "id": id, "result": { "accepted": "SessionStart" }
            });
            let _ = (&stream).write_all(format!("{reply}\n").as_bytes());
        }
    });
    (socket, lines)
}

/// The hook path: a `SessionStart` hook run under the child's environment
/// posts a payload carrying the headless mark, so the daemon registers no
/// session for the run (#9879, `a_headless_session_start_registers_no_session_9879`).
/// The fake checks the `--settings` body names a `<exe> hook` command, then
/// runs the built `tm` as that hook: the carrier names only an installed
/// binary, never a build path.
#[test]
fn the_session_start_hook_marks_the_run_headless() {
    let s = Scratch::new("hook");
    let (socket, lines) = recording_socket(&s.root.join("hooksock"));
    // #7568: the hook is a child of the isolated `tm prompt` and inherits its confinement.
    let hook_bin = PathBuf::from(tm_command_in(&s.home).get_program());
    let (child, _daemon) = s.start(
        &["go", "--timeout-secs", "120"],
        "",
        &[
            ("TRUSTY_MPM_SOCKET", socket.as_path()),
            ("TM_9879_HOOK_BIN", hook_bin.as_path()),
        ],
    );
    let out = child.wait_with_output().expect("wait tm");
    assert_eq!(out.status.code(), Some(0), "stderr: {}", text(&out.stderr));
    let lines = lines.lock().expect("lines").clone();
    let starts: Vec<serde_json::Value> = lines
        .iter()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter(|v| v.to_string().contains("\"SessionStart\""))
        .collect();
    assert!(
        !starts.is_empty(),
        "no SessionStart reached the daemon: {lines:?}"
    );
    for start in &starts {
        assert!(
            start.to_string().contains(&format!(
                "\"{}\":true",
                trusty_mpm::core::headless_prompt::HEADLESS_PAYLOAD_KEY
            )),
            "a SessionStart without the headless mark: {start}"
        );
    }
}

/// The words `tm prompt` warns with when the run cannot be recorded (#9879).
const NOT_RECORDED: &str = "will not be recorded";

/// The session id the `record` fake reports in its hooks and its result.
const RECORD_ID: &str = "99999999-2222-4333-8444-555555559879";

/// Run `tm sessions <args>` against the daemon socket at `socket`.
async fn sessions(s: &Scratch, socket: &Path, args: &[&str]) -> Output {
    let mut cmd = tm_command_in(&s.home);
    cmd.arg("sessions")
        .args(args)
        .env("TRUSTY_MPM_SOCKET", socket)
        .env_remove("TRUSTY_SANDBOX");
    tokio::task::spawn_blocking(move || cmd.output())
        .await
        .expect("join")
        .expect("run tm sessions")
}

/// A real daemon state under `s`, served on a fresh socket.
async fn serve_daemon(s: &Scratch) -> crate::common::socket::DaemonSocket {
    let paths = trusty_mpm::core::paths::FrameworkPaths::under(s.root.join("fw"));
    for dir in [&paths.hooks, &paths.instructions, &paths.agents] {
        std::fs::create_dir_all(dir).expect("framework dir");
    }
    let state = std::sync::Arc::new(trusty_mpm::daemon::state::DaemonState::with_paths(&paths));
    crate::common::socket::serve_state(state).await
}

/// #9879 AC4: a run is recorded like any session and is not live afterwards.
/// The fake sends `SessionStart`, `UserPromptSubmit` and `SessionEnd` through
/// the built `tm hook` to a real in-process daemon; `tm sessions info` and
/// `tm sessions events` then find the run, its record reads `Stopped`, and
/// `tm sessions ls` lists no live session for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_is_recorded_and_ends_stopped() {
    let s = Scratch::new("record");
    let daemon = serve_daemon(&s).await;
    let hook_bin = PathBuf::from(tm_command_in(&s.home).get_program());
    let id = PathBuf::from(RECORD_ID);
    let (child, _stub) = s.start(
        &["go", "--json", "--timeout-secs", "120"],
        "",
        &[
            ("TRUSTY_MPM_SOCKET", daemon.path.as_path()),
            ("TM_9879_HOOK_BIN", hook_bin.as_path()),
            ("TM_9879_RECORD_ID", id.as_path()),
        ],
    );
    let out = tokio::task::spawn_blocking(move || child.wait_with_output())
        .await
        .expect("join")
        .expect("wait tm");
    let stderr = text(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr: {stderr}");
    assert!(!stderr.contains(NOT_RECORDED), "{stderr}");
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).expect("one JSON object");
    assert_eq!(v["session_id"], RECORD_ID);

    let info = sessions(&s, &daemon.path, &["info", RECORD_ID]).await;
    assert!(info.status.success(), "info: {}", text(&info.stderr));
    let record: serde_json::Value = serde_json::from_slice(&info.stdout).expect("info JSON");
    assert_eq!(record["id"], RECORD_ID, "{record}");
    assert_eq!(record["status"], "Stopped", "the run reads live: {record}");

    let events = sessions(&s, &daemon.path, &["events", RECORD_ID]).await;
    assert!(events.status.success(), "events: {}", text(&events.stderr));
    let listed = text(&events.stdout);
    for event in ["SessionStart", "UserPromptSubmit", "SessionEnd"] {
        assert!(listed.contains(event), "{event} missing: {listed}");
    }

    let ls = sessions(&s, &daemon.path, &["ls", "--json", "--no-prune"]).await;
    assert!(ls.status.success(), "ls: {}", text(&ls.stderr));
    assert!(
        !text(&ls.stdout).contains(RECORD_ID),
        "tm sessions ls lists the run: {}",
        text(&ls.stdout)
    );
}

/// #9879 AC4, Fail-Open Check: with no daemon to reach, the run still
/// succeeds and says on stderr that it will not be recorded.
#[test]
fn an_unreachable_daemon_warns_and_the_run_still_succeeds() {
    let s = Scratch::new("success");
    let absent = s.root.join("nodaemon").join("trusty-mpm.sock");
    let (child, _stub) = s.start(
        &["go", "--timeout-secs", "120"],
        "",
        &[("TRUSTY_MPM_SOCKET", absent.as_path())],
    );
    let out = child.wait_with_output().expect("wait tm");
    let stderr = text(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr: {stderr}");
    assert_eq!(text(&out.stdout), "PONG\n");
    assert!(stderr.contains(NOT_RECORDED), "no warning: {stderr}");
}

/// #9879 AC4 (critic HIGH): a run the timeout kills runs no `SessionEnd` hook
/// of its own, so `tm prompt` ends the record itself: it reads `Stopped`,
/// never `Active`, and the exit code stays 124.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_timed_out_run_leaves_its_record_stopped() {
    let s = Scratch::new("hangrecord");
    let daemon = serve_daemon(&s).await;
    let hook_bin = PathBuf::from(tm_command_in(&s.home).get_program());
    let id = PathBuf::from(RECORD_ID);
    let (child, _stub) = s.start(
        &["go", "--timeout-secs", "45"],
        "",
        &[
            ("TRUSTY_MPM_SOCKET", daemon.path.as_path()),
            ("TM_9879_HOOK_BIN", hook_bin.as_path()),
            ("TM_9879_RECORD_ID", id.as_path()),
        ],
    );
    let out = tokio::task::spawn_blocking(move || child.wait_with_output())
        .await
        .expect("join")
        .expect("wait tm");
    assert_failed_without_result(&out, 124, "a timeout");
    // The red run must reach the failure point: the record exists before the kill.
    assert!(
        s.bin.join("registered").exists(),
        "the run was killed before its SessionStart hook finished; raise the timeout"
    );

    let info = sessions(&s, &daemon.path, &["info", RECORD_ID]).await;
    assert!(info.status.success(), "info: {}", text(&info.stderr));
    let record: serde_json::Value = serde_json::from_slice(&info.stdout).expect("info JSON");
    assert_eq!(
        record["status"], "Stopped",
        "the killed run reads live: {record}"
    );
    let events = sessions(&s, &daemon.path, &["events", RECORD_ID]).await;
    assert!(
        text(&events.stdout).contains("SessionEnd"),
        "no SessionEnd: {}",
        text(&events.stdout)
    );
}

/// Make `dir` a folder with the layout of a bare repository.
fn write_bare_shape(dir: &Path) {
    for sub in ["objects", "refs"] {
        std::fs::create_dir_all(dir.join(sub)).expect("mkdir");
    }
    std::fs::write(dir.join("HEAD"), "ref: refs/heads/main\n").expect("HEAD");
}

/// `tm prompt` refuses a bare-shaped folder inside a checkout before `claude`
/// starts and before anything is prepared there.
#[test]
fn prompt_bare_shape_in_a_checkout_is_refused_before_any_write() {
    for below in ["data", "data/refs"] {
        let mut s = Scratch::new("success");
        write_bare_shape(&s.project.join("data"));
        let dir = s.project.join(below);
        s.project = dir.clone();
        let (out, _) = s.tm(&["Reply with PONG", "--timeout-secs", "120"], "");
        assert_failed_without_result(&out, 2, "a bare-shaped folder");
        let stderr = text(&out.stderr);
        assert!(stderr.contains("Start in the project folder"), "{stderr}");
        assert!(s.argv().is_empty(), "claude was started");
        for name in [".claude", ".trusty-mpm", "CLAUDE.md"] {
            assert!(!dir.join(name).exists(), "{name} was written");
        }
    }
}

/// An empty `--dir` means the current folder, so that folder is judged.
#[test]
fn start_with_an_empty_path_in_a_bare_shape_is_refused() {
    let s = Scratch::new("success");
    let folder = s.project.join("data");
    write_bare_shape(&folder);
    for args in [&["connect", ""][..], &["session", "start", "--dir", ""][..]] {
        let out = tm_command_in(&s.home)
            .args(["--url", "http://127.0.0.1:9"])
            .args(args)
            .current_dir(&folder)
            .env("TRUSTY_MPM_SOCKET", s.root.join("no.sock"))
            .stdin(Stdio::null())
            .output()
            .expect("spawn tm");
        let stderr = text(&out.stderr);
        assert!(!out.status.success(), "{args:?} must fail: {stderr}");
        assert!(
            stderr.contains("Start in the project folder"),
            "{args:?}: {stderr}"
        );
    }
}
