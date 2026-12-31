//! `ta runner` against the built binary (#12951, epic #13150 P3).
//!
//! Why: one process hosting every instance, its readiness, its signal exit
//! status and its LaunchAgent are process-lifecycle behaviour; only real
//! processes prove them. Every run is offline (`TCODE_MOCK_LLM=echo`), under
//! a temporary `$HOME`, with the data directory in a short `/tmp` directory.
//! Nothing is loaded into launchd.
//! Test: this file IS the test.

mod common;

use std::io::{BufRead, BufReader, Read as _, Write as _};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use tempfile::TempDir;

/// What the echo model answers (see `tests/ask_daemon.rs`).
const ECHO_ANSWER: &str = "engineer: echoed hello-from-mock-engineer";

struct Env {
    home: TempDir,
    data: TempDir,
}

impl Env {
    fn with_instances(ids: &[&str]) -> Self {
        let home = tempfile::tempdir().expect("home");
        for id in ids {
            let instance = home.path().join("trusty-agents").join(id);
            std::fs::create_dir_all(&instance).expect("instance home");
            std::fs::write(instance.join("instructions.md"), format!("You are {id}.\n"))
                .expect("instructions");
        }
        let data = tempfile::Builder::new()
            .prefix("ta-r-")
            .tempdir_in("/tmp")
            .expect("data");
        Self { home, data }
    }

    fn ta(&self) -> Command {
        let mut cmd = common::ta(&self.home);
        cmd.env("TRUSTY_DATA_DIR_OVERRIDE", self.data.path())
            .env("TCODE_MOCK_LLM", "echo");
        cmd
    }

    fn run(&self, args: &[&str]) -> Output {
        self.ta()
            .args(args)
            .stdin(Stdio::null())
            .output()
            .expect("run ta")
    }

    fn dir(&self) -> PathBuf {
        self.data.path().join("trusty-agents")
    }

    fn socket_of(&self, id: &str) -> PathBuf {
        self.dir().join(format!("trusty-agents-{id}.sock"))
    }

    fn log_of(&self, id: &str) -> String {
        std::fs::read_to_string(self.dir().join(format!("trusty-agents-{id}.log")))
            .unwrap_or_default()
    }

    /// `ta stop <id>` in two steps.
    fn stop(&self, id: &str) {
        let out = self.run(&["stop", id]);
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        let nonce = stdout
            .split("--confirm ")
            .nth(1)
            .and_then(|r| r.split_whitespace().next())
            .unwrap_or_else(|| panic!("no nonce in: {stdout}"))
            .to_owned();
        assert!(
            self.run(&["stop", id, "--confirm", &nonce])
                .status
                .success()
        );
    }

    /// Start `ta runner run`; returns once it printed `ready`.
    fn runner(&self) -> Child {
        self.runner_with_stderr(Stdio::null())
    }

    /// [`Env::runner`] with its stderr sent to `stderr`.
    fn runner_with_stderr(&self, stderr: impl Into<Stdio>) -> Child {
        let mut child = self
            .ta()
            .args(["runner", "run"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(stderr)
            .spawn()
            .expect("spawn runner");
        let mut ready = String::new();
        BufReader::new(child.stdout.take().expect("stdout"))
            .read_line(&mut ready)
            .expect("ready line");
        assert_eq!(ready.trim(), "ready");
        child
    }
}

/// Send one raw ask line to `socket`; the reply as JSON.
fn raw_ask(socket: &std::path::Path, question: &str) -> serde_json::Value {
    let mut stream = UnixStream::connect(socket).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .expect("timeout");
    let line = format!(
        "{}\n",
        serde_json::json!({"protocol": 1, "question": question})
    );
    stream.write_all(line.as_bytes()).expect("send");
    let mut reply = String::new();
    BufReader::new(stream.try_clone().expect("clone"))
        .read_line(&mut reply)
        .expect("reply");
    serde_json::from_str(&reply).expect("json reply")
}

fn sigterm(child: &Child) {
    let sent = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .expect("kill");
    assert!(sent.success());
}

fn wait_exit(child: &mut Child) -> std::process::ExitStatus {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(status) = child.try_wait().expect("try_wait") {
            return status;
        }
        assert!(Instant::now() < deadline, "runner did not exit");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// AC1: `ta ask` to each instance is answered by the one Runner process;
/// no per-instance daemon starts.
#[test]
fn two_instances_answer_through_one_runner_process() {
    let env = Env::with_instances(&["alpha", "beta"]);
    let mut runner = env.runner();
    for id in ["alpha", "beta"] {
        let out = env.run(&["ask", id, "hello"]);
        assert!(out.status.success(), "{out:?}");
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), ECHO_ANSWER);
        let reply = raw_ask(&env.socket_of(id), "hello again");
        assert_eq!(reply["daemon_pid"], runner.id(), "{reply}");
    }
    sigterm(&runner);
    wait_exit(&mut runner);
    for id in ["alpha", "beta"] {
        let log = env.log_of(id);
        assert!(log.contains(&format!("runner `{id}`: serving ")), "{log}");
        assert!(
            !log.contains("ask daemon `"),
            "an on-demand daemon started: {log}"
        );
        assert!(!env.socket_of(id).exists(), "socket removed on stop");
    }
}

/// SIGTERM exits 143, so `KeepAlive {SuccessfulExit=false}` restarts it.
#[test]
fn a_signalled_runner_exits_143() {
    let env = Env::with_instances(&["alpha"]);
    let mut runner = env.runner();
    sigterm(&runner);
    let status = wait_exit(&mut runner);
    assert_eq!(status.code(), Some(143), "{status:?}");
}

/// A stopped instance is not bound; its log says why; the other serves.
#[test]
fn a_stopped_instance_is_not_hosted() {
    let env = Env::with_instances(&["alpha", "beta"]);
    let out = env.run(&["stop", "alpha"]);
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let nonce = stdout
        .split("--confirm ")
        .nth(1)
        .and_then(|r| r.split_whitespace().next())
        .unwrap_or_else(|| panic!("no nonce in: {stdout}"))
        .to_owned();
    assert!(
        env.run(&["stop", "alpha", "--confirm", &nonce])
            .status
            .success()
    );
    let mut runner = env.runner();
    assert!(!env.socket_of("alpha").exists(), "stopped instance bound");
    assert_eq!(
        raw_ask(&env.socket_of("beta"), "q")["daemon_pid"],
        runner.id()
    );
    sigterm(&runner);
    wait_exit(&mut runner);
    assert!(env.log_of("alpha").contains("runner `alpha`: not hosted"));
}

/// No instance to host is an error, exit non-zero, not a silent idle process.
#[test]
fn a_runner_with_no_instance_refuses() {
    let env = Env::with_instances(&[]);
    let out = env.run(&["runner", "run"]);
    assert!(!out.status.success(), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("no assistant instance to host"), "{stderr}");
}

#[test]
fn runner_help_and_unknown_verbs() {
    let env = Env::with_instances(&[]);
    let help = env.run(&["runner", "--help"]);
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout).contains("install-agent"));
    let bad = env.run(&["runner", "nope"]);
    assert!(!bad.status.success());
    let extra = env.run(&["runner", "run", "extra"]);
    assert!(!extra.status.success());
}

/// `install-agent` writes `com.trusty.assistants.runner.plist` under `$HOME`
/// and nothing else; it loads nothing.
#[test]
fn runner_install_agent_writes_only_its_plist() {
    use std::os::unix::fs::PermissionsExt as _;
    let env = Env::with_instances(&[]);
    let bins = tempfile::tempdir().expect("bins");
    let ta = bins.path().join("ta");
    std::fs::write(&ta, "#!/bin/sh\n").expect("stub");
    std::fs::set_permissions(&ta, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let out = env
        .ta()
        .args(["runner", "install-agent"])
        .env("PATH", bins.path())
        .output()
        .expect("install-agent");
    assert!(out.status.success(), "{out:?}");
    let agents = env.home.path().join("Library/LaunchAgents");
    let names: Vec<String> = std::fs::read_dir(&agents)
        .expect("dir")
        .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, ["com.trusty.assistants.runner.plist"]);
    let mut body = String::new();
    std::fs::File::open(agents.join(&names[0]))
        .expect("plist")
        .read_to_string(&mut body)
        .expect("read");
    assert!(
        body.contains("<string>runner</string>\n    <string>run</string>"),
        "{body}"
    );
    assert!(
        !env.home.path().join("Library/Logs").exists(),
        "no log file"
    );
}

/// #13389: `ta runner install-agent` keeps a variable added to its file, names
/// it without its value, and refuses a file it cannot parse.
#[test]
fn runner_install_agent_keeps_added_variables() {
    use std::os::unix::fs::PermissionsExt as _;
    let env = Env::with_instances(&[]);
    let bins = tempfile::tempdir().expect("bins");
    let ta = bins.path().join("ta");
    std::fs::write(&ta, "#!/bin/sh\n").expect("stub");
    std::fs::set_permissions(&ta, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let install = || {
        env.ta()
            .args(["runner", "install-agent"])
            .env("PATH", bins.path())
            .output()
            .expect("install-agent")
    };
    let agents = env.home.path().join("Library/LaunchAgents");
    let plist = agents.join("com.trusty.assistants.runner.plist");
    std::fs::create_dir_all(&agents).expect("mkdir");
    let extra = "<key>EXTRA</key><string>hunter2</string>";
    let old = format!(
        "<plist version=\"1.0\"><dict><key>EnvironmentVariables</key><dict>{extra}</dict></dict></plist>"
    );
    std::fs::write(&plist, old).expect("plist");
    let out = install();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{out:?}");
    let body = std::fs::read_to_string(&plist).expect("read");
    assert!(body.contains(extra), "{body}");
    assert!(body.contains("<string>runner</string>"), "{body}");
    assert!(stdout.contains("existing file: EXTRA\n"), "{stdout}");
    assert!(!stdout.contains("hunter2"), "{stdout}");

    std::fs::write(&plist, "not a plist").expect("plist");
    assert!(!install().status.success());
    assert_eq!(
        std::fs::read_to_string(&plist).expect("read"),
        "not a plist"
    );
}

/// #12951 fix round, items 3 and 4: a Runner that cannot start leaves its
/// reason in the existing instance logs, since launchd discards stderr, and
/// a KeepAlive restart loop adds no line while nothing changes.
#[test]
fn a_startup_error_is_recorded_once_in_the_instance_logs() {
    // Every instance stopped: nothing to host.
    let env = Env::with_instances(&["alpha"]);
    env.stop("alpha");
    for _ in 0..3 {
        let out = env.run(&["runner", "run"]);
        assert!(!out.status.success(), "{out:?}");
    }
    let log = env.log_of("alpha");
    assert_eq!(
        log.matches("runner `alpha`: not hosted (").count(),
        1,
        "{log}"
    );
    assert_eq!(
        log.matches("runner: not started (no assistant instance to host")
            .count(),
        1,
        "{log}"
    );

    // An unreadable assistants root: recorded in the logs that exist.
    let env = Env::with_instances(&[]);
    let not_a_dir = env.home.path().join("not-a-dir");
    std::fs::write(&not_a_dir, b"file").expect("file");
    std::fs::create_dir_all(env.dir()).expect("data dir");
    let ghost = env.dir().join("trusty-agents-ghost.log");
    std::fs::write(&ghost, b"").expect("existing log");
    for _ in 0..2 {
        let out = env
            .ta()
            .args(["runner", "run"])
            .env("TA_ASSISTANTS_DIR", &not_a_dir)
            .stdin(Stdio::null())
            .output()
            .expect("run");
        assert!(!out.status.success(), "{out:?}");
    }
    let log = std::fs::read_to_string(&ghost).expect("ghost log");
    assert_eq!(
        log.matches("runner: not started (assistant homes").count(),
        1,
        "{log}"
    );
    let names: Vec<_> = std::fs::read_dir(env.dir())
        .expect("dir")
        .map(|e| e.expect("entry").file_name())
        .collect();
    assert_eq!(names.len(), 1, "no log file created: {names:?}");
}

/// #12951 fix round, item 5: a log path that cannot be written sends the
/// line to stderr, with the reason.
#[test]
fn an_unwritable_instance_log_falls_back_to_stderr() {
    let env = Env::with_instances(&["alpha"]);
    // A directory where the log file should be.
    std::fs::create_dir_all(env.dir().join("trusty-agents-alpha.log")).expect("dir");
    let stderr_path = env.data.path().join("runner.stderr");
    let stderr = std::fs::File::create(&stderr_path).expect("stderr file");
    let mut runner = env.runner_with_stderr(stderr);
    sigterm(&runner);
    wait_exit(&mut runner);
    let stderr = std::fs::read_to_string(&stderr_path).expect("stderr");
    assert!(stderr.contains("runner `alpha`: serving "), "{stderr}");
    assert!(
        stderr.contains("trusty-agents-alpha.log unwritable"),
        "{stderr}"
    );
}

/// Why: #14745 — an instance whose declared AWS profile the AWS files do not
/// define is not hosted, its log names the profile, and the other instance is
/// still hosted. The live client (no `TCODE_MOCK_LLM`) with fake AWS files in
/// a temp dir; beta is never asked, so nothing calls a model or AWS. Fails on
/// 1a25e4dd0b, which hosted alpha.
/// Test: itself.
#[test]
fn an_instance_with_an_undefined_profile_is_not_hosted() {
    let env = Env::with_instances(&["alpha", "beta"]);
    let agents = env.home.path().join(".trusty-agents/agents");
    std::fs::create_dir_all(&agents).expect("agent dir");
    std::fs::write(
        agents.join("alpha.toml"),
        "[agent]\nname = \"alpha\"\nrole = \"assistant\"\n\
         model = \"bedrock/us.anthropic.claude-sonnet-4-6\"\ndescription = \"test\"\n\n\
         [llm]\ntemperature = 0.0\nmax_tokens = 1024\naws_profile = \"missing-14745\"\n\n\
         [system_prompt]\ncontent = \"You are alpha.\"\n",
    )
    .expect("agent config");
    std::fs::write(
        env.home.path().join("trusty-agents/alpha/config.toml"),
        "id = \"alpha\"\n\n[ask]\nmodel = \"bedrock/us.anthropic.claude-sonnet-4-6\"\n",
    )
    .expect("home config");
    let aws = env.home.path().join("aws-14745");
    std::fs::create_dir_all(&aws).expect("aws dir");
    std::fs::write(aws.join("config"), "[profile other]\nregion = us-east-1\n").expect("config");
    std::fs::write(
        aws.join("credentials"),
        "[other]\naws_access_key_id = AKIAFAKEOTHER0014745\naws_secret_access_key = fake\n",
    )
    .expect("credentials");

    let mut runner = env
        .ta()
        .env_remove("TCODE_MOCK_LLM")
        .env("AWS_CONFIG_FILE", aws.join("config"))
        .env("AWS_SHARED_CREDENTIALS_FILE", aws.join("credentials"))
        .args(["runner", "run"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn runner");
    let mut ready = String::new();
    BufReader::new(runner.stdout.take().expect("stdout"))
        .read_line(&mut ready)
        .expect("ready line");
    assert_eq!(ready.trim(), "ready");
    let alpha_bound = env.socket_of("alpha").exists();
    let beta_bound = env.socket_of("beta").exists();
    sigterm(&runner);
    wait_exit(&mut runner);
    assert!(!alpha_bound, "alpha, on an undefined profile, was hosted");
    assert!(beta_bound, "beta, with no declared profile, was not hosted");
    let log = env.log_of("alpha");
    assert!(log.contains("runner `alpha`: not hosted"), "{log}");
    assert!(
        log.contains("missing-14745"),
        "the log names the profile: {log}"
    );
}
