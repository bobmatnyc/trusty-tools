//! `ta ask` against the built binary and its on-demand daemon (#11650).
//!
//! Why: the on-demand start, the reuse of a running daemon, racing clients
//! and the idle exit are process-lifecycle behaviour; only real processes
//! prove them. Every run is offline (`TCODE_MOCK_LLM=echo`), under a
//! temporary `$HOME`, with the data directory (and so every socket) in a
//! short `/tmp` directory. Every test waits for its daemons to exit and for
//! their sockets to be removed.
//! Test: this file IS the test.

mod common;

use std::io::{BufRead, BufReader};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use tempfile::TempDir;

/// What the echo model answers: its third scripted reply is the first text.
const ECHO_ANSWER: &str = "engineer: echoed hello-from-mock-engineer";

struct Env {
    home: TempDir,
    data: TempDir,
}

impl Env {
    /// A temp home with the instance `e2e`, and a short data directory.
    fn new() -> Self {
        Self::with_instances(&["e2e"])
    }

    /// A temp home with each instance in `ids`, and a short data directory.
    fn with_instances(ids: &[&str]) -> Self {
        let home = tempfile::tempdir().expect("home");
        for id in ids {
            let instance = home.path().join("trusty-agents").join(id);
            std::fs::create_dir_all(&instance).expect("instance home");
            std::fs::write(instance.join("instructions.md"), format!("You are {id}.\n"))
                .expect("instructions");
        }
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

    fn dir(&self) -> PathBuf {
        self.data.path().join("trusty-agents")
    }

    fn socket(&self) -> PathBuf {
        self.socket_of("e2e")
    }

    fn socket_of(&self, id: &str) -> PathBuf {
        self.dir().join(format!("trusty-agents-{id}.sock"))
    }

    fn log(&self) -> String {
        self.log_of("e2e")
    }

    fn log_of(&self, id: &str) -> String {
        std::fs::read_to_string(self.dir().join(format!("trusty-agents-{id}.log")))
            .unwrap_or_default()
    }

    /// The raw turn log of instance `id`; empty when it has none.
    fn turn_log_of(&self, id: &str) -> String {
        let path = self
            .home
            .path()
            .join(format!("trusty-agents/{id}/stores/ask-turns.jsonl"));
        std::fs::read_to_string(path).unwrap_or_default()
    }

    /// Send one MCP `chat` call through `ta mcp-serve`; the JSON-RPC reply.
    fn mcp_chat(&self, instance: &str, question: &str) -> serde_json::Value {
        self.mcp_chat_args(serde_json::json!({"instance":instance,"question":question}))
    }

    /// [`Env::mcp_chat`] with raw `arguments`, for malformed calls.
    fn mcp_chat_args(&self, arguments: serde_json::Value) -> serde_json::Value {
        self.mcp_call("chat", arguments)
    }

    /// Send one MCP `tools/call` of `name` through `ta mcp-serve`.
    fn mcp_call(&self, name: &str, arguments: serde_json::Value) -> serde_json::Value {
        use std::io::Write;
        let mut client = self
            .ta()
            .arg("mcp-serve")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("MCP client");
        let call = serde_json::json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{
            "name":name,"arguments":arguments
        }});
        writeln!(client.stdin.take().expect("stdin"), "{call}").expect("write call");
        let output = client.wait_with_output().expect("MCP client exit");
        assert!(output.status.success(), "mcp-serve failed");
        serde_json::from_slice(&output.stdout).expect("one JSON-RPC reply")
    }

    fn turns(&self) -> usize {
        self.turn_log_of("e2e").lines().count()
    }

    fn ask(&self, question: &str) -> Output {
        self.ta()
            .args(["ask", "e2e", question])
            .output()
            .expect("run ta ask")
    }

    /// Wait (bounded) until no daemon serves the instance and its log says
    /// every daemon that served has exited.
    fn wait_idle(&self) {
        self.wait_idle_of("e2e");
    }

    /// [`Env::wait_idle`] for instance `id`.
    fn wait_idle_of(&self, id: &str) {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let log = self.log_of(id);
            let served = log.matches(": serving ").count();
            let exited = log.matches(" exited (").count();
            if !self.socket_of(id).exists() && served == exited {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "daemon did not exit; log:\n{log}"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(
            !self.dir().join("trusty-agents.sock").exists(),
            "the health socket is removed with the daemon"
        );
    }
}

fn assert_answered(out: &Output) {
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "ta ask failed: {stderr}");
    assert_eq!(stdout.trim(), ECHO_ANSWER, "stderr: {stderr}");
}

#[test]
fn ask_starts_the_daemon_on_demand_and_it_exits_idle() {
    let env = Env::new();
    assert!(!env.socket().exists());
    assert_answered(&env.ask("hello there"));
    env.wait_idle();
    let log = env.log();
    assert_eq!(log.matches(": serving ").count(), 1, "{log}");
    assert_eq!(env.turns(), 1);
}

/// Why (#11742): a cold ask waited about 10 s with no output. It now prints
/// one progress line on stderr; stdout carries only the answer, and a warm
/// ask prints no progress line.
#[test]
fn a_cold_ask_reports_the_start_on_stderr_only() {
    const NOTICE: &str = "ta: starting e2e assistant";
    let env = Env::new();
    let cold = env.ask("hello there");
    assert_answered(&cold);
    let stderr = String::from_utf8_lossy(&cold.stderr);
    assert_eq!(stderr.matches(NOTICE).count(), 1, "stderr: {stderr}");
    assert!(!String::from_utf8_lossy(&cold.stdout).contains(NOTICE));
    env.wait_idle();

    // Warm: a daemon already serves the instance.
    let mut daemon = env
        .ta()
        .args(["ask-daemon", "e2e"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn daemon");
    let mut ready = String::new();
    BufReader::new(daemon.stdout.take().expect("stdout"))
        .read_line(&mut ready)
        .expect("ready line");
    assert_eq!(ready.trim(), "ready");
    let hold = UnixStream::connect(env.socket()).expect("hold");
    drop(daemon.stdin.take());
    let warm = env.ask("again");
    assert_answered(&warm);
    let stderr = String::from_utf8_lossy(&warm.stderr);
    assert!(!stderr.contains(NOTICE), "warm stderr: {stderr}");
    drop(hold);
    assert!(wait_exit(&mut daemon).success());
}

/// The questions in `env`'s turn log, in order.
fn asked(env: &Env) -> Vec<String> {
    questions(&env.turn_log_of("e2e"))
}

/// Why (#11742): a help word inside a question is question text, not a
/// request for usage.
#[test]
fn help_words_inside_a_question_are_asked() {
    let env = Env::new();
    assert_answered(
        &env.ta()
            .args(["ask", "e2e", "what", "is", "-h"])
            .output()
            .expect("run"),
    );
    env.wait_idle();
    assert_eq!(asked(&env), ["what is -h"]);
}

/// Why (#11742): a leading `--` ends options, so `-- --help` asks the
/// literal question `--help`, without the `--`.
#[test]
fn a_leading_double_dash_is_dropped_from_the_question() {
    let env = Env::new();
    assert_answered(
        &env.ta()
            .args(["ask", "e2e", "--", "--help"])
            .output()
            .expect("run"),
    );
    env.wait_idle();
    assert_eq!(asked(&env), ["--help"]);
}

#[test]
fn a_second_ask_reuses_the_running_daemon() {
    let env = Env::new();
    let log = std::fs::File::create(env.data.path().join("daemon.log")).expect("log");
    let mut daemon = env
        .ta()
        .args(["ask-daemon", "e2e"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(log)
        .spawn()
        .expect("spawn daemon");
    let mut ready = String::new();
    BufReader::new(daemon.stdout.take().expect("stdout"))
        .read_line(&mut ready)
        .expect("ready line");
    assert_eq!(ready.trim(), "ready");
    let inode = std::os::unix::fs::MetadataExt::ino(&std::fs::metadata(env.socket()).unwrap());

    // An open connection keeps the daemon up between the two asks. #11650:
    // `connect` returning is the synchronisation point: the daemon checks its
    // listen backlog before an idle exit, so a connection made before the
    // release is never missed, whether or not it was accepted yet.
    let hold = UnixStream::connect(env.socket()).expect("hold");
    drop(daemon.stdin.take());
    assert_answered(&env.ask("first"));
    assert_answered(&env.ask("second"));
    assert!(
        daemon.try_wait().expect("try_wait").is_none(),
        "the daemon was reused"
    );
    let socket_inode =
        std::os::unix::fs::MetadataExt::ino(&std::fs::metadata(env.socket()).unwrap());
    assert_eq!(socket_inode, inode, "no second daemon bound the socket");
    assert!(
        env.log().is_empty(),
        "no daemon was spawned by the asks: {}",
        env.log()
    );
    assert_eq!(env.turns(), 2);

    drop(hold);
    let status = wait_exit(&mut daemon);
    assert!(status.success(), "{status}");
    assert!(!env.socket().exists(), "the daemon removed its socket");
    let daemon_log = std::fs::read_to_string(env.data.path().join("daemon.log")).unwrap();
    assert_eq!(daemon_log.matches(": serving ").count(), 1, "{daemon_log}");
    assert!(daemon_log.contains("answered: 2"), "{daemon_log}");
}

#[test]
fn racing_asks_all_answer_through_one_daemon_at_a_time() {
    let env = Env::new();
    let clients: Vec<_> = (0..4)
        .map(|i| {
            env.ta()
                .args(["ask", "e2e", &format!("question {i}")])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("spawn ta ask")
        })
        .collect();
    for client in clients {
        assert_answered(&client.wait_with_output().expect("wait"));
    }
    env.wait_idle();
    assert_eq!(env.turns(), 4, "every ask logged once, none lost");
    // See CI run 45522549417: socket unlink precedes the exited log line
    // (server.rs:285), so a successor's `serving` line may precede it.
    // Bind exclusion is proven by `racing_binds_end_with_exactly_one_daemon`.
    let log = env.log();
    let mut served: Vec<u32> = Vec::new();
    let mut exited: Vec<u32> = Vec::new();
    let mut answered = 0;
    for line in log.lines() {
        if let Some(rest) = line.split_once(" as pid ").map(|(_, r)| r) {
            served.push(rest.trim().parse().expect("serving pid"));
        } else if let Some((pid, summary)) = line
            .split_once(": pid ")
            .and_then(|(_, r)| r.split_once(" exited ("))
        {
            let pid: u32 = pid.parse().expect("exited pid");
            assert!(served.contains(&pid), "pid {pid} exited unserved:\n{log}");
            exited.push(pid);
            answered += summary_count(summary, "answered");
        }
    }
    for pid in &served {
        let exits = exited.iter().filter(|p| *p == pid).count();
        assert_eq!(exits, 1, "pid {pid} must exit exactly once:\n{log}");
    }
    assert_eq!(answered, 4, "answered counts sum to the asks:\n{log}");
}

/// The value of `field` in a logged `ServeSummary { .. }`.
fn summary_count(summary: &str, field: &str) -> usize {
    let start = summary.find(&format!("{field}: ")).expect("summary field") + field.len() + 2;
    let digits: String = summary[start..]
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    digits.parse().expect("summary count")
}

#[test]
fn ask_names_an_unknown_instance() {
    let env = Env::new();
    let out = env
        .ta()
        .args(["ask", "nosuch", "hi"])
        .output()
        .expect("run");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success());
    assert!(
        stderr.contains("unknown assistant instance `nosuch`"),
        "{stderr}"
    );
    assert!(!env.dir().join("trusty-agents-nosuch.sock").exists());
}

fn wait_exit(child: &mut std::process::Child) -> std::process::ExitStatus {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(status) = child.try_wait().expect("try_wait") {
            return status;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            panic!("daemon did not exit after its last connection closed");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The pids a daemon log says served, and the pids it says exited, in order.
fn served_and_exited(log: &str) -> (Vec<u32>, Vec<u32>) {
    let (mut served, mut exited) = (Vec::new(), Vec::new());
    for line in log.lines() {
        if let Some((_, rest)) = line.split_once(" as pid ") {
            served.push(rest.trim().parse().expect("serving pid"));
        } else if let Some((pid, _)) = line
            .split_once(": pid ")
            .and_then(|(_, r)| r.split_once(" exited ("))
        {
            exited.push(pid.parse().expect("exited pid"));
        }
    }
    (served, exited)
}

/// The questions in a raw turn log, in order.
fn questions(log: &str) -> Vec<String> {
    log.lines()
        .map(|line| {
            let v: serde_json::Value = serde_json::from_str(line).expect("turn record");
            v["question"].as_str().expect("question").to_owned()
        })
        .collect()
}

/// #12453 (AC2): an MCP turn lands after a CLI turn in the same log, served
/// by a second daemon started after the first one's idle exit.
#[test]
fn mcp_chat_continues_the_cli_instances_turn_log() {
    let env = Env::new();
    assert_answered(&env.ask("first turn via CLI"));
    env.wait_idle();
    let reply = env.mcp_chat("e2e", "second turn via MCP");
    assert_eq!(reply["result"]["isError"], false, "{reply}");
    assert_eq!(reply["result"]["content"][0]["text"], ECHO_ANSWER);
    env.wait_idle();
    assert_eq!(
        questions(&env.turn_log_of("e2e")),
        ["first turn via CLI", "second turn via MCP"]
    );
    let log = env.log();
    let (served, exited) = served_and_exited(&log);
    assert_eq!(served.len(), 2, "one daemon per turn:\n{log}");
    assert_ne!(served[0], served[1], "a second daemon served MCP:\n{log}");
    for pid in &served {
        let exits = exited.iter().filter(|p| *p == pid).count();
        assert_eq!(exits, 1, "pid {pid} must exit exactly once:\n{log}");
    }
}

/// #12453 (AC4): an MCP `chat` turn to one instance never reaches another
/// instance's turn log, and leaves the other log byte-for-byte unchanged.
#[test]
fn mcp_chat_keeps_each_instances_turns_apart() {
    let env = Env::with_instances(&["e2e", "other"]);
    assert_answered(&env.ask("alpha fact ALPHA-7731"));
    env.wait_idle();
    let alpha_before = env.turn_log_of("e2e");
    assert_eq!(questions(&alpha_before), ["alpha fact ALPHA-7731"]);

    let reply = env.mcp_chat("other", "beta question BETA-2208");
    assert_eq!(reply["result"]["isError"], false, "{reply}");
    env.wait_idle_of("other");

    let beta = env.turn_log_of("other");
    assert_eq!(questions(&beta), ["beta question BETA-2208"]);
    assert!(!beta.contains("ALPHA-7731"), "B saw A's turn: {beta}");
    let alpha_after = env.turn_log_of("e2e");
    assert_eq!(alpha_after, alpha_before, "A's log is unchanged");
    assert!(!alpha_after.contains("BETA-2208"), "A got B's turn");
}

/// #12453: a bad MCP `chat` call fails soft and starts no turn — no daemon
/// log, no turn-log line, and an escaping instance id creates nothing under
/// the (temporary) home.
#[test]
fn mcp_chat_rejects_bad_arguments_without_a_turn() {
    let env = Env::new();
    let cases = [
        serde_json::json!({ "instance": "../x", "question": "hi" }),
        serde_json::json!({ "instance": "e2e", "question": "  \n " }),
        serde_json::json!({ "instance": "e2e", "question": "hi", "extra": 1 }),
    ];
    for arguments in cases {
        let reply = env.mcp_chat_args(arguments.clone());
        let result = &reply["result"];
        assert_eq!(result["isError"], true, "{arguments}: {reply}");
        assert!(
            !result["content"][0]["text"]
                .as_str()
                .unwrap_or("")
                .is_empty(),
            "{arguments}: the error names its cause"
        );
    }
    assert!(
        !env.home.path().join("x").exists(),
        "`../x` created nothing"
    );
    assert_eq!(env.turn_log_of("e2e"), "", "no turn was written");
    assert!(
        env.log().is_empty(),
        "no daemon was started:\n{}",
        env.log()
    );
}

/// #12453 M23: `post_decision` lands in one origin-labelled thread file per
/// key, through the daemon; a repeat of the key returns the stored reply and
/// adds no turn, and ask-turns.jsonl gets no line.
#[test]
fn mcp_post_decision_makes_one_thread_per_key() {
    let env = Env::new();
    let args = serde_json::json!({
        "origin": "architect", "instance": "e2e", "key": "decision-7",
        "decision": "Unblock the release train."
    });
    let first = env.mcp_call("post_decision", args.clone());
    assert_eq!(first["result"]["isError"], false, "{first}");
    assert_eq!(first["result"]["content"][0]["text"], ECHO_ANSWER);
    env.wait_idle();
    let second = env.mcp_call("post_decision", args);
    assert_eq!(second["result"]["content"], first["result"]["content"]);
    env.wait_idle();

    let threads = env.home.path().join("trusty-agents/e2e/stores/threads");
    let files: Vec<_> = std::fs::read_dir(&threads)
        .expect("threads dir")
        .map(|e| e.expect("entry").path())
        .collect();
    assert_eq!(files.len(), 1, "one key, one thread: {files:?}");
    let name = files[0].file_name().unwrap().to_string_lossy().into_owned();
    assert!(
        name.starts_with("thr_") && name.len() == "thr_".len() + 16 + ".json".len(),
        "{name}"
    );
    let thread: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&files[0]).expect("thread")).expect("json");
    assert_eq!(thread["origin"], "architect", "{thread}");
    assert_eq!(thread["assistant"], "e2e", "{thread}");
    assert_eq!(
        thread["turns"].as_array().map(Vec::len),
        Some(1),
        "{thread}"
    );
    assert_eq!(thread["turns"][0]["state"], "done", "{thread}");
    assert_eq!(env.turn_log_of("e2e"), "", "no ask-turns.jsonl line");

    // A bad origin is refused before anything is written.
    let refused = env.mcp_call(
        "post_decision",
        serde_json::json!({"origin": "owner", "instance": "e2e", "key": "k", "decision": "d"}),
    );
    assert_eq!(refused["result"]["isError"], true, "{refused}");
    assert_eq!(std::fs::read_dir(&threads).expect("threads dir").count(), 1);
}

/// The `request_index` of every line in the usage log at `path`.
fn usage_indexes(path: &std::path::Path) -> Vec<u64> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(|l| {
            let v: serde_json::Value = serde_json::from_str(l).expect("usage line");
            assert!(v["cache_read_tokens"].is_u64(), "{l}");
            v["request_index"].as_u64().expect("request_index")
        })
        .collect()
}

/// #12518: on a cold start, `TA_ASK_USAGE_LOG` (relative to the client's
/// working directory) reaches the daemon it spawns; stdout is still only the
/// answer.
#[test]
fn a_cold_ask_writes_its_usage_where_the_client_says() {
    let env = Env::new();
    let out = env
        .ta()
        .env("TA_ASK_USAGE_LOG", "usage.jsonl")
        .args(["ask", "e2e", "hello there"])
        .output()
        .expect("run ta ask");
    assert_answered(&out);
    env.wait_idle();
    let indexes = usage_indexes(&env.home.path().join("usage.jsonl"));
    assert!(!indexes.is_empty(), "no usage line written");
    assert_eq!(indexes, (0..indexes.len() as u64).collect::<Vec<_>>());
}

/// #12518: a daemon started without the variable still logs an ask whose
/// client sets it, and an ask without it adds no line.
#[test]
fn a_running_daemon_logs_usage_only_for_asks_that_ask_for_it() {
    let env = Env::new();
    let mut daemon = env
        .ta()
        .args(["ask-daemon", "e2e"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn daemon");
    let mut ready = String::new();
    BufReader::new(daemon.stdout.take().expect("stdout"))
        .read_line(&mut ready)
        .expect("ready line");
    assert_eq!(ready.trim(), "ready");
    let hold = UnixStream::connect(env.socket()).expect("hold");
    drop(daemon.stdin.take());

    let usage = env.data.path().join("usage.jsonl");
    let out = env
        .ta()
        .env("TA_ASK_USAGE_LOG", &usage)
        .args(["ask", "e2e", "first"])
        .output()
        .expect("run ta ask");
    assert_answered(&out);
    let after_first = usage_indexes(&usage).len();
    assert!(after_first > 0, "the warm daemon wrote no usage line");
    assert_answered(&env.ask("second"));
    assert_eq!(usage_indexes(&usage).len(), after_first);

    drop(hold);
    assert!(wait_exit(&mut daemon).success());
}
