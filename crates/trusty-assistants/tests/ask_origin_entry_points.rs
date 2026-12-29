//! The origin each real `ta` entry point puts on the ask socket (#12453).
//!
//! Why: only a CLI-origin turn is the owner's channel, and each entry point
//! names its own origin in code. The daemon-side origin tests send raw JSON
//! lines, so an entry point edited to send `cli` would leave them green and
//! reopen the approval hole.
//! What: each test runs the built binary through one entry point (`ta ask`,
//! MCP `chat`, MCP `post_decision`, `ta plan tick`) under a temporary
//! `$HOME`, with a stand-in daemon listening on the instance's hardened
//! socket. The stand-in reads the one request line the client sends, answers
//! it, and the test asserts the request's `origin`.
//! Test: this file IS the test.

mod common;

use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tempfile::TempDir;

/// The instance every test asks.
const ID: &str = "demo-a";

/// A temporary `$HOME` holding instance [`ID`], and a short data directory.
struct Env {
    home: TempDir,
    data: TempDir,
}

impl Env {
    fn new() -> Self {
        let home = tempfile::tempdir().expect("home");
        let instance = home.path().join("trusty-agents").join(ID);
        std::fs::create_dir_all(&instance).expect("instance home");
        std::fs::write(instance.join("instructions.md"), "You help.\n").expect("instructions");
        let data = tempfile::Builder::new()
            .prefix("ta-")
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

    /// The instance socket, in a `0700` directory as the client requires.
    fn socket(&self) -> PathBuf {
        let dir = self.data.path().join("trusty-agents");
        std::fs::create_dir_all(&dir).expect("data dir");
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).expect("chmod dir");
        dir.join(format!("trusty-agents-{ID}.sock"))
    }

    /// Run `cmd` (stdin text `input`) against a stand-in daemon; the command's
    /// output and the one request it sent.
    fn sent_by(&self, mut cmd: Command, input: Option<&str>) -> (Output, Value) {
        let daemon = stand_in(&self.socket());
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn ta");
        let mut stdin = child.stdin.take().expect("stdin");
        if let Some(input) = input {
            writeln!(stdin, "{input}").expect("write stdin");
        }
        drop(stdin);
        let out = child.wait_with_output().expect("ta exit");
        let request = daemon.join().expect("stand-in daemon");
        (out, request)
    }

    /// Send one MCP `tools/call` of `name` through `ta mcp-serve`.
    fn mcp_call(&self, name: &str, arguments: Value) -> (Output, Value) {
        let call = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{
            "name":name,"arguments":arguments
        }});
        let mut cmd = self.ta();
        cmd.arg("mcp-serve");
        self.sent_by(cmd, Some(&call.to_string()))
    }
}

/// Listen on `socket` (owned by this uid, `0600`), accept one connection,
/// read its request line, answer it, and return the parsed request. The
/// accept is bounded so a client that never connects fails the test.
fn stand_in(socket: &Path) -> JoinHandle<Value> {
    let listener = UnixListener::bind(socket).expect("bind stand-in socket");
    std::fs::set_permissions(socket, std::fs::Permissions::from_mode(0o600)).expect("chmod sock");
    listener.set_nonblocking(true).expect("nonblocking");
    std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(60);
        let stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(Instant::now() < deadline, "no client connected");
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(e) => panic!("accept: {e}"),
            }
        };
        stream.set_nonblocking(false).expect("blocking stream");
        let mut line = String::new();
        BufReader::new(&stream)
            .read_line(&mut line)
            .expect("request line");
        let request: Value = serde_json::from_str(&line).expect("request json");
        let reply = json!({
            "protocol": request["protocol"], "daemon_pid": std::process::id(),
            "outcome": "answer", "answer": "stand-in answer"
        });
        writeln!(&stream, "{reply}").expect("write reply");
        request
    })
}

/// The command exited 0; its stderr otherwise.
fn assert_ok(out: &Output) {
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "ta failed: {stderr}");
}

/// Why: `ta ask` is the owner's channel; it must keep sending `cli`.
/// What: runs `ta ask demo-a …` and reads the request it sends.
#[test]
fn ta_ask_sends_the_cli_origin() {
    // #12453: if `run_ask` stops sending Cli, the owner can no longer approve.
    let env = Env::new();
    let mut cmd = env.ta();
    cmd.args(["ask", ID, "hello from the cli"]);
    let (out, request) = env.sent_by(cmd, None);
    assert_ok(&out);
    assert_eq!(request["question"], "hello from the cli", "{request}");
    assert_eq!(request["origin"], "cli", "{request}");
}

/// Why: an MCP `chat` caller is not the owner; its "yes" must grant nothing.
/// What: runs one `chat` call through `ta mcp-serve` and reads its request.
#[test]
fn mcp_chat_sends_the_mcp_origin() {
    // #12453: a `chat` that sent Cli would reopen the approval hole.
    let env = Env::new();
    let (out, request) = env.mcp_call("chat", json!({"instance": ID, "question": "hi via mcp"}));
    assert_ok(&out);
    assert_eq!(request["question"], "hi via mcp", "{request}");
    assert_eq!(request["origin"], "mcp", "{request}");
}

/// Why: an Architect decision posted over MCP is not the owner's turn.
/// What: runs one `post_decision` call through `ta mcp-serve` and reads its
/// thread request.
#[test]
fn mcp_post_decision_sends_the_mcp_origin() {
    // #12453: a `post_decision` that sent Cli would grant pending actions.
    let env = Env::new();
    let args = json!({"origin": "architect", "instance": ID, "key": "k1", "decision": "Ship it."});
    let (out, request) = env.mcp_call("post_decision", args);
    assert_ok(&out);
    assert_eq!(request["question"], "Ship it.", "{request}");
    assert_eq!(request["thread"]["origin"], "architect", "{request}");
    assert_eq!(request["origin"], "mcp", "{request}");
}

/// Why: a scheduled plan turn is not the owner's turn.
/// What: adds a plan, moves its next run one minute into the past in the
/// store, runs `ta plan tick` and reads the thread request it posts.
#[test]
fn plan_tick_sends_the_plan_origin() {
    // #12453: a tick that sent Cli would let a scheduled turn approve.
    let env = Env::new();
    let add = env
        .ta()
        .args([
            "plan",
            "add",
            "--assistant",
            ID,
            "--instruction",
            "Check the inbox",
        ])
        .args(["--every", "15m", "--tz", "UTC", "--json"])
        .output()
        .expect("plan add");
    assert_ok(&add);
    let store = env
        .home
        .path()
        .join(format!("trusty-agents/{ID}/stores/plans.jsonl"));
    let due = (chrono::Utc::now() - chrono::Duration::minutes(1)).to_rfc3339();
    let text = std::fs::read_to_string(&store).expect("plan store");
    let mut lines = String::new();
    for line in text.lines() {
        let mut record: Value = serde_json::from_str(line).expect("plan record");
        if record["kind"] == "created" {
            record["next_run"] = json!(due);
        }
        lines.push_str(&format!("{record}\n"));
    }
    std::fs::write(&store, lines).expect("rewrite store");

    // #14729: a tick fires only on a prod host.
    let role = env
        .ta()
        .args(["plan", "role", "set", "prod"])
        .output()
        .expect("role");
    assert_ok(&role);
    let mut cmd = env.ta();
    cmd.args(["plan", "tick", "--json"]);
    let (out, request) = env.sent_by(cmd, None);
    assert_ok(&out);
    assert_eq!(request["thread"]["origin"], "task", "{request}");
    assert_eq!(request["origin"], "plan", "{request}");
}
