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

    /// Start `ta runner run`; returns once it printed `ready`.
    fn runner(&self) -> Child {
        let mut child = self
            .ta()
            .args(["runner", "run"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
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
