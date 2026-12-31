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
            panic!("daemon did not exit within 30 s");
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

// ─── #12453 item 2: persistent identity and the user-confirmed stop ─────────

impl Env {
    /// The home directory of instance `id`.
    fn home_of(&self, id: &str) -> PathBuf {
        self.home.path().join("trusty-agents").join(id)
    }

    /// Run `ta <args>` to completion.
    fn run(&self, args: &[&str]) -> Output {
        self.ta()
            .args(args)
            .stdin(Stdio::null())
            .output()
            .expect("run ta")
    }

    /// `ta stop <id>`: the nonce it printed.
    fn stop_nonce(&self, id: &str) -> String {
        let out = self.run(&["stop", id]);
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        assert!(out.status.success(), "ta stop {id}: {out:?}");
        stdout
            .split("--confirm ")
            .nth(1)
            .and_then(|rest| rest.split_whitespace().next())
            .unwrap_or_else(|| panic!("no nonce in: {stdout}"))
            .to_owned()
    }

    /// Start `ta ask-daemon <id>` holding its stdin; returns once it is ready.
    fn held_daemon(&self, id: &str) -> std::process::Child {
        let log =
            std::fs::File::create(self.data.path().join(format!("{id}-held.log"))).expect("log");
        let mut daemon = self
            .ta()
            .args(["ask-daemon", id])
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
        daemon
    }
}

/// Every path under `root` with its bytes (`None` for a directory).
fn tree(root: &std::path::Path) -> std::collections::BTreeMap<PathBuf, Option<Vec<u8>>> {
    let mut out = std::collections::BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).expect("read_dir") {
            let path = entry.expect("entry").path();
            let rel = path.strip_prefix(root).expect("under root").to_path_buf();
            if path.is_dir() {
                out.insert(rel, None);
                stack.push(path);
            } else {
                out.insert(rel, Some(std::fs::read(&path).expect("read")));
            }
        }
    }
    out
}

fn refused_as_stopped(out: &Output, what: &str) {
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{what} must fail; stderr: {stderr}");
    assert!(stderr.contains("is stopped"), "{what}: {stderr}");
}

/// Why: criterion 1 — goals and commitments survive a daemon's idle exit and
/// a fresh daemon; the agenda file is never rewritten by an ask. (The model
/// request is checked in process by `agenda_reaches_the_model_after_an_idle_exit`.)
#[test]
fn agenda_survives_idle_exit() {
    let env = Env::new();
    let add = env.run(&["agenda", "e2e", "add", "goal", "GOAL-SURVIVES-1"]);
    assert!(add.status.success(), "{add:?}");
    let add = env.run(&[
        "agenda",
        "e2e",
        "add",
        "commitment",
        "COMMIT-2",
        "--due",
        "2026-12-24",
    ]);
    assert!(add.status.success(), "{add:?}");
    let agenda = env.home_of("e2e").join("stores/agenda.json");
    let before = std::fs::read(&agenda).expect("agenda written");
    for question in ["first", "second"] {
        assert_answered(&env.ask(question));
        env.wait_idle();
    }
    let (served, _) = served_and_exited(&env.log());
    assert_eq!(served.len(), 2, "two daemon lifetimes");
    assert_eq!(
        std::fs::read(&agenda).unwrap(),
        before,
        "an ask never rewrites it"
    );
    let list = env.run(&["agenda", "e2e", "list"]);
    let stdout = String::from_utf8_lossy(&list.stdout);
    assert!(stdout.contains("1. goal: GOAL-SURVIVES-1"), "{stdout}");
    assert!(
        stdout.contains("2. commitment: COMMIT-2 (due 2026-12-24)"),
        "{stdout}"
    );
}

/// Why: criterion 1 — a daemon SIGKILLed mid-ask loses nothing and appends
/// no turn. The daemon starts first (its MCP set reads `config.toml` before
/// `ready`); `config.toml` then becomes a FIFO, so the ask blocks inside the
/// engine (after the request, before any state is read or written) until killed.
#[test]
fn sigkill_mid_ask_keeps_state() {
    use std::os::unix::fs::OpenOptionsExt;
    let env = Env::new();
    assert_answered(&env.ask("before the crash"));
    env.wait_idle();
    let home = env.home_of("e2e");
    let add = env.run(&["agenda", "e2e", "add", "goal", "GOAL-KEPT"]);
    assert!(add.status.success(), "{add:?}");
    let ledger = home.join("stores/handoffs.jsonl");
    std::fs::write(
        &ledger,
        "{\"kind\":\"intent\",\"v\":1,\"key\":\"k1\",\"at\":\"2026-12-01T00:00:00Z\",\
         \"target\":\"tc\",\"task\":\"PENDING-TASK\"}\n",
    )
    .expect("ledger");
    let files = [
        "stores/agenda.json",
        "stores/handoffs.jsonl",
        "stores/ask-turns.jsonl",
    ];
    let before: Vec<Vec<u8>> = files
        .iter()
        .map(|f| std::fs::read(home.join(f)).unwrap())
        .collect();

    // #12453: a daemon started on demand blocks on a FIFO `config.toml` before
    // it is ready, so start it first and make the FIFO afterwards.
    let mut daemon = env.held_daemon("e2e");
    let fifo = home.join("config.toml");
    let c_path = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
    // SAFETY: a valid NUL-terminated path and a plain mode.
    assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0, "mkfifo");
    let client = env
        .ta()
        .args(["ask", "e2e", "mid ask"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn ta ask");
    // The daemon is mid-ask once it holds the FIFO open for reading.
    let deadline = Instant::now() + Duration::from_secs(30);
    let writer = loop {
        match std::fs::OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&fifo)
        {
            Ok(writer) => break writer,
            Err(_) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => panic!("the daemon never reached the ask: {e}; log:\n{}", env.log()),
        }
    };
    let pid = daemon.id();
    // SAFETY: plain integers; `pid` is the daemon this test started.
    assert_eq!(unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) }, 0);
    daemon.wait().expect("reap the killed daemon");
    let out = client.wait_with_output().expect("client exit");
    assert!(!out.status.success(), "the killed ask has no answer");
    drop(writer);
    std::fs::remove_file(&fifo).expect("remove fifo");

    for (file, bytes) in files.iter().zip(&before) {
        assert_eq!(
            &std::fs::read(home.join(file)).unwrap(),
            bytes,
            "{file} intact"
        );
    }
    // The instance still works: a new daemon takes over the stale socket.
    assert_answered(&env.ask("after the crash"));
    assert_eq!(asked(&env), ["before the crash", "after the crash"]);
    // The killed daemon never logs an exit, so `wait_idle` cannot apply;
    // wait for the new daemon's idle exit by its socket.
    let deadline = Instant::now() + Duration::from_secs(30);
    while env.socket().exists() {
        assert!(
            Instant::now() < deadline,
            "daemon did not exit; log:\n{}",
            env.log()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Why: #13116 — a SIGTERM'd daemon exits non-zero (143) so a LaunchAgent
/// with `KeepAlive {SuccessfulExit=false}` brings it back. The signal goes
/// only to the child this test spawned.
/// Test: itself.
#[test]
fn a_signalled_daemon_exits_143() {
    let env = Env::new();
    let mut daemon = env.held_daemon("e2e");
    let pid = daemon.id().to_string();
    let sent = Command::new("kill")
        .args(["-TERM", &pid])
        .status()
        .expect("kill");
    assert!(sent.success());
    let status = wait_exit(&mut daemon);
    assert_eq!(status.code(), Some(143), "{status:?}");
    assert!(!env.socket().exists(), "socket removed on shutdown");
}

/// Why: #13116 — a stop marker that cannot be parsed still refuses (nothing
/// bound, reason on stderr) but is not a recorded stop, so the daemon exits
/// non-zero and launchd retries.
/// Test: itself.
#[test]
fn a_corrupt_stop_marker_refuses_and_exits_non_zero() {
    let env = Env::new();
    std::fs::write(env.home_of("e2e").join("stopped.json"), b"not json").expect("marker");
    let out = env.run(&["ask-daemon", "e2e"]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(stderr.contains("is stopped"), "{stderr}");
    assert!(stderr.contains("unreadable"), "{stderr}");
    assert!(out.stdout.is_empty(), "no readiness line");
    assert!(!env.socket().exists(), "no daemon bound");
}

/// Why: #12745 — under `KeepAlive {SuccessfulExit=false}` a start that fails
/// (here a corrupt stop marker, exit 1) restarts every 30 s and appends to the
/// LaunchAgent's `StandardErrorPath` each time. Each start opens the log
/// afresh, as launchd does; the first finds it past the 8 MiB cap and rotates
/// it, so the old log moves to `.1` intact and later starts write to a fresh
/// live log. Pre-fix no `.1` exists and the live log keeps the seed.
/// Test: itself.
#[test]
fn a_daemon_start_rotates_an_oversized_launchd_log() {
    let env = Env::new();
    std::fs::write(env.home_of("e2e").join("stopped.json"), b"not json").expect("marker");
    let dir = env.home.path().join("Library/Logs/trusty-assistants");
    std::fs::create_dir_all(&dir).expect("log dir");
    let path = dir.join("ask-daemon-e2e.log");
    let seed = vec![b'o'; 8 * 1024 * 1024 + 1];
    std::fs::write(&path, &seed).expect("seed log");
    for start in 0..3 {
        let log = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .expect("open log");
        let out = env
            .ta()
            .args(["ask-daemon", "e2e"])
            .stdin(Stdio::null())
            .stderr(log)
            .output()
            .expect("run ta ask-daemon");
        assert_eq!(out.status.code(), Some(1), "start {start}: {out:?}");
    }
    let rotated = std::fs::read(dir.join("ask-daemon-e2e.log.1")).expect(".1 exists");
    assert!(rotated == seed, ".1 is the old log, byte for byte");
    let live = std::fs::read_to_string(&path).expect("live log");
    assert!(
        live.len() < 64 * 1024,
        "live log is small: {} bytes",
        live.len()
    );
    assert!(
        live.matches("is stopped").count() >= 3,
        "every start wrote to the fresh live log:\n{live}"
    );
    assert!(
        !dir.join("ask-daemon-e2e.log.2").exists(),
        "one rotation only"
    );
}

/// Why: #13116 — idle (stdin released) and busy (a second daemon on a served
/// socket) stay terminal: exit 0, so launchd does not respawn them.
/// Test: itself.
#[test]
fn a_busy_or_idle_daemon_exits_0() {
    let env = Env::new();
    let mut first = env.held_daemon("e2e");
    let busy = env.run(&["ask-daemon", "e2e"]);
    assert!(busy.status.success(), "busy exits 0: {busy:?}");
    assert_eq!(String::from_utf8_lossy(&busy.stdout).trim(), "busy");
    drop(first.stdin.take());
    let status = wait_exit(&mut first);
    assert_eq!(status.code(), Some(0), "idle exits 0: {status:?}");
}

/// Why: criterion 2 and 3 — the two-step stop, the SIGTERM to a daemon
/// already running, then a refusal with the reason from every entry point
/// (CLI ask, MCP chat, `ask-daemon`, handoff and resolve), `list` marking
/// it, and nothing written to the turn log.
#[test]
fn stopped_stays_stopped() {
    let env = Env::new();
    assert_answered(&env.ask("before the stop"));
    env.wait_idle();
    let home = env.home_of("e2e");
    let mut daemon = env.held_daemon("e2e");
    let nonce = env.stop_nonce("e2e");
    assert!(
        !home.join("stopped.json").exists(),
        "step one stops nothing"
    );
    assert_answered(&env.ask("between the steps"));
    let confirm = env.run(&["stop", "e2e", "--confirm", &nonce]);
    let stdout = String::from_utf8_lossy(&confirm.stdout);
    assert!(confirm.status.success(), "{confirm:?}");
    assert!(
        stdout.contains(&format!(
            "sent SIGTERM to its ask daemon (pid {})",
            daemon.id()
        )),
        "{stdout}"
    );
    wait_exit(&mut daemon);
    assert!(home.join("stopped.json").exists());
    let turns = env.turn_log_of("e2e");

    refused_as_stopped(&env.ask("after the stop"), "ta ask");
    let reply = env.mcp_chat("e2e", "after the stop");
    assert_eq!(reply["result"]["isError"], true, "{reply}");
    let text = reply["result"]["content"][0]["text"].as_str().unwrap_or("");
    assert!(text.contains("is stopped"), "{reply}");
    // #13116: a stopped daemon exits 0 (launchd leaves it down), with the
    // refusal on stderr; the other entry points keep failing.
    let start = env.run(&["ask-daemon", "e2e"]);
    assert!(start.status.success(), "stopped daemon exits 0: {start:?}");
    let stderr = String::from_utf8_lossy(&start.stderr);
    assert!(stderr.contains("is stopped"), "ta ask-daemon: {stderr}");
    assert!(start.stdout.is_empty(), "no readiness line");
    assert!(!env.socket().exists(), "no daemon bound");
    refused_as_stopped(
        &env.run(&["handoff", "e2e", "--to", "tc", "work"]),
        "ta handoff",
    );
    refused_as_stopped(
        &env.run(&["handoff", "e2e", "--resolve", "k1"]),
        "ta handoff --resolve",
    );
    refused_as_stopped(
        &env.run(&["agenda", "e2e", "add", "goal", "x"]),
        "ta agenda add",
    );
    let list = env.run(&["list"]);
    assert_eq!(String::from_utf8_lossy(&list.stdout), "e2e (stopped)\n");
    let again = env.run(&["stop", "e2e"]);
    assert!(String::from_utf8_lossy(&again.stdout).contains("already stopped"));
    assert_eq!(env.turn_log_of("e2e"), turns, "no turn after the stop");
    assert!(
        !env.home
            .path()
            .join("trusty-agents/e2e/stores/handoffs.jsonl")
            .exists()
    );
}

/// Why: criterion 3 — stopping one instance leaves another answering, and one
/// instance's nonce cannot stop another.
#[test]
fn isolation_two_assistants() {
    let env = Env::with_instances(&["e2e", "other"]);
    assert!(
        env.run(&["agenda", "e2e", "add", "goal", "ALPHA-GOAL"])
            .status
            .success()
    );
    let alpha = env.stop_nonce("e2e");
    env.stop_nonce("other");
    let other_home = env.home_of("other");
    let before = tree(&other_home);
    let cross = env.run(&["stop", "other", "--confirm", &alpha]);
    assert!(!cross.status.success(), "{cross:?}");
    assert_eq!(tree(&other_home), before, "B's home is byte-identical");
    assert!(
        env.run(&["stop", "e2e", "--confirm", &alpha])
            .status
            .success()
    );

    let out = env
        .ta()
        .args(["ask", "other", "still here?"])
        .output()
        .expect("ask");
    assert_answered(&out);
    env.wait_idle_of("other");
    refused_as_stopped(&env.ask("and you?"), "ta ask e2e");
    let list = env.run(&["list"]);
    assert_eq!(
        String::from_utf8_lossy(&list.stdout),
        "e2e (stopped)\nother\n"
    );
    let agenda = env.run(&["agenda", "other", "list"]);
    let stdout = String::from_utf8_lossy(&agenda.stdout);
    assert!(!stdout.contains("ALPHA-GOAL"), "{stdout}");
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

// ─── #13064: `ta status`, the build each running daemon reports ─────────────

/// `<version> <commit mark> <commit date>` from `ta --version`'s banner,
/// `trusty-assistants v<version> (<mark>, <date>)`.
fn banner_build(env: &Env) -> String {
    let out = env.run(&["--version"]);
    let banner = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    let (_, rest) = banner.split_once(" v").expect("version in banner");
    let (version, inner) = rest.split_once(" (").expect("provenance in banner");
    let (mark, date) = inner
        .trim_end_matches(')')
        .split_once(", ")
        .expect("mark and date");
    format!("v{version} {mark} {date}")
}

/// Why: #13064 AC1 and AC3 — each running daemon reports the build that
/// `ta --version` of the same binary prints; an instance not running is left
/// out, or shown as `-` with `--all`.
#[test]
fn status_lists_running_daemons_with_their_build() {
    let env = Env::with_instances(&["e2e", "idle", "other"]);
    let mut first = env.held_daemon("e2e");
    let mut second = env.held_daemon("other");
    let build = banner_build(&env);

    let out = env.run(&["status"]);
    assert!(out.status.success(), "{out:?}");
    let expected = format!(
        "e2e pid {} {build}\nother pid {} {build}\n",
        first.id(),
        second.id()
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), expected);
    let all = env.run(&["status", "--all"]);
    assert!(all.status.success(), "{all:?}");
    let expected_all = format!(
        "e2e pid {} {build}\nidle -\nother pid {} {build}\n",
        first.id(),
        second.id()
    );
    assert_eq!(String::from_utf8_lossy(&all.stdout), expected_all);
    let one = env.run(&["status", "other"]);
    assert_eq!(
        String::from_utf8_lossy(&one.stdout),
        format!("other pid {} {build}\n", second.id())
    );

    // Releasing each daemon lets it exit idle; no ask ran.
    drop(first.stdin.take());
    drop(second.stdin.take());
    assert!(wait_exit(&mut first).success());
    assert!(wait_exit(&mut second).success());
    assert_eq!(env.turn_log_of("e2e"), "");
    assert_eq!(env.turn_log_of("other"), "");
}

/// Why: #13064 — with no daemon running, `ta status` says so on stderr and
/// exits 1; it starts no daemon. An unknown instance is refused by name.
#[test]
fn status_without_a_running_daemon_fails_with_a_message() {
    let env = Env::new();
    let one = env.run(&["status", "e2e"]);
    assert_eq!(one.status.code(), Some(1), "{one:?}");
    assert!(one.stdout.is_empty(), "{one:?}");
    let stderr = String::from_utf8_lossy(&one.stderr);
    assert!(
        stderr.contains("no ask daemon is running for `e2e`"),
        "{stderr}"
    );
    assert!(stderr.contains("trusty-agents-e2e.sock"), "{stderr}");

    let all = env.run(&["status"]);
    assert_eq!(all.status.code(), Some(1), "{all:?}");
    let stderr = String::from_utf8_lossy(&all.stderr);
    assert!(
        stderr.contains("no ask daemon is running for any of 1 instance(s)"),
        "{stderr}"
    );

    let unknown = env.run(&["status", "nosuch"]);
    assert_eq!(unknown.status.code(), Some(1), "{unknown:?}");
    let stderr = String::from_utf8_lossy(&unknown.stderr);
    assert!(
        stderr.contains("unknown assistant instance `nosuch`"),
        "{stderr}"
    );
    assert!(!env.socket().exists(), "no daemon was started");
    assert!(env.log().is_empty(), "no daemon log: {}", env.log());
}

/// #14124: the words every refusal of the relay-only instance carries.
const RELAY_ONLY: &str = "reached only through the Architect relay";

/// #14124: `text` is the relay refusal and repeats neither a path nor `asked`;
/// instance `architect` got no daemon, socket, turn or thread file.
fn assert_relay_refusal(env: &Env, text: &str, asked: &str) {
    assert!(text.contains(RELAY_ONLY), "{text}");
    assert!(text.contains("Architect chat"), "names the way in: {text}");
    for dir in [env.home.path(), env.data.path()] {
        let dir = dir.display().to_string();
        assert!(!text.contains(&dir), "a path leaked: {text}");
    }
    assert!(!text.contains(asked), "the question leaked: {text}");
    assert_eq!(env.log_of("architect"), "", "a daemon was started");
    assert!(!env.socket_of("architect").exists(), "a socket was bound");
    assert_eq!(env.turn_log_of("architect"), "", "a turn was logged");
    let threads = env.home_of("architect").join("stores/threads");
    assert!(!threads.exists(), "a thread file was written");
}

/// Why: #14124 criteria 1 and 3 — `ta ask architect` is refused before a
/// daemon starts, even with an unreadable config; the instance stays listed.
/// Test: itself.
#[test]
fn ta_ask_refuses_the_relay_only_instance_before_a_daemon_starts() {
    let env = Env::with_instances(&["architect", "e2e"]);
    std::fs::write(env.home_of("architect").join("config.toml"), "not = [toml").expect("config");
    for question in ["marker question", "/code marker question"] {
        let out = env.run(&["ask", "architect", question]);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{question} must fail: {out:?}");
        assert!(out.stdout.is_empty(), "no answer: {out:?}");
        assert_relay_refusal(&env, &stderr, "marker question");
    }
    let list = env.run(&["list"]);
    assert_eq!(String::from_utf8_lossy(&list.stdout), "architect\ne2e\n");
}

/// Why: #14124 — MCP `chat` compares the validated id, so a padded one is
/// refused too.
/// Test: itself.
#[test]
fn mcp_chat_refuses_the_relay_only_instance() {
    let env = Env::with_instances(&["architect"]);
    for id in ["architect", " architect "] {
        let reply = env.mcp_chat(id, "marker question");
        assert_eq!(reply["result"]["isError"], true, "{reply}");
        let text = reply["result"]["content"][0]["text"].as_str().unwrap_or("");
        assert_relay_refusal(&env, text, "marker question");
    }
}

/// Why: #14124 — a scheduled post to `architect` settles failed with the
/// refusal and starts nothing; another instance's plan still runs.
/// Test: itself.
#[test]
fn a_due_plan_of_the_relay_only_instance_fails_with_the_refusal() {
    let env = Env::with_instances(&["architect", "e2e"]);
    let slot = chrono::Utc::now() - chrono::TimeDelta::minutes(5);
    for (id, plan) in [("architect", "aaaaaaaaaaaa"), ("e2e", "bbbbbbbbbbbb")] {
        let record = serde_json::json!({
            "kind": "created", "v": 1, "id": plan, "at": "2026-01-01T00:00:00Z",
            "assistant": id, "title": "t", "instruction": "marker question",
            "rule": {"kind": "once", "at": slot.format("%Y-%m-%dT%H:%M").to_string()},
            "tz": "UTC", "next_run": slot.format("%Y-%m-%dT%H:%M:00Z").to_string(),
        });
        let stores = env.home_of(id).join("stores");
        std::fs::create_dir_all(&stores).expect("stores");
        std::fs::write(stores.join("plans.jsonl"), format!("{record}\n")).expect("seed");
    }
    let out = env.run(&["plan", "tick", "--json"]);
    assert!(out.status.success(), "{out:?}");
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).expect("one report");
    env.wait_idle_of("e2e");
    let run_of = |id: &str| {
        let runs = report["runs"].as_array().expect("runs");
        runs.iter()
            .find(|r| r["assistant"] == id)
            .unwrap_or_else(|| panic!("no run of {id}: {report}"))
            .clone()
    };
    assert_eq!(run_of("e2e")["state"], "done", "{report}");
    let refused = run_of("architect");
    assert_eq!(refused["state"], "failed", "{report}");
    let error = refused["error"].as_str().unwrap_or("");
    assert_relay_refusal(&env, error, "marker question");
}

/// An agent config for `id` declaring `aws_profile = "missing-14745"`, a
/// Bedrock `[ask] model` in its home, and fake AWS files that define only
/// `other`; returns the `(AWS_CONFIG_FILE, AWS_SHARED_CREDENTIALS_FILE)` paths.
fn declare_undefined_profile(env: &Env, id: &str) -> (PathBuf, PathBuf) {
    let agents = env.home.path().join(".trusty-agents/agents");
    std::fs::create_dir_all(&agents).expect("agent dir");
    std::fs::write(
        agents.join(format!("{id}.toml")),
        format!(
            "[agent]\nname = \"{id}\"\nrole = \"assistant\"\n\
             model = \"bedrock/us.anthropic.claude-sonnet-4-6\"\ndescription = \"test\"\n\n\
             [llm]\ntemperature = 0.0\nmax_tokens = 1024\naws_profile = \"missing-14745\"\n\n\
             [system_prompt]\ncontent = \"You are {id}.\"\n"
        ),
    )
    .expect("agent config");
    std::fs::write(
        env.home_of(id).join("config.toml"),
        format!("id = \"{id}\"\n\n[ask]\nmodel = \"bedrock/us.anthropic.claude-sonnet-4-6\"\n"),
    )
    .expect("home config");
    let aws = env.home.path().join("aws-14745");
    std::fs::create_dir_all(&aws).expect("aws dir");
    let config = aws.join("config");
    let credentials = aws.join("credentials");
    std::fs::write(&config, "[profile other]\nregion = us-east-1\n").expect("aws config");
    std::fs::write(
        &credentials,
        "[other]\naws_access_key_id = AKIAFAKEOTHER0014745\naws_secret_access_key = fake\n",
    )
    .expect("aws credentials");
    (config, credentials)
}

/// Why: #14745 — a declared AWS profile the AWS files do not define fails the
/// daemon's start: non-zero exit, no `ready`, nothing bound, and the profile
/// named on stderr. The live client (no `TCODE_MOCK_LLM`) with fake AWS files
/// in a temp dir; nothing calls AWS. Fails on 1a25e4dd0b, which printed
/// `ready` and served.
/// Test: itself.
#[test]
fn a_declared_aws_profile_that_is_not_defined_fails_the_start() {
    let env = Env::new();
    let (config, credentials) = declare_undefined_profile(&env, "e2e");
    let out = env
        .ta()
        .env_remove("TCODE_MOCK_LLM")
        .env("AWS_CONFIG_FILE", &config)
        .env("AWS_SHARED_CREDENTIALS_FILE", &credentials)
        .args(["ask-daemon", "e2e"])
        .stdin(Stdio::null())
        .output()
        .expect("run ask-daemon");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "the start must fail: {out:?}");
    assert!(!stdout.contains("ready"), "no readiness line: {stdout}");
    assert!(
        stderr.contains("missing-14745"),
        "the profile is named: {stderr}"
    );
    assert!(!env.socket().exists(), "nothing bound");
}
