//! An opted-in `tm connect` and in-place `tm session start` start `claude`
//! with the role's sandbox policy (#8928 step 6, #10102 criterion 3).
//!
//! Why: #10102 criterion 3 asks, per launch path, for a test that the policy
//! is applied and verified before the session starts. Both paths had only a
//! negative test. Since #12077 the policy is opt-in (`TM_CLAUDE_SANDBOX=1`)
//! and rides inline as `--settings '<json>'` in the launch spec the pane's
//! start line names; tm writes the spec and reads it back before it types
//! that line. The switch is a process env var, and setting it inside the
//! `tm` bin test process would change the result of parallel tests there
//! (`session_start_posts_the_same_wire_shape_bare_tm_guided_default_sends`
//! asserts the exact POST body), so these tests set it on a child `tm` only.
//! What: each case runs the built `tm` under a scratch `$HOME` against the
//! #10459 stub daemon, with a fake `claude` and a logging fake `tmux` first on
//! `PATH`; the fake tmux answers "no such session" to `has-session` and
//! accepts every other call. The test asserts the child exits 0, registered
//! once, typed one start line, and that the spec file the line names carries
//! exactly one `--settings` whose JSON contains the PM role's
//! `inline_sandbox_settings` for that workspace and home.
//! Test: `an_opted_in_connect_starts_claude_with_the_pm_sandbox_8928`,
//! `an_opted_in_session_start_starts_claude_with_the_pm_sandbox_8928`,
//! `an_opted_in_session_start_without_claude_config_dir_is_refused_12501`,
//! `an_opted_in_launch_without_claude_config_dir_uses_the_tm_managed_dir_12501`,
//! `an_opted_in_connect_without_claude_config_dir_uses_the_tm_managed_dir_12501`,
//! `an_opted_in_launch_off_the_workspace_server_is_refused_12077`,
//! `an_opted_in_connect_off_the_workspace_server_is_refused_12077`,
//! `an_opted_in_meta_run_off_the_workspace_server_is_refused_12077`.

use std::path::{Path, PathBuf};
use std::process::Command;

use trusty_mpm::core::claude_sandbox::{SANDBOX_OPT_IN_ENV, inline_sandbox_settings};
use trusty_mpm::core::session_launch::{SandboxRole, launch_sandbox_inputs};
use trusty_mpm::runtime::launch_spec::LaunchSpec;

use crate::architect_version_refusal_10459::StubDaemon;
use crate::common::tm_command_in;

/// Env vars that would move a path, a tmux server or the switch away from
/// what this test sets.
const SCRUBBED: [&str; 7] = [
    "TRUSTY_MPM_CONFIG_DIR",
    "TRUSTY_MPM_WORKSPACE_ROOT",
    "TRUSTY_MPM_REPOS_ROOT",
    "TRUSTY_SANDBOX",
    "CLAUDE_CONFIG_DIR",
    "TM_WORKSPACE_TMUX",
    SANDBOX_OPT_IN_ENV,
];

/// A canonical scratch root under `/tmp` with `home/`, a remote-less git
/// `project/` and `bin/` holding the fakes; `tmux.log` gets each tmux argv.
struct Scratch {
    _guard: tempfile::TempDir,
    root: PathBuf,
    home: PathBuf,
    project: PathBuf,
}

impl Scratch {
    fn new() -> Self {
        let guard = tempfile::Builder::new()
            .prefix("tm-test-8928-")
            .tempdir_in("/tmp")
            .expect("scratch");
        let root = guard.path().canonicalize().expect("canonical");
        let home = root.join("home");
        let project = root.join("project");
        std::fs::create_dir_all(&home).expect("mkdir home");
        std::fs::create_dir_all(&project).expect("mkdir project");
        let status = Command::new("git")
            .args(["init", "-q", "-b", "main"])
            .current_dir(&project)
            .status()
            .expect("git init");
        assert!(status.success(), "git init");
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin).expect("bin");
        // See #10248
        trusty_common::exec_stub::write_executable(
            &bin.join("claude"),
            "#!/bin/sh\n[ \"$1\" = --version ] && { echo '2.1.400 (Claude Code)'; exit 0; }\nexit 9\n",
        )
        .expect("fake claude");
        let tmux = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\ncase \"$*\" in *has-session*) exit 1;; esac\nexit 0\n",
            root.join("tmux.log").display()
        );
        trusty_common::exec_stub::write_executable(&bin.join("tmux"), tmux).expect("fake tmux");
        Self {
            _guard: guard,
            root,
            home,
            project,
        }
    }

    /// Run `tm --url <stub> <args>` with `TM_CLAUDE_SANDBOX=1` and
    /// `TM_WORKSPACE_TMUX=1` (#12077 AC3); returns the stub, the exit success
    /// and stderr. #12501: `with_config_dir` sets the child's
    /// `CLAUDE_CONFIG_DIR` to a scratch dir, which `tm session start` needs
    /// under the opt-in; `tm launch` and `tm connect` relocate it.
    fn tm_opted_in(&self, args: &[&str], with_config_dir: bool) -> (StubDaemon, bool, String) {
        self.tm_opted_in_with(args, with_config_dir, true)
    }

    /// [`Self::tm_opted_in`], with `TM_WORKSPACE_TMUX=1` only when
    /// `workspace_tmux` (#12077 AC3).
    fn tm_opted_in_with(
        &self,
        args: &[&str],
        with_config_dir: bool,
        workspace_tmux: bool,
    ) -> (StubDaemon, bool, String) {
        let sock = self.root.join("sock");
        std::fs::create_dir_all(&sock).expect("sock dir");
        let daemon = StubDaemon::start(&sock);
        let path = format!(
            "{}:{}",
            self.root.join("bin").display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let mut cmd = tm_command_in(&self.home);
        for key in SCRUBBED {
            cmd.env_remove(key);
        }
        if with_config_dir {
            cmd.env("CLAUDE_CONFIG_DIR", self.root.join("claude-config"));
        }
        if workspace_tmux {
            cmd.env("TM_WORKSPACE_TMUX", "1");
        }
        let out = cmd
            .arg("--url")
            .arg(&daemon.url)
            .args(args)
            .env("TRUSTY_MPM_SOCKET", &daemon.socket)
            .env("PATH", path)
            .env("TM_DISABLE_SPAWN_DISCLAIM", "1")
            // #5784: the scratch-home tmux gate; every tmux call hits the fake.
            .env("TRUSTY_MPM_ALLOW_HOST_STATE", "1")
            .env(SANDBOX_OPT_IN_ENV, "1")
            .output()
            .expect("spawn tm");
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        (daemon, out.status.success(), stderr)
    }

    fn project_arg(&self) -> String {
        self.project.to_string_lossy().into_owned()
    }
}

/// The spec file the one typed start line names, read back.
fn started_spec(s: &Scratch, stderr: &str) -> LaunchSpec {
    let log = std::fs::read_to_string(s.root.join("tmux.log"))
        .unwrap_or_else(|e| panic!("tmux was never called ({e}); stderr: {stderr}"));
    let lines: Vec<&str> = log
        .lines()
        .filter(|l| l.contains("send-keys") && l.contains("--launch-spec"))
        .collect();
    assert_eq!(lines.len(), 1, "one start line: {log}");
    let (_, rest) = lines[0]
        .split_once("--launch-spec '")
        .unwrap_or_else(|| panic!("the start line names a spec: {}", lines[0]));
    let file = rest.split('\'').next().expect("quoted spec path");
    LaunchSpec::verify(Path::new(file)).expect("the named spec reads back")
}

/// Assert `s`'s launch registered once and started `claude` with the PM
/// role's sandbox policy for its project and home, inline.
fn assert_started_with_the_pm_sandbox(s: &Scratch, daemon: &StubDaemon, ok: bool, stderr: &str) {
    assert!(ok, "an opted-in launch must succeed; stderr: {stderr}");
    // `tm session start` registers with `mpm.sessions.register`, `tm connect`
    // with `mpm.sessions.connect` (#6288: the socket only).
    let registered = daemon
        .calls()
        .into_iter()
        .filter(|c| c == "mpm.sessions.register" || c == "mpm.sessions.connect")
        .count();
    assert_eq!(registered, 1, "{:?}; stderr: {stderr}", daemon.calls());
    let spec = started_spec(s, stderr);
    let values: Vec<&String> = spec
        .args
        .windows(2)
        .filter(|w| w[0] == "--settings")
        .map(|w| &w[1])
        .collect();
    assert_eq!(values.len(), 1, "one --settings: {:?}", spec.args);
    let inline: serde_json::Value = serde_json::from_str(values[0]).expect("inline JSON");
    // The child resolves its daemon sockets from its own env: the stub's
    // `TRUSTY_MPM_SOCKET`, and the others under the scratch `$HOME`.
    let mut inputs = launch_sandbox_inputs(&s.project, &s.home);
    inputs.mpm_socket = Some(daemon.socket.clone());
    if let Some(real_home) = std::env::var_os("HOME").map(PathBuf::from) {
        for socket in &mut inputs.daemon_sockets {
            if let Ok(rel) = socket.strip_prefix(&real_home) {
                *socket = s.home.join(rel);
            }
        }
    }
    let want = inline_sandbox_settings(SandboxRole::Pm, &inputs);
    // #10102: since #12150/#12151/#12178 the one `--settings` is the composed
    // carrier body (launch keys, attribution, hooks) with the policy merged in
    // last, so the policy is contained in it rather than equal to it.
    assert_contains(&inline, &want, "");
    assert_eq!(
        inline.get("sandbox"),
        want.get("sandbox"),
        "the PM sandbox, exactly: {inline}"
    );
    let deny = inline
        .pointer("/permissions/deny")
        .and_then(serde_json::Value::as_array)
        .unwrap_or_else(|| panic!("permissions.deny: {inline}"));
    for entry in want
        .pointer("/permissions/deny")
        .and_then(serde_json::Value::as_array)
        .expect("the policy's permissions.deny")
    {
        assert!(deny.contains(entry), "deny {entry} missing: {inline}");
    }
    assert_eq!(
        inline.pointer("/sandbox/enabled"),
        Some(&serde_json::json!(true)),
        "{inline}"
    );
    let switch = (SANDBOX_OPT_IN_ENV.to_owned(), "1".to_owned());
    assert!(spec.env_set.contains(&switch), "{:?}", spec.env_set);
}

/// Assert every key and value of `want` appears in `got`: objects by key,
/// arrays by entry, scalars equal. `at` is the JSON pointer for the message.
fn assert_contains(got: &serde_json::Value, want: &serde_json::Value, at: &str) {
    use serde_json::Value;
    match (got, want) {
        (Value::Object(got), Value::Object(want)) => {
            for (key, value) in want {
                let path = format!("{at}/{key}");
                let Some(have) = got.get(key) else {
                    panic!("the PM sandbox policy key {path} is missing");
                };
                assert_contains(have, value, &path);
            }
        }
        (Value::Array(got), Value::Array(want)) => {
            for entry in want {
                assert!(got.contains(entry), "{at}: {entry} missing from {got:?}");
            }
        }
        _ => assert_eq!(got, want, "the PM sandbox policy value at {at}"),
    }
}

/// #10102 criterion 3, `tm connect`: an opted-in connect starts `claude` with
/// the PM sandbox policy, carried by the spec its start line names.
#[test]
fn an_opted_in_connect_starts_claude_with_the_pm_sandbox_8928() {
    let s = Scratch::new();
    let (daemon, ok, stderr) = s.tm_opted_in(&["connect", &s.project_arg()], false);
    assert_started_with_the_pm_sandbox(&s, &daemon, ok, &stderr);
}

/// #10102 criterion 3, in-place `tm session start`: an opted-in start starts
/// `claude` with the PM sandbox policy, carried by the spec its start line
/// names.
#[test]
fn an_opted_in_session_start_starts_claude_with_the_pm_sandbox_8928() {
    let s = Scratch::new();
    // No remote: the in-place path, not the managed route.
    let (daemon, ok, stderr) =
        s.tm_opted_in(&["session", "start", "--dir", &s.project_arg()], true);
    assert_started_with_the_pm_sandbox(&s, &daemon, ok, &stderr);
}

/// #12501: with `CLAUDE_CONFIG_DIR` unset, an opted-in in-place
/// `tm session start` refuses naming the variable, before any daemon call or
/// tmux call (#10102 criterion 1): it is the one path that would use the
/// ambient config dir.
#[test]
fn an_opted_in_session_start_without_claude_config_dir_is_refused_12501() {
    let s = Scratch::new();
    let args = ["session", "start", "--dir", &s.project_arg()];
    let (daemon, ok, stderr) = s.tm_opted_in(&args, false);
    assert!(!ok, "must refuse; stderr: {stderr}");
    assert!(stderr.contains("`CLAUDE_CONFIG_DIR` is unset"), "{stderr}");
    assert_eq!(daemon.calls(), Vec::<String>::new(), "{stderr}");
    assert!(!s.root.join("tmux.log").exists(), "tmux was called");
}

/// Assert `s`'s opted-in launch, run with no `CLAUDE_CONFIG_DIR`, started
/// `claude` under the tm-managed config dir of its home, never `~/.claude`.
fn assert_used_the_tm_managed_config_dir(s: &Scratch, ok: bool, stderr: &str) {
    assert!(ok, "an opted-in launch must succeed; stderr: {stderr}");
    let spec = started_spec(s, stderr);
    let dirs: Vec<&String> = spec
        .env_set
        .iter()
        .filter(|(k, _)| k == "CLAUDE_CONFIG_DIR")
        .map(|(_, v)| v)
        .collect();
    let managed = trusty_mpm::core::trusty_tools_config::managed_claude_config_dir_at(
        &trusty_mpm::core::config_base::config_base_under(&s.home),
    );
    let home_tier = s.home.join(".claude").display().to_string();
    assert_eq!(dirs.len(), 1, "one CLAUDE_CONFIG_DIR: {:?}", spec.env_set);
    assert_ne!(
        dirs[0], &home_tier,
        "the home tier, never: {:?}",
        spec.env_set
    );
    assert_eq!(
        dirs[0],
        &managed.display().to_string(),
        "{:?}",
        spec.env_set
    );
}

/// #12501 (#10102 criterion 1): an opted-in `tm launch` with no
/// `CLAUDE_CONFIG_DIR` is not refused; it starts `claude` under the
/// tm-managed config dir, never the home `~/.claude`. A remote-less checkout
/// takes `tm launch`'s live-checkout route.
#[test]
fn an_opted_in_launch_without_claude_config_dir_uses_the_tm_managed_dir_12501() {
    let s = Scratch::new();
    let (_daemon, ok, stderr) = s.tm_opted_in(&["launch", &s.project_arg()], false);
    assert_used_the_tm_managed_config_dir(&s, ok, &stderr);
}

/// #12501 (#10102 criterion 1): the same for `tm connect`.
#[test]
fn an_opted_in_connect_without_claude_config_dir_uses_the_tm_managed_dir_12501() {
    let s = Scratch::new();
    let (_daemon, ok, stderr) = s.tm_opted_in(&["connect", &s.project_arg()], false);
    assert_used_the_tm_managed_config_dir(&s, ok, &stderr);
}

/// #12077 AC3: an opted-in launch without `TM_WORKSPACE_TMUX=1` exits
/// non-zero naming the workspace tmux server, registers nothing and creates
/// no tmux session.
fn assert_refused_off_the_workspace_server(args: &[&str]) {
    let s = Scratch::new();
    let project = s.project_arg();
    let mut argv = args.to_vec();
    argv.push(&project);
    let (daemon, ok, stderr) = s.tm_opted_in_with(&argv, false, false);
    assert!(!ok, "must refuse; stderr: {stderr}");
    let server = trusty_mpm::session_manager::launch_server::server_name_for(&s.project);
    assert!(stderr.contains("TM_WORKSPACE_TMUX"), "{stderr}");
    assert!(stderr.contains(&server), "names {server}: {stderr}");
    let registered = daemon
        .calls()
        .into_iter()
        .filter(|c| c == "mpm.sessions.register" || c == "mpm.sessions.connect")
        .count();
    assert_eq!(registered, 0, "{:?}; stderr: {stderr}", daemon.calls());
    let log = std::fs::read_to_string(s.root.join("tmux.log")).unwrap_or_default();
    assert!(
        !log.contains("new-session"),
        "a tmux session was created: {log}"
    );
}

/// #12077 AC3, `tm launch`.
#[test]
fn an_opted_in_launch_off_the_workspace_server_is_refused_12077() {
    assert_refused_off_the_workspace_server(&["launch"]);
}

/// #12077 AC3, `tm connect`: refused before it registers or creates its
/// session, which it does before it builds the sandbox payload.
#[test]
fn an_opted_in_connect_off_the_workspace_server_is_refused_12077() {
    assert_refused_off_the_workspace_server(&["connect"]);
}

/// #12077 AC3, `tm meta run`: refused naming the workspace server before it
/// deploys the session files, creates its tmux session or writes a record.
/// Its create passes no sandbox opt-in, so without the refusal the pane would
/// land on the default tmux server. #9123: a launch test, so `#[serial]`
/// inside `CredentialSandbox`; the child `tm` inherits the sandboxed env.
#[test]
#[serial_test::serial]
fn an_opted_in_meta_run_off_the_workspace_server_is_refused_12077() {
    let _creds = trusty_common::credentials::test_sandbox::CredentialSandbox::enter();
    let s = Scratch::new();
    let project = s.project_arg();
    let (_daemon, ok, stderr) =
        s.tm_opted_in_with(&["meta", "run", "--project", &project], false, false);
    assert!(!ok, "must refuse; stderr: {stderr}");
    let server = trusty_mpm::session_manager::launch_server::server_name_for(&s.project);
    assert!(stderr.contains("TM_WORKSPACE_TMUX"), "{stderr}");
    assert!(stderr.contains(&server), "names {server}: {stderr}");
    let log = std::fs::read_to_string(s.root.join("tmux.log")).unwrap_or_default();
    assert!(
        !log.contains("new-session"),
        "a tmux session was created: {log}"
    );
    let store = s
        .project
        .join(".trusty-mpm/meta-sessions/sessions.json")
        .to_string_lossy()
        .into_owned();
    let records = std::fs::read_to_string(&store).unwrap_or_default();
    assert!(
        !records.contains("tmux_name"),
        "a session record was written: {records}"
    );
    assert!(
        !s.project.join(".claude").exists(),
        "the session files were deployed before the refusal"
    );
}
