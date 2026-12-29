//! #14516 criterion 10: one owning Codex thread per task, moved only by the
//! Architect, through real `trusty-architect-mcp` processes in a private
//! temporary checkout.
//!
//! Every call is a process of its own, so each answer is one after a restart.
//! `CODEX_PUSH_CMD` is a shell stub that logs each call; the real `codex` never
//! runs. All task ids, thread ids and texts are made up.

use std::fs;
use std::io::Write;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use trusty_architect::inbox::cursor::{Inbox, Message};
use trusty_architect::inbox::escalate::{SummarySync, inject_block};

const BIN: &str = env!("CARGO_BIN_EXE_trusty-architect-mcp");
const A: &str = "00000000-0000-4000-8000-00000000000a";
const B: &str = "00000000-0000-4000-8000-00000000000b";
const C: &str = "00000000-0000-4000-8000-00000000000c";
const TASK: &str = "zz-T0x@0101";
const TASK2: &str = "zz-T0y@0101";
const SINCE: &str = "2026-01-01";
const DUE: &str = "2026-01-02T06:00:00Z";
const OWNERS: &str = "codex-owners.json";
const MISSED: &str = "codex-missed-runs.jsonl";
const THREADS: &str = "codex-threads.jsonl";
const ACKS: &str = "codex-acks.jsonl";
const RECEIPT: &str = "Received, the work has started.";
const TEXT: &str = "The change is merged and released.";

struct NoSync;

impl SummarySync for NoSync {
    fn sync(&self, _: Option<&str>, _: usize, _: Option<&Message>, _: f64) -> Option<String> {
        None
    }
}

struct Rig {
    dir: tempfile::TempDir,
}

/// Exit code, stdout and stderr of one command.
type Ran = (i32, String, String);

fn ran(o: Output) -> Ran {
    let s = |b: Vec<u8>| String::from_utf8(b).unwrap();
    (o.status.code().unwrap_or(-1), s(o.stdout), s(o.stderr))
}

/// What a command prints that ends well.
fn good(line: &str) -> Ran {
    (0, format!("{line}\n"), String::new())
}

fn owned(task: &str, thread: &str, generation: i64, since: &str) -> String {
    format!("{task}: owner {thread}, generation {generation}, since {since}")
}

impl Rig {
    /// A checkout with the switch on and a queue stub that exits 0.
    fn new() -> Self {
        let rig = Self {
            dir: tempfile::tempdir().unwrap(),
        };
        fs::create_dir_all(rig.path("")).unwrap();
        fs::write(rig.path("codex-push.on"), "").unwrap();
        rig.stub("exit 0");
        rig
    }

    /// [`Rig::new`] with these threads recorded, as the server records them.
    fn with(threads: &[&str]) -> Self {
        let rig = Self::new();
        for t in threads {
            rig.ask(t);
        }
        rig
    }

    fn stub(&self, then: &str) {
        let log = self.dir.path().join("calls");
        let script = format!("printf '%s\\036' \"$*\" >> '{}'\n{then}\n", log.display());
        fs::write(self.dir.path().join("queue.sh"), script).unwrap();
    }

    /// Every logged queue call, in order.
    fn calls(&self) -> Vec<String> {
        fs::read_to_string(self.dir.path().join("calls"))
            .unwrap_or_default()
            .split_terminator('\u{1e}')
            .map(str::to_owned)
            .collect()
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join("inbox").join(name)
    }

    /// The file's text; empty when it does not exist.
    fn text(&self, name: &str) -> String {
        fs::read_to_string(self.path(name)).unwrap_or_default()
    }

    /// The file's inode and text: a replaced file has another inode.
    fn state(&self, name: &str) -> (u64, String) {
        let ino = fs::metadata(self.path(name)).map_or(0, |m| m.ino());
        (ino, self.text(name))
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new(BIN);
        let stub = self.dir.path().join("queue.sh");
        c.args(args)
            .current_dir(self.dir.path())
            .env("ARCHITECT_PROJECT_DIR", self.dir.path())
            .env_remove("ARCHITECT_INBOX_DIR")
            .env_remove("SUPERVISOR_INBOX_DIR")
            .env("CODEX_PUSH_CMD", format!("/bin/sh '{}'", stub.display()))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        c
    }

    fn run(&self, args: &[&str]) -> Ran {
        ran(self.command(args).stdin(Stdio::null()).output().unwrap())
    }

    /// Starts `serve` with one request in its stdin.
    fn start(&self, method: &str, params: &Value) -> Child {
        let req = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
        let mut child = self.command(&["serve"]).spawn().unwrap();
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(format!("{req}\n").as_bytes()).unwrap();
        child
    }

    /// The answer of one request.
    fn request(&self, method: &str, params: &Value) -> Value {
        answer(self.start(method, params))
    }

    /// One tool call of `thread`: the text and whether it is an error.
    fn tool(&self, name: &str, args: &Value, thread: Option<&str>) -> (String, bool) {
        result(&self.request("tools/call", &call(name, args, thread)))
    }

    /// A message of `thread` through the server, which records the thread: its id.
    fn ask(&self, thread: &str) -> String {
        let args = json!({"text": "please finish this", "sender": "codex"});
        let (said, is_error) = self.tool("architect_send", &args, Some(thread));
        assert!(!is_error, "{said}");
        said.strip_prefix("queued id=").unwrap()[..12].to_owned()
    }

    fn claim(&self, task: &str, thread: &str) -> (String, bool) {
        self.tool("architect_claim_task", &json!({"task": task}), Some(thread))
    }

    fn owner(&self, task: &str) -> Ran {
        self.run(&["owner", task])
    }

    fn import(&self, task: &str, thread: &str) -> Ran {
        self.run(&["import", task, thread, "--since", SINCE])
    }

    fn handoff(&self, task: &str, thread: &str, from: &str) -> Ran {
        self.run(&["handoff", task, thread, "--generation", from])
    }

    fn check(&self, task: &str, thread: &str, due: &str) -> Ran {
        self.run(&["run-check", task, "--thread", thread, "--due", due])
    }

    /// `reply`, which must store the text: its stdout.
    fn say(&self, mid: &str, body: &str, more: &[&str]) -> String {
        let (code, out, err) = self.run(&[&["reply", mid, body][..], more].concat());
        assert_eq!((code, err.as_str()), (0, ""), "{out}");
        assert!(self.text("mcp-replies.jsonl").contains(body));
        out
    }

    fn append(&self, name: &str, text: &str) {
        fs::write(self.path(name), self.text(name) + text).unwrap();
    }

    /// The recorded entry of `task`.
    fn entry(&self, task: &str) -> Value {
        let v: Value = serde_json::from_str(&self.text(OWNERS)).unwrap();
        v[task].clone()
    }

    /// The hook's block, without the unread part.
    fn hook(&self) -> String {
        let inbox = Inbox { dir: self.path("") };
        let block = inject_block(&inbox, 1_767_268_800.0, &NoSync).unwrap();
        let block = block.unwrap_or_default();
        let from = |head: &str| block.find(head).unwrap_or(block.len());
        block[from("CODEX REPLIES OWED").min(from("MISSED RUNS"))..].to_owned()
    }

    fn mode(&self, mode: u32) {
        fs::set_permissions(self.path(""), fs::Permissions::from_mode(mode)).unwrap();
    }
}

/// The params of a tool call.
fn call(name: &str, args: &Value, thread: Option<&str>) -> Value {
    let mut p = json!({"name": name, "arguments": args});
    if let Some(t) = thread {
        p["_meta"] = json!({"threadId": t});
    }
    p
}

/// The one line a `serve` answers, which must end well.
fn answer(child: Child) -> Value {
    let (code, out, err) = ran(child.wait_with_output().unwrap());
    assert_eq!((code, err.as_str()), (0, ""), "{out}");
    serde_json::from_str(&out).unwrap()
}

fn result(v: &Value) -> (String, bool) {
    let r = &v["result"];
    let text = r["content"][0]["text"].as_str().unwrap_or_default();
    (text.to_owned(), r["isError"].as_bool().unwrap_or(true))
}

/// Runs `f` while this process holds the lock every owner change needs.
fn with_lock(rig: &Rig, f: impl FnOnce()) {
    let file = fs::File::create(rig.path("codex-push.lock")).unwrap();
    let mut lock = fd_lock::RwLock::new(file);
    let _held = lock.write().unwrap();
    f();
}

/// Point 2: owner, generation or no owner, the same by command and by server.
#[test]
fn a_lookup_tells_the_owner_by_command_and_by_server() {
    let rig = Rig::with(&[A]);
    let ask = json!({"task": TASK});
    let none = format!("{TASK}: no owner");
    assert_eq!(rig.owner(TASK), good(&none));
    assert_eq!(rig.tool("architect_task_owner", &ask, None), (none, false));
    assert!(!rig.path(OWNERS).exists(), "a lookup writes nothing");
    let line = owned(TASK, A, 1, SINCE);
    assert_eq!(rig.import(TASK, A), good(&line));
    let before = rig.state(OWNERS);
    for _ in 0..2 {
        assert_eq!(rig.owner(TASK), good(&line));
        let said = rig.tool("architect_task_owner", &ask, Some(B));
        assert_eq!(said, (line.clone(), false));
    }
    assert_eq!(rig.state(OWNERS), before);
    // Another task, and ids that name none.
    assert_eq!(rig.owner(TASK2), good(&format!("{TASK2}: no owner")));
    for bad in ["zz-T0x", "nope", ""] {
        let (code, out, err) = rig.owner(bad);
        assert_eq!((code, out.as_str()), (1, ""), "{bad}");
        assert!(err.starts_with("architect-mcp: owner "), "{bad}: {err}");
        let (said, is_error) = rig.tool("architect_task_owner", &json!({"task": bad}), None);
        assert!(is_error && said.starts_with("refused: "), "{bad}: {said}");
    }
}

/// Point 3.
#[test]
fn the_first_claim_wins_and_the_second_changes_nothing() {
    let rig = Rig::with(&[A, B]);
    let (line, is_error) = rig.claim(TASK, A);
    assert!(!is_error, "{line}");
    let since = rig.entry(TASK)["since"].as_str().unwrap().to_owned();
    assert_eq!(line, owned(TASK, A, 1, &since));
    let before = rig.state(OWNERS);
    assert_eq!(
        rig.claim(TASK, B),
        (
            format!(
                "refused: {TASK} has an owner, another thread at generation 1; nothing was changed"
            ),
            true
        )
    );
    // The owner again: the same answer, and the file is not even replaced.
    assert_eq!(rig.claim(TASK, A), (line.clone(), false));
    assert_eq!(rig.state(OWNERS), before);
    assert_eq!(rig.owner(TASK), good(&line));
    // Another task is free.
    assert!(!rig.claim(TASK2, B).1);
    assert_eq!(rig.owner(TASK), good(&line));
}

/// Point 3: both processes are up before either can write.
#[test]
fn two_processes_claiming_at_once_make_one_owner() {
    let rig = Rig::with(&[A, B]);
    for n in 0..20 {
        let task = format!("z{n:06}-T0x@0101");
        let args = json!({"task": task});
        let mut children = Vec::new();
        with_lock(&rig, || {
            for t in [A, B] {
                let p = call("architect_claim_task", &args, Some(t));
                children.push((t, rig.start("tools/call", &p)));
            }
            std::thread::sleep(Duration::from_millis(100));
            assert_eq!(rig.owner(&task), good(&format!("{task}: no owner")));
        });
        let said: Vec<_> = children
            .into_iter()
            .map(|(t, c)| (t, result(&answer(c))))
            .collect();
        let won: Vec<_> = said.iter().filter(|(_, (_, e))| !e).collect();
        assert_eq!(won.len(), 1, "{said:?}");
        let (thread, (line, _)) = won[0];
        assert!(line.contains(thread), "{line}");
        assert_eq!(rig.owner(&task), good(line));
        assert_eq!(rig.entry(&task)["earlier"], json!([]));
    }
    // No claim lost the record of another task.
    let all: Value = serde_json::from_str(&rig.text(OWNERS)).unwrap();
    assert_eq!(all.as_object().unwrap().len(), 20);
}

/// Point 3: a generation that is not the current one.
#[test]
fn a_claim_with_an_older_generation_is_refused() {
    let rig = Rig::with(&[A, B]);
    let claim = |thread: &str, generation: Value| {
        let args = json!({"task": TASK, "generation": generation});
        rig.tool("architect_claim_task", &args, Some(thread))
    };
    // Without a record only a first generation can be claimed.
    assert!(claim(A, json!(2)).1);
    assert!(!rig.path(OWNERS).exists());
    assert!(!claim(A, json!(1)).1);
    rig.handoff(TASK, B, "1");
    rig.handoff(TASK, A, "2");
    let before = rig.state(OWNERS);
    for old in [1, 2, 4] {
        let (said, is_error) = claim(A, json!(old));
        assert!(
            is_error && said.contains("the current one is generation 3"),
            "{old}: {said}"
        );
    }
    for bad in [json!(0), json!(-1), json!("3"), json!(3.0), json!(true)] {
        let (said, is_error) = claim(A, bad.clone());
        assert!(
            is_error && said.contains("generation must be"),
            "{bad}: {said}"
        );
    }
    for current in [json!(3), Value::Null] {
        assert!(!claim(A, current).1);
    }
    assert_eq!(rig.state(OWNERS), before);
}

/// Point 3: the thread comes from the call's `_meta`, never from an argument.
#[test]
fn a_claim_counts_for_the_calling_thread_only() {
    let rig = Rig::with(&[A, B]);
    let args = json!({"task": TASK, "thread": A, "threadId": A});
    let (said, is_error) = rig.tool("architect_claim_task", &args, None);
    assert!(is_error && said.contains("names no Codex thread"), "{said}");
    assert!(!rig.path(OWNERS).exists());
    let (said, is_error) = rig.tool("architect_claim_task", &args, Some(B));
    assert!(!is_error && said.contains(B), "{said}");
}

/// Point 3: a thread nobody recorded, one linked by hand and one that is none.
#[test]
fn only_a_thread_the_server_recorded_can_own_a_task() {
    let rig = Rig::with(&[A]);
    let by_hand = json!({"id": "0123456789ab", "thread": C, "ts": DUE});
    rig.append(THREADS, &format!("{by_hand}\n"));
    for (thread, why) in [
        (B, "has not recorded the thread"),
        (C, "has not recorded the thread"),
        ("--help", "lowercase uuid"),
    ] {
        let (said, is_error) = rig.claim(TASK, thread);
        assert!(is_error && said.contains(why), "{thread}: {said}");
        if thread != "--help" {
            let (code, out, err) = rig.import(TASK, thread);
            assert_eq!((code, out.as_str()), (1, ""));
            assert!(err.contains(why), "{err}");
        }
    }
    assert!(!rig.path(OWNERS).exists());
    rig.import(TASK, A);
    let before = rig.state(OWNERS);
    let (code, out, err) = rig.handoff(TASK, B, "1");
    assert_eq!((code, out.as_str()), (1, ""));
    assert!(err.contains("has not recorded the thread"), "{err}");
    assert_eq!(rig.state(OWNERS), before);
    // Once it has sent a message, it can.
    rig.ask(B);
    assert_eq!(rig.handoff(TASK, B, "1").0, 0);
}

/// Points 1 and 4.
#[test]
fn a_handoff_moves_the_task_once_and_keeps_the_earlier_owners() {
    let rig = Rig::with(&[A, B]);
    let (code, _, err) = rig.handoff(TASK, B, "1");
    assert!(code == 1 && err.contains("has no owner"), "{err}");
    rig.import(TASK, A);
    let (code, out, err) = rig.handoff(TASK, B, "1");
    assert_eq!((code, err.as_str()), (0, ""));
    let since = rig.entry(TASK)["since"].as_str().unwrap().to_owned();
    let line = owned(TASK, B, 2, &since);
    assert_eq!(out, format!("{line}\n"));
    let first = json!({"thread": A, "generation": 1, "since": SINCE, "until": since});
    assert_eq!(
        rig.entry(TASK),
        json!({"thread": B, "generation": 2, "since": since, "earlier": [first]})
    );
    // The same command again.
    let before = rig.state(OWNERS);
    assert_eq!(
        rig.handoff(TASK, B, "1"),
        good(&format!("{line} (already moved)"))
    );
    assert_eq!(rig.state(OWNERS), before);
    // The thread that lost it cannot take it back.
    assert!(rig.claim(TASK, A).1);
    // Moved back by the Architect; the first command must not undo that.
    assert_eq!(rig.handoff(TASK, A, "2").0, 0);
    assert_eq!(rig.entry(TASK)["generation"], 3);
    assert_eq!(rig.entry(TASK)["earlier"].as_array().unwrap().len(), 2);
    let before = rig.state(OWNERS);
    for (to, from) in [(B, "1"), (B, "2"), (B, "4"), (A, "3"), (B, "0"), (B, "x")] {
        let (code, out, err) = rig.handoff(TASK, to, from);
        assert_eq!((code, out.as_str()), (1, ""), "{to} {from}");
        assert!(err.starts_with("architect-mcp: "), "{err}");
    }
    assert_eq!(rig.state(OWNERS), before);
    // Without the generation the command line is wrong.
    assert_eq!(rig.run(&["handoff", TASK, B]).0, 2);
}

/// Point 4: the message server has no such tool, under any name.
#[test]
fn the_server_offers_no_command_of_the_architect() {
    let rig = Rig::with(&[A, B]);
    rig.import(TASK, A);
    let before = rig.state(OWNERS);
    let list = rig.request("tools/list", &json!({}));
    let names: Vec<_> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "architect_send",
            "architect_status",
            "architect_get_reply",
            "architect_task_owner",
            "architect_claim_task"
        ]
    );
    for verb in ["handoff", "import", "run-check", "run-clear", "reply"] {
        for name in [verb.to_owned(), format!("architect_{verb}")] {
            let args = json!({"task": TASK, "thread": B, "generation": 1, "since": SINCE});
            let v = rig.request("tools/call", &call(&name, &args, Some(B)));
            assert_eq!(v["error"]["message"], format!("unknown tool: {name}"));
        }
    }
    assert_eq!(rig.state(OWNERS), before);
}

/// A PM reports the end of `task` in the second of the newest stored reply; the
/// next reply gets a later second.
fn report_done(rig: &Rig, task: &str) {
    let replies = rig.text("mcp-replies.jsonl");
    let last: Value = serde_json::from_str(replies.lines().last().unwrap()).unwrap();
    let row = json!({"ts": last["ts"], "session": "pm-example", "kind": "fyi",
        "text": format!("Task: {task} | done")});
    rig.append("pm-messages.jsonl", &format!("{row}\n"));
    std::thread::sleep(Duration::from_millis(1_100));
}

/// The queue calls that carry `body`, each as the thread it went to.
fn receivers(rig: &Rig, body: &str) -> Vec<String> {
    let to = |c: &String| {
        let at = c.find("--thread ").unwrap() + "--thread ".len();
        c[at..at + 36].to_owned()
    };
    rig.calls()
        .iter()
        .filter(|c| c.contains(body))
        .map(to)
        .collect()
}

/// Point 4: two messages of the first owner, one owed outcome, one new owner.
#[test]
fn an_owed_outcome_goes_once_to_the_new_owner() {
    let rig = Rig::with(&[B]);
    let (m1, m2) = (rig.ask(A), rig.ask(A));
    rig.import(TASK, A);
    rig.say(&m1, RECEIPT, &["--task", TASK]);
    rig.say(&m2, "Received too, it is one work.", &["--task", TASK]);
    report_done(&rig, TASK);
    let owed = rig.hook();
    assert!(owed.contains(&format!("reply {m1} \"<text>\"")), "{owed}");
    assert_eq!(rig.handoff(TASK, B, "1").0, 0);
    // Still owed, by one command, and nothing was sent by the move itself.
    assert_eq!(rig.hook(), owed);
    assert_eq!(rig.calls().len(), 2);
    let said = rig.say(&m1, TEXT, &["--done", TASK]);
    assert!(
        said.contains(&format!(
            "codex wake: queued {m1}-2 in full, to the new owner of its task"
        )),
        "{said}"
    );
    assert_eq!(receivers(&rig, TEXT), [B]);
    let outbox: Value = serde_json::from_str(&rig.text("codex-outbox.json")).unwrap();
    let claim = &outbox[format!("{m1}-2")];
    assert_eq!(
        (&claim["thread"], &claim["task"], &claim["generation"]),
        (&json!(B), &json!(TASK), &json!(2))
    );
    // Again, forced, and for the linked message: nothing more is queued.
    rig.say(&m1, TEXT, &["--done", TASK]);
    rig.say(&m1, TEXT, &["--done", TASK, "--force"]);
    let said = rig.say(&m2, TEXT, &["--done", TASK]);
    assert!(said.contains(&format!("closed {m2} without")), "{said}");
    rig.handoff(TASK, B, "1");
    assert_eq!(receivers(&rig, TEXT), [B]);
    assert_eq!(rig.hook(), "");
    // The receipts went to the first owner and are not sent again either.
    rig.say(&m1, RECEIPT, &["--task", TASK]);
    assert_eq!(receivers(&rig, RECEIPT), [A]);
}

/// Point 4: the outcome that reached the first owner is not sent to the second
/// one under another message of the first.
#[test]
fn what_the_earlier_owner_got_is_not_sent_again() {
    let rig = Rig::with(&[B]);
    let (m1, m2) = (rig.ask(A), rig.ask(A));
    rig.import(TASK, A);
    rig.say(&m1, TEXT, &["--done", TASK]);
    rig.handoff(TASK, B, "1");
    rig.say(&m1, TEXT, &["--done", TASK]);
    let said = rig.say(&m2, TEXT, &["--done", TASK]);
    assert!(said.contains(&format!("closed {m2} without")), "{said}");
    assert_eq!(receivers(&rig, TEXT), [A]);
    // Another outcome is new.
    rig.say(&m2, "A second outcome, a different one.", &["--done", TASK]);
    assert_eq!(receivers(&rig, "A second outcome"), [B]);
}

/// Point 4: the task moved twice, and the owner in between got the outcome.
#[test]
fn an_owner_in_between_counts_for_its_task() {
    let rig = Rig::with(&[B, C]);
    let (m1, m2, m3) = (rig.ask(A), rig.ask(A), rig.ask(A));
    rig.import(TASK, A);
    for (m, receipt) in [(&m1, "One."), (&m2, "Two."), (&m3, "Three.")] {
        rig.say(m, receipt, &["--task", TASK]);
    }
    assert_eq!(rig.handoff(TASK, B, "1").0, 0);
    rig.say(&m1, TEXT, &["--done", TASK]);
    assert_eq!(receivers(&rig, TEXT), [B]);
    assert_eq!(rig.handoff(TASK, C, "2").0, 0);
    // With the task named, and with the task only on record.
    let (done, unnamed): (&[&str], &[&str]) = (&["--done", TASK], &[]);
    for (m, more) in [(&m2, done), (&m3, unnamed)] {
        let said = rig.say(m, TEXT, more);
        assert!(said.contains(&format!("closed {m} without")), "{said}");
        assert_eq!(receivers(&rig, TEXT), [B]);
    }
    // Another outcome is new, and who never owned the task gets its own answer.
    rig.say(&m2, "A second outcome.", &["--done", TASK]);
    assert_eq!(receivers(&rig, "A second outcome."), [C]);
    let never = "00000000-0000-4000-8000-00000000000d";
    let own = rig.ask(never);
    rig.say(&own, TEXT, &["--done", TASK]);
    assert_eq!(receivers(&rig, TEXT), [B, never]);
}

/// Point 4: the owner in between got the outcome under its own message.
#[test]
fn an_owner_in_between_that_asked_itself_counts_too() {
    let rig = Rig::with(&[C]);
    let (m1, m2) = (rig.ask(A), rig.ask(A));
    let (by_b, by_c) = (rig.ask(B), rig.ask(C));
    rig.import(TASK, A);
    rig.say(&m2, RECEIPT, &["--task", TASK]);
    assert_eq!(rig.handoff(TASK, B, "1").0, 0);
    rig.say(&by_b, TEXT, &["--done", TASK]);
    assert_eq!(rig.handoff(TASK, C, "2").0, 0);
    // The last one is the owner's own message: the text still counts per task.
    let (done, unnamed): (&[&str], &[&str]) = (&["--done", TASK], &[]);
    for (m, more) in [(&m1, done), (&m2, unnamed), (&by_c, done)] {
        let said = rig.say(m, TEXT, more);
        assert!(said.contains(&format!("closed {m} without")), "{said}");
        assert_eq!(receivers(&rig, TEXT), [B]);
    }
}

/// B and C share another task; what C got for that one is new for this one.
#[test]
fn what_went_for_another_task_does_not_count() {
    let rig = Rig::with(&[B, C]);
    let (m1, m2) = (rig.ask(A), rig.ask(A));
    rig.import(TASK, A);
    rig.import(TASK2, A);
    rig.say(&m1, RECEIPT, &["--task", TASK]);
    assert_eq!(rig.handoff(TASK, B, "1").0, 0);
    assert_eq!(rig.handoff(TASK2, B, "1").0, 0);
    assert_eq!(rig.handoff(TASK2, C, "2").0, 0);
    rig.say(&m1, TEXT, &["--done", TASK2]);
    rig.say(&m2, TEXT, &["--done", TASK]);
    assert_eq!(receivers(&rig, TEXT), [C, B]);
}

/// Criterion 6 stays: who asked and never owned the task gets its own answer.
#[test]
fn a_thread_that_never_owned_the_task_keeps_its_own_answer() {
    let rig = Rig::with(&[A, B]);
    let m = rig.ask(C);
    rig.import(TASK, A);
    rig.handoff(TASK, B, "1");
    let said = rig.say(&m, TEXT, &["--done", TASK]);
    assert!(said.ends_with(&format!("queued {m}-1 in full\n")), "{said}");
    assert_eq!(receivers(&rig, TEXT), [C]);
}

/// A reply that names no task still finds the task on record for the message.
#[test]
fn a_reply_without_a_task_goes_to_the_new_owner_too() {
    let rig = Rig::with(&[B]);
    let m = rig.ask(A);
    rig.import(TASK, A);
    rig.say(&m, RECEIPT, &["--task", TASK]);
    rig.handoff(TASK, B, "1");
    rig.say(&m, TEXT, &[]);
    assert_eq!(receivers(&rig, TEXT), [B]);
    // With a second task that did not move, only a named task tells who gets it.
    rig.say(&m, "Half of the other work.", &["--task", TASK2]);
    assert_eq!(receivers(&rig, "Half of the other"), [A]);
    let open = "An answer that names no task.";
    let said = rig.say(&m, open, &[]);
    assert!(
        said.contains("not sent: the tasks of") && receivers(&rig, open).is_empty(),
        "{said}"
    );
    rig.say(&m, open, &["--task", TASK]);
    assert_eq!(receivers(&rig, open), [B]);
}

/// No handoff can come between the choice of the receiver and the queue call.
#[test]
fn a_handoff_waits_for_a_reply_that_is_being_sent() {
    let rig = Rig::with(&[B]);
    let m = rig.ask(A);
    rig.import(TASK, A);
    let (busy, go) = (rig.dir.path().join("busy"), rig.dir.path().join("go"));
    rig.stub(&format!(
        "touch '{}'; while [ ! -e '{}' ]; do sleep 0.02; done",
        busy.display(),
        go.display()
    ));
    let mut reply = rig.command(&["reply", &m, TEXT, "--done", TASK]);
    let reply = reply.stdin(Stdio::null()).spawn().unwrap();
    let stop = Instant::now() + Duration::from_secs(15);
    while !busy.exists() {
        assert!(Instant::now() < stop, "the queue command did not start");
        std::thread::sleep(Duration::from_millis(10));
    }
    let mut move_it = rig.command(&["handoff", TASK, B, "--generation", "1"]);
    let mut move_it = move_it.stdin(Stdio::null()).spawn().unwrap();
    std::thread::sleep(Duration::from_millis(300));
    assert!(move_it.try_wait().unwrap().is_none(), "it did not wait");
    assert_eq!(rig.entry(TASK)["generation"], 1);
    fs::write(&go, "").unwrap();
    assert_eq!(ran(reply.wait_with_output().unwrap()).0, 0);
    assert_eq!(ran(move_it.wait_with_output().unwrap()).0, 0);
    assert_eq!(rig.entry(TASK)["generation"], 2);
    assert_eq!(receivers(&rig, TEXT), [A]);
}

/// Point 3: an ack that belongs to a generation before the current one.
#[test]
fn an_ack_with_an_older_generation_is_refused() {
    let rig = Rig::with(&[B]);
    let m = rig.ask(A);
    // Sent before anybody owned the task, and while the first owner had it.
    rig.say(&m, "Sent before there was an owner.", &["--task", TASK]);
    rig.import(TASK, A);
    rig.say(&m, RECEIPT, &["--task", TASK]);
    let ack = |n: usize, generation: Value| {
        let args = json!({"id": m, "ack": format!("{m}-{n}"), "generation": generation});
        rig.tool("architect_get_reply", &args, Some(A))
    };
    for n in [1, 2] {
        assert_eq!(
            ack(n, Value::Null),
            (format!("acknowledged {m}-{n}"), false)
        );
    }
    rig.handoff(TASK, B, "1");
    rig.say(&m, TEXT, &["--done", TASK]);
    let acks = rig.text(ACKS);
    for (n, generation) in [
        (1, Value::Null),
        (2, Value::Null),
        (2, json!(1)),
        (3, json!(1)),
        (3, json!(3)),
    ] {
        let (said, is_error) = ack(n, generation.clone());
        assert!(
            is_error && said.contains("is at generation 2; this ack is of another one"),
            "{n} {generation}: {said}"
        );
    }
    assert!(ack(3, json!("2")).1);
    assert_eq!(rig.text(ACKS), acks, "a refused ack writes nothing");
    for current in [Value::Null, json!(2)] {
        assert!(!ack(3, current).1);
    }
    assert_eq!(rig.text(ACKS).lines().count(), acks.lines().count() + 2);
    // The answer itself can still be read by its message id.
    let read = rig.tool("architect_get_reply", &json!({"id": m}), None);
    assert!(read.0.contains(TEXT) && !read.1);
}

/// Point 8 for acks: a message about no owned task.
#[test]
fn acks_need_no_generation_without_an_owner() {
    let rig = Rig::with(&[]);
    let m = rig.ask(A);
    rig.say(&m, RECEIPT, &["--task", TASK]);
    let args = json!({"id": m, "ack": format!("{m}-1")});
    assert!(!rig.tool("architect_get_reply", &args, None).1);
    rig.import(TASK2, A);
    assert!(!rig.tool("architect_get_reply", &args, None).1);
    let args = json!({"id": m, "ack": format!("{m}-1"), "generation": 1});
    let (said, is_error) = rig.tool("architect_get_reply", &args, None);
    assert!(is_error && said.contains("no task with an owner"), "{said}");
}

/// Point 6.
#[test]
fn an_import_takes_an_assignment_over_unchanged_and_once() {
    let rig = Rig::with(&[A, B]);
    let line = owned(TASK, A, 1, SINCE);
    assert_eq!(rig.import(TASK, A), good(&line));
    assert_eq!(rig.owner(TASK), good(&line));
    assert_eq!(
        rig.entry(TASK),
        json!({"thread": A, "generation": 1, "since": SINCE, "earlier": []})
    );
    let before = rig.state(OWNERS);
    assert_eq!(
        rig.import(TASK, A),
        good(&format!("{line} (already imported)"))
    );
    // Another thread or start is another assignment, and one is on record.
    for args in [
        ["import", TASK, B, "--since", SINCE],
        ["import", TASK, A, "--since", "2026-01-02"],
    ] {
        let (code, out, err) = rig.run(&args);
        assert_eq!((code, out.as_str()), (1, ""));
        assert!(err.contains("an owner is recorded"), "{err}");
    }
    assert_eq!(rig.state(OWNERS), before);
    // The owner keeps the imported start when it claims.
    assert_eq!(rig.claim(TASK, A), (line, false));
    assert_eq!(rig.state(OWNERS), before);
    // After a move the old import must not bring the first owner back.
    rig.handoff(TASK, B, "1");
    let before = rig.state(OWNERS);
    assert_eq!(rig.import(TASK, A).0, 1);
    assert_eq!(rig.state(OWNERS), before);
    // A start with a time is kept as typed; a start that is none is refused.
    let args = ["import", TASK2, A, "--since", DUE];
    assert_eq!(rig.run(&args), good(&owned(TASK2, A, 1, DUE)));
    for bad in [
        "",
        "yesterday",
        "2026-1-1",
        "2026-02-30",
        "2026-01-01 12:00",
    ] {
        let args = ["import", "T93", A, "--since", bad];
        assert_eq!(rig.run(&args).0, 1, "{bad}");
    }
    assert_eq!(rig.run(&["import", "T93", A]).0, 2);
    assert_eq!(rig.owner("T93"), good("T93: no owner"));
}

/// Point 1: the record names no age, so an old one counts like a new one, and
/// every other command leaves it alone.
#[test]
fn an_old_record_stays() {
    let rig = Rig::with(&[A, B]);
    let since = "2001-01-01";
    rig.run(&["import", TASK, A, "--since", since]);
    let file = fs::File::options()
        .write(true)
        .open(rig.path(OWNERS))
        .unwrap();
    let old = std::time::UNIX_EPOCH + Duration::from_secs(978_307_200);
    file.set_modified(old).unwrap();
    let before = rig.state(OWNERS);
    let m = rig.ask(B);
    rig.say(&m, TEXT, &["--done", TASK2]);
    rig.hook();
    assert_eq!(rig.state(OWNERS), before);
    assert_eq!(rig.owner(TASK), good(&owned(TASK, A, 1, since)));
    assert!(rig.claim(TASK, B).1);
}

/// Every change and every question about `task` must fail and say so, and the
/// record must stay as it is.
fn all_refused(rig: &Rig, why: &str) {
    let before = rig.text(OWNERS);
    for args in [
        vec!["owner", TASK],
        vec!["import", TASK, A, "--since", SINCE],
        vec!["handoff", TASK, B, "--generation", "1"],
        vec!["owner", TASK2],
        vec!["import", TASK2, A, "--since", SINCE],
        vec!["run-check", TASK, "--thread", A, "--due", DUE],
    ] {
        let (code, out, err) = rig.run(&args);
        assert_eq!((code, out.as_str()), (1, ""), "{why}: {args:?}");
        assert!(err.contains(OWNERS), "{why}: {args:?}: {err}");
        assert!(!err.contains("no owner"), "{why}: {args:?}: {err}");
    }
    for thread in [A, B] {
        for task in [TASK, TASK2] {
            let (said, is_error) = rig.claim(task, thread);
            assert!(is_error && said.contains(OWNERS), "{why}: {said}");
        }
    }
    let ask = json!({"task": TASK});
    let (said, is_error) = rig.tool("architect_task_owner", &ask, None);
    assert!(is_error && said.contains(OWNERS), "{why}: {said}");
    assert_eq!(rig.text(OWNERS), before, "{why}");
}

/// Point 7: half-written, malformed and unreadable records.
#[test]
fn an_unreadable_record_is_never_no_owner() {
    let rig = Rig::with(&[A, B]);
    rig.import(TASK, A);
    let whole = rig.text(OWNERS);
    let entry = |v: Value| {
        let mut all = serde_json::Map::new();
        all.insert(TASK.to_owned(), v);
        Value::Object(all).to_string()
    };
    let ok = json!({"thread": A, "generation": 1, "since": SINCE, "earlier": []});
    let without = |k: &str| {
        let mut v = ok.clone();
        v.as_object_mut().unwrap().remove(k);
        entry(v)
    };
    let with = |k: &str, x: Value| {
        let mut v = ok.clone();
        v[k] = x;
        entry(v)
    };
    let mut bad = vec![
        "[]".to_owned(),
        "null".to_owned(),
        json!({"nope": ok}).to_string(),
        entry(Value::Null),
        with("thread", json!("--help")),
        with("generation", json!(0)),
        with("generation", json!("1")),
        with("since", json!("some day")),
        with("earlier", json!([{"thread": B}])),
        with(
            "earlier",
            json!([{"thread": B, "generation": 1, "since": SINCE, "until": SINCE}]),
        ),
    ];
    bad.extend(["thread", "generation", "since", "earlier"].map(without));
    // Cut at several places, as an interrupted copy would leave it.
    let end = whole.trim_end().len();
    bad.extend([0, 1, end / 4, end / 2, end - 1].map(|n| whole[..n].to_owned()));
    for text in bad {
        fs::write(rig.path(OWNERS), &text).unwrap();
        all_refused(&rig, &text);
    }
    fs::write(rig.path(OWNERS), b"{\"\xff\": 1}").unwrap();
    assert_eq!(rig.owner(TASK).0, 1);
    fs::remove_file(rig.path(OWNERS)).unwrap();
    fs::create_dir(rig.path(OWNERS)).unwrap();
    all_refused(&rig, "a directory");
    fs::remove_dir(rig.path(OWNERS)).unwrap();
    // The same calls succeed on the whole record.
    fs::write(rig.path(OWNERS), &whole).unwrap();
    assert_eq!(rig.owner(TASK), good(&owned(TASK, A, 1, SINCE)));
    assert_eq!(rig.handoff(TASK, B, "1").0, 0);
}

/// Point 7: the thread record decides who may own a task.
#[test]
fn an_unreadable_thread_record_refuses_every_change() {
    let rig = Rig::with(&[A, B]);
    rig.import(TASK, A);
    let before = rig.state(OWNERS);
    fs::remove_file(rig.path(THREADS)).unwrap();
    fs::create_dir(rig.path(THREADS)).unwrap();
    for ran in [rig.import(TASK2, A), rig.handoff(TASK, B, "1")] {
        assert_eq!((ran.0, ran.1.as_str()), (1, ""));
        assert!(ran.2.contains("codex-threads.jsonl cannot be read"));
    }
    assert!(rig.claim(TASK2, A).1);
    assert_eq!(rig.state(OWNERS), before);
}

/// Point 7: a directory in which no file can be created.
#[test]
fn a_record_that_cannot_be_written_refuses_every_change() {
    let rig = Rig::with(&[A, B]);
    rig.import(TASK, A);
    let before = rig.state(OWNERS);
    rig.mode(0o555);
    let as_root = fs::write(rig.path("probe"), "").is_ok();
    let tried = [rig.import(TASK2, A), rig.handoff(TASK, B, "1")];
    let claimed = rig.claim(TASK2, B);
    let looked = [rig.owner(TASK), rig.owner(TASK2)];
    rig.mode(0o755);
    assert!(!as_root, "this test cannot run as root");
    for (code, out, err) in tried {
        assert_eq!((code, out.as_str()), (1, ""));
        assert!(err.contains("could not be recorded"), "{err}");
    }
    assert!(
        claimed.1 && claimed.0.contains("could not be recorded"),
        "{}",
        claimed.0
    );
    assert_eq!(looked[0], good(&owned(TASK, A, 1, SINCE)));
    assert_eq!(looked[1], good(&format!("{TASK2}: no owner")));
    assert_eq!(rig.state(OWNERS), before);
    // Nothing was kept back: the same commands work once the directory does.
    assert_eq!(rig.import(TASK2, A).0, 0);
    assert_eq!(rig.handoff(TASK, B, "1").0, 0);
}

/// Point 7 for a reply: who gets it is not known, so nobody does yet.
#[test]
fn an_unreadable_owner_record_sends_nothing_and_keeps_the_reply() {
    let rig = Rig::with(&[B]);
    let m = rig.ask(A);
    rig.import(TASK, A);
    rig.say(&m, RECEIPT, &["--task", TASK]);
    rig.handoff(TASK, B, "1");
    report_done(&rig, TASK);
    let whole = rig.text(OWNERS);
    fs::write(rig.path(OWNERS), &whole[..whole.len() / 2]).unwrap();
    let hook = rig.hook();
    assert!(
        hook.starts_with("CODEX REPLIES OWED: not known, codex-owners.json is malformed"),
        "{hook}"
    );
    let said = rig.say(&m, TEXT, &["--done", TASK]);
    assert!(
        said.contains("codex wake: not sent: codex-owners.json is malformed"),
        "{said}"
    );
    let args = json!({"id": m, "ack": format!("{m}-1")});
    assert!(rig.tool("architect_get_reply", &args, None).1);
    assert!(receivers(&rig, TEXT).is_empty() && rig.text(ACKS).is_empty());
    fs::write(rig.path(OWNERS), whole).unwrap();
    rig.say(&m, TEXT, &["--done", TASK]);
    assert_eq!(receivers(&rig, TEXT), [B]);
}

/// The rows of the missed-run record.
fn missed(rig: &Rig) -> Vec<Value> {
    rig.text(MISSED)
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

/// Point 5.
#[test]
fn a_run_without_an_assignment_fails_and_is_recorded_once() {
    let rig = Rig::with(&[A, B]);
    let (code, out, err) = rig.check(TASK, A, DUE);
    assert_eq!((code, out.as_str()), (1, ""));
    let rows = missed(&rig);
    assert_eq!(rows.len(), 1);
    let id = rows[0]["id"].as_str().unwrap().to_owned();
    assert_eq!(
        err,
        format!(
            "architect-mcp: the run of {TASK} due {DUE} must not start: no owner is recorded; recorded as missed run {id}\n"
        )
    );
    assert_eq!(
        (&rows[0]["task"], &rows[0]["due"], &rows[0]["reason"]),
        (&json!(TASK), &json!(DUE), &json!("no owner is recorded"))
    );
    // The same run again, also when the reason has changed: no second row.
    let again = rig.check(TASK, A, DUE);
    assert_eq!(again.0, 1);
    assert!(
        again
            .2
            .contains(&format!("already recorded as missed run {id}"))
    );
    rig.import(TASK, B);
    let (code, out, err) = rig.check(TASK, A, DUE);
    assert_eq!((code, out.as_str()), (1, ""));
    assert!(
        err.contains("another thread owns it at generation 1; already recorded"),
        "{err}"
    );
    assert_eq!(missed(&rig).len(), 1);
    // The next run is another one.
    assert_eq!(rig.check(TASK, A, "2026-01-03T06:00:00Z").0, 1);
    assert_eq!(missed(&rig).len(), 2);
    // The owner's run may start, and leaves no row.
    let line = owned(TASK, B, 1, SINCE);
    assert_eq!(rig.check(TASK, B, DUE), good(&line));
    assert_eq!(missed(&rig).len(), 2);
    // A bad call fails too.
    for (task, thread, due) in [
        ("zz-T0x", A, DUE),
        (TASK, "me", DUE),
        (TASK, A, "06:00"),
        (TASK, A, "2026-1-2T6:0:0Z"),
    ] {
        let (code, out, err) = rig.check(task, thread, due);
        assert_eq!((code, out.as_str()), (1, ""));
        assert!(err.starts_with("architect-mcp: "), "{err}");
    }
    assert_eq!(rig.run(&["run-check", TASK, "--thread", A]).0, 2);
}

/// Point 5: neither an unreadable owner nor a full record is a quiet end.
#[test]
fn a_missed_run_that_cannot_be_recorded_still_fails_loudly() {
    let rig = Rig::with(&[A]);
    fs::write(rig.path(OWNERS), "{").unwrap();
    let (code, _, err) = rig.check(TASK, A, DUE);
    assert!(
        code == 1 && err.contains("; recorded as missed run "),
        "{err}"
    );
    assert!(rig.hook().contains("the owner is not known"));
    fs::remove_file(rig.path(OWNERS)).unwrap();
    // After an interrupted write the next row stands on its own line.
    rig.append(MISSED, "{\"id\": \"0123");
    assert_eq!(rig.check(TASK2, A, DUE).0, 1);
    let hook = rig.hook();
    assert!(
        hook.contains("MISSED RUNS: 1 rows of codex-missed-runs.jsonl cannot be read")
            && hook.contains(&format!("{TASK2} due {DUE}: no owner is recorded")),
        "{hook}"
    );
    // The record as a whole cannot be read or written.
    fs::remove_file(rig.path(MISSED)).unwrap();
    fs::create_dir(rig.path(MISSED)).unwrap();
    let (code, out, err) = rig.check(TASK, A, DUE);
    assert_eq!((code, out.as_str()), (1, ""));
    assert!(
        err.contains("no owner is recorded; the missed run could NOT be recorded: "),
        "{err}"
    );
    let hook = rig.hook();
    assert!(hook.starts_with("MISSED RUNS: not known, "), "{hook}");
}

#[test]
fn two_processes_record_one_missed_run_once() {
    let rig = Rig::with(&[A]);
    for day in 1..=20 {
        let due = format!("2026-01-{day:02}T06:00:00Z");
        let args = ["run-check", TASK, "--thread", A, "--due", due.as_str()];
        let both = [(); 4].map(|()| {
            let mut c = rig.command(&args);
            c.stdin(Stdio::null()).spawn().unwrap()
        });
        let said: String = both
            .map(|c| {
                let (code, _, err) = ran(c.wait_with_output().unwrap());
                assert_eq!(code, 1);
                err
            })
            .concat();
        assert_eq!(said.matches("; recorded as").count(), 1, "{said}");
        assert_eq!(missed(&rig).len(), day);
    }
}

/// Point 5: the hook, on every turn, until the Architect says it is dealt with.
#[test]
fn a_missed_run_shows_in_the_hook_until_it_is_cleared() {
    let rig = Rig::with(&[A]);
    assert_eq!(rig.hook(), "");
    rig.check(TASK, A, DUE);
    rig.check(TASK2, A, DUE);
    let ids: Vec<String> = missed(&rig)
        .iter()
        .map(|r| r["id"].as_str().unwrap().to_owned())
        .collect();
    let head = "MISSED RUNS (a scheduled run found no assignment and did no work; when dealt with: trusty-architect-mcp run-clear <id>)";
    let line = |i: usize, task: &str| format!("{} {task} due {DUE}: no owner is recorded", ids[i]);
    let both = format!("{head}\n{}\n{}", line(0, TASK), line(1, TASK2));
    assert_eq!(rig.hook(), both);
    // An assignment made later does not hide that the run was missed.
    rig.import(TASK, A);
    assert_eq!(rig.hook(), both);
    let cleared = good(&format!("cleared missed run {}", ids[0]));
    assert_eq!(rig.run(&["run-clear", &ids[0]]), cleared);
    assert_eq!(rig.hook(), format!("{head}\n{}", line(1, TASK2)));
    // Cleared once, and a late retry of that run does not bring it back.
    let before = rig.text(MISSED);
    let again = good(&format!("missed run {} was already cleared", ids[0]));
    assert_eq!(rig.run(&["run-clear", &ids[0]]), again);
    assert_eq!(rig.run(&["run-clear", "0123456789ab"]).0, 1);
    assert_eq!(rig.text(MISSED), before);
    rig.run(&["run-clear", &ids[1]]);
    assert_eq!(rig.hook(), "");
}

/// Why: the hook runs on every prompt and tool call (#14597).
/// What: four times the missed runs, owners and tasks must take less than 8
/// times as long: about 4 when linear, about 16 when quadratic.
/// Test: this test.
#[test]
fn the_hook_block_grows_linearly_with_the_missed_runs() {
    let grown = |n: usize| {
        let rig = Rig::new();
        let (mut runs, mut tasks, mut queue) = (String::new(), String::new(), String::new());
        let mut owners = serde_json::Map::new();
        for i in 0..n {
            let (id, task) = (format!("{i:012x}"), format!("z{i:06}-T0x@0101"));
            let run = json!({"id": id, "task": task, "due": DUE, "thread": A, "reason": "none"});
            runs += &format!("{run}\n");
            if i.is_multiple_of(n / 10) {
                let said = format!("Task: {task} | done");
                let report = json!({"ts": DUE, "kind": "fyi", "text": said});
                queue += &format!("{report}\n");
            } else {
                runs += &format!("{}\n", json!({"id": id, "cleared": DUE}));
            }
            tasks += &format!("{}\n", json!({"id": id, "thread": A, "task": task}));
            let first = json!({"thread": A, "generation": 1, "since": SINCE, "until": SINCE});
            let owner = json!({"thread": B, "generation": 2, "since": SINCE, "earlier": [first]});
            owners.insert(task, owner);
        }
        fs::write(rig.path(MISSED), runs).unwrap();
        fs::write(rig.path("codex-tasks.jsonl"), tasks).unwrap();
        fs::write(rig.path("pm-messages.jsonl"), queue).unwrap();
        fs::write(rig.path(OWNERS), Value::Object(owners).to_string()).unwrap();
        rig
    };
    let (small, large) = (grown(5_000), grown(20_000));
    let time = |rig: &Rig| {
        let start = Instant::now();
        // Two heads, ten owed replies and ten open runs.
        assert_eq!(rig.hook().lines().count(), 22);
        start.elapsed()
    };
    let (mut s, mut l) = (Duration::MAX, Duration::MAX);
    for _ in 0..3 {
        s = s.min(time(&small));
        l = l.min(time(&large));
    }
    let ratio = l.as_secs_f64() / s.as_secs_f64();
    println!("5,000 rows {s:?}, 20,000 rows {l:?}, ratio {ratio:.1}");
    assert!(ratio < 8.0, "ratio {ratio:.1} ({l:?} against {s:?})");
}

/// How long one command takes here, for the kill tests.
fn how_long(f: impl Fn()) -> Duration {
    (0..3)
        .map(|_| {
            let start = Instant::now();
            f();
            start.elapsed()
        })
        .max()
        .unwrap()
}

/// Kills `child` after `n` 50ths of `whole`.
fn kill_at(mut child: Child, whole: Duration, n: u32) {
    std::thread::sleep(whole * n / 50);
    child.kill().unwrap();
    child.wait().unwrap();
}

/// Points 1 and 3: a claim killed at 60 moments, from before it starts to
/// after its answer, leaves no owner or the claimed one, and nothing else.
#[test]
fn a_claim_killed_at_any_moment_leaves_a_whole_record() {
    let rig = Rig::with(&[A, B]);
    let whole = how_long(|| {
        rig.claim("T93", A);
    });
    let mut kept = 0;
    for n in 0..60 {
        let task = format!("z{n:06}-T0x@0101");
        let p = call("architect_claim_task", &json!({"task": task}), Some(A));
        kill_at(rig.start("tools/call", &p), whole, n);
        let (code, out, err) = rig.owner(&task);
        assert_eq!((code, err.as_str()), (0, ""), "{n}");
        // B gets the task exactly when A's claim is not on record.
        let (_, refused) = rig.claim(&task, B);
        let by_a = out != format!("{task}: no owner\n");
        assert_eq!(refused, by_a, "{n}: {out}");
        assert_eq!(rig.entry(&task)["thread"], if by_a { A } else { B });
        kept += u32::from(by_a);
    }
    println!("{kept} of 60 killed claims were on record");
}

/// Points 1 and 4: a killed handoff, and the same command again.
#[test]
fn a_handoff_killed_at_any_moment_moves_the_task_once() {
    let rig = Rig::with(&[A, B]);
    rig.import("T93", A);
    let whole = how_long(|| {
        rig.handoff("T93", B, "1");
    });
    let mut kept = 0;
    for n in 0..60 {
        let task = format!("z{n:06}-T0x@0101");
        rig.import(&task, A);
        let mut c = rig.command(&["handoff", &task, B, "--generation", "1"]);
        kill_at(c.stdin(Stdio::null()).spawn().unwrap(), whole, n);
        let v = rig.entry(&task);
        let moved = v["thread"] == B;
        assert_eq!(v["generation"], if moved { 2 } else { 1 }, "{n}");
        assert_eq!(v["earlier"].as_array().unwrap().len(), usize::from(moved));
        for _ in 0..2 {
            assert_eq!(rig.handoff(&task, B, "1").0, 0, "{n}");
        }
        let v = rig.entry(&task);
        assert_eq!((&v["thread"], &v["generation"]), (&json!(B), &json!(2)));
        assert_eq!(v["earlier"].as_array().unwrap().len(), 1);
        kept += u32::from(moved);
    }
    println!("{kept} of 60 killed handoffs were on record");
}

/// Points 1 and 3, without a race: a process that died after it wrote its
/// temporary file and before the rename has claimed nothing.
#[test]
fn a_crash_before_the_rename_leaves_no_owner() {
    let rig = Rig::with(&[A, B]);
    let entry = json!({"thread": A, "generation": 1, "since": SINCE, "earlier": []});
    let mut all = serde_json::Map::new();
    all.insert(TASK.to_owned(), entry);
    fs::write(
        rig.path("codex-owners.tmp.99999999"),
        Value::Object(all).to_string(),
    )
    .unwrap();
    assert_eq!(rig.owner(TASK), good(&format!("{TASK}: no owner")));
    assert!(!rig.claim(TASK, B).1);
    assert_eq!(rig.entry(TASK)["thread"], B);
}

/// Point 8: with no ownership record a reply, its claim row, its ack, the hook
/// and the files of the inbox are those of criteria 1 to 9.
#[test]
fn without_an_ownership_record_nothing_changes() {
    let rig = Rig::with(&[B]);
    let m = rig.ask(A);
    rig.say(&m, RECEIPT, &["--task", TASK]);
    report_done(&rig, TASK);
    assert!(rig.hook().contains(&format!("reply {m} ")));
    let said = rig.say(&m, TEXT, &["--done", TASK]);
    assert_eq!(
        said,
        format!("replied and acked {m} (follow-up)\ncodex wake: queued {m}-2 in full\n")
    );
    assert_eq!(receivers(&rig, TEXT), [A]);
    assert_eq!(rig.hook(), "");
    let outbox: Value = serde_json::from_str(&rig.text("codex-outbox.json")).unwrap();
    let row = outbox[format!("{m}-2")].as_object().unwrap();
    let mut keys: Vec<&str> = row.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        ["created", "form", "id", "last", "state", "thread", "tries"]
    );
    let args = json!({"id": m, "ack": format!("{m}-2")});
    let said = rig.tool("architect_get_reply", &args, None);
    assert_eq!(said, (format!("acknowledged {m}-2"), false));
    let names = fs::read_dir(rig.path("")).unwrap();
    let new: Vec<_> = names
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|n| n.contains("owner") || n.contains("missed"))
        .collect();
    assert!(new.is_empty(), "{new:?}");
}
