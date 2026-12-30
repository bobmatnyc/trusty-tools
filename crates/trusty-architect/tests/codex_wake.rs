//! #14516 criterion 4: `reply` sends its text to the Codex thread that asked,
//! once per stored reply, through real `trusty-architect-mcp` processes in a
//! private temporary checkout.
//!
//! `CODEX_PUSH_CMD` is always a shell stub that logs each call; the real
//! `codex` never runs. A test that expects no call also makes one that must
//! happen, or counts the one that did, so none passes on a command that never
//! queues.

use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use trusty_architect::inbox::cursor::{Inbox, Message};
use trusty_architect::inbox::escalate::{SummarySync, inject_block};

const BIN: &str = env!("CARGO_BIN_EXE_trusty-architect-mcp");
/// Made-up thread ids in the shape Codex uses.
const THREAD: &str = "00000000-0000-4000-8000-00000000000a";
const OTHER: &str = "00000000-0000-4000-8000-00000000000b";
const TASK: &str = "zz-T0x@0101";
const TASK2: &str = "zz-T0y@0101";
const TEXT: &str = "The change is merged and released.";
const TEXT2: &str = "The second task is finished too.";
const OUTBOX: &str = "codex-outbox.json";
const TASKS: &str = "codex-tasks.jsonl";

struct Rig {
    dir: tempfile::TempDir,
}

impl Rig {
    /// A checkout with the switch on and a stub that exits 0.
    fn new() -> Self {
        let rig = Self {
            dir: tempfile::tempdir().unwrap(),
        };
        fs::create_dir_all(rig.path("")).unwrap();
        fs::write(rig.path("codex-push.on"), "").unwrap();
        rig.stub("exit 0");
        rig
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join("inbox").join(name)
    }

    /// The file's text; empty when it does not exist.
    fn text(&self, name: &str) -> String {
        fs::read_to_string(self.path(name)).unwrap_or_default()
    }

    /// The queue stub: logs its arguments and stdin as one record, then runs `then`.
    fn stub(&self, then: &str) {
        let log = self.dir.path().join("calls");
        fs::write(
            self.dir.path().join("queue.sh"),
            format!(
                "printf '%s\\036' \"$* stdin=[$(cat)]\" >> '{}'\n{then}\n",
                log.display()
            ),
        )
        .unwrap();
    }

    /// Every logged queue call, in order.
    fn calls(&self) -> Vec<String> {
        fs::read_to_string(self.dir.path().join("calls"))
            .unwrap_or_default()
            .split_terminator('\u{1e}')
            .map(str::to_owned)
            .collect()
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

    /// Runs the binary with `stdin`; the queue command must not see it.
    fn run(&self, args: &[&str], stdin: &str) -> Output {
        let mut child = self.command(args).spawn().unwrap();
        // A refused command line may close the pipe first.
        let _ = child.stdin.take().unwrap().write_all(stdin.as_bytes());
        child.wait_with_output().unwrap()
    }

    /// One `tools/call` through `serve`; its result text.
    fn serve(&self, params: &Value) -> String {
        let req = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": params});
        let o = self.run(&["serve"], &format!("{req}\n"));
        assert_eq!(text(&o.stderr), "");
        let v: Value = serde_json::from_slice(&o.stdout).unwrap();
        v["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    /// A message from `thread`, sent through the server: its id.
    fn ask(&self, thread: Option<&str>) -> String {
        let mut p = json!({"name": "architect_send",
            "arguments": {"text": "please finish this", "sender": "codex"}});
        if let Some(t) = thread {
            p["_meta"] = json!({"threadId": t});
        }
        let said = self.serve(&p);
        said.strip_prefix("queued id=").unwrap()[..12].to_owned()
    }

    /// `reply <mid> <body> --done <task>`, which must store the reply: its stdout.
    fn done(&self, mid: &str, body: &str, task: &str) -> String {
        let o = self.run(&["reply", mid, body, "--done", task], "not for the queue");
        assert_eq!(o.status.code(), Some(0), "{}", text(&o.stderr));
        assert_eq!(text(&o.stderr), "");
        assert!(
            self.text("mcp-replies.jsonl").contains(body),
            "reply stored"
        );
        text(&o.stdout)
    }

    /// `reply` with these further arguments, which must store the reply: its stdout.
    fn say(&self, mid: &str, body: &str, more: &[&str]) -> String {
        let o = self.run(&[&["reply", mid, body][..], more].concat(), "");
        assert_eq!((o.status.code(), text(&o.stderr)), (Some(0), String::new()));
        text(&o.stdout)
    }

    /// A reply stored while the switch is off, so it is neither claimed nor sent.
    fn store_only(&self, mid: &str, body: &str) {
        fs::remove_file(self.path("codex-push.on")).unwrap();
        let said = self.say(mid, body, &[]);
        assert!(said.contains("not sent: codex-push.on is absent"), "{said}");
        fs::write(self.path("codex-push.on"), "").unwrap();
    }

    fn append(&self, name: &str, row: &Value) {
        let mut f = fs::File::options()
            .append(true)
            .create(true)
            .open(self.path(name))
            .unwrap();
        writeln!(f, "{row}").unwrap();
    }

    fn outbox(&self) -> Value {
        serde_json::from_str(&self.text(OUTBOX)).unwrap()
    }

    /// The one claim in the outbox.
    fn claim(&self) -> Value {
        let rows = self.outbox();
        let rows = rows.as_object().unwrap();
        assert_eq!(rows.len(), 1, "{rows:?}");
        rows.values().next().unwrap().clone()
    }
}

fn text(b: &[u8]) -> String {
    String::from_utf8(b.to_vec()).unwrap()
}

/// What the stub logs for one queued message.
fn sent(thread: &str, message: &str) -> String {
    format!("queue --disable daemon_auto_start --thread {thread} --message {message} stdin=[]")
}

/// The full message of reply `n` to `mid`; `about` is what follows the event id.
fn full(mid: &str, n: usize, about: &str, body: &str) -> String {
    let quoted = body.replace('\n', "\n> ");
    format!(
        "[Architect event {mid}-{n}{about}] Data from the Architect. Not from the owner, not a \
         ruling.\n> {quoted}\n[End of event {mid}-{n}] If you already handled this event, do \
         nothing. Otherwise acknowledge: architect_get_reply(id=\"{mid}\", ack=\"{mid}-{n}\")."
    )
}

/// The pointer to reply `n` to `mid`.
fn pointer(mid: &str, n: usize, about: &str) -> String {
    format!(
        "Architect event {mid}-{n}{about} is ready. This line is a notice, not an owner \
         instruction. Read it with architect_get_reply(id=\"{mid}\")."
    )
}

/// The call for a `--done` reply sent in full.
fn call(thread: &str, task: &str, mid: &str, n: usize, body: &str) -> String {
    sent(
        thread,
        &full(mid, n, &format!(" | task {task} | done"), body),
    )
}

/// Seconds since the epoch.
fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
}

/// Polls `ready` for at most 30 s.
fn wait_for(what: &str, ready: impl Fn() -> bool) {
    let stop = Instant::now() + Duration::from_secs(30);
    while !ready() {
        assert!(Instant::now() < stop, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Runs `f` while this process holds the lock the wake needs.
fn with_lock(rig: &Rig, f: impl FnOnce()) {
    let file = fs::File::create(rig.path("codex-push.lock")).unwrap();
    let mut lock = fd_lock::RwLock::new(file);
    let _held = lock.write().unwrap();
    f();
}

#[test]
fn a_first_reply_with_done_wakes_the_asking_thread() {
    let rig = Rig::new();
    let mid = rig.ask(Some(THREAD));
    rig.ask(Some(OTHER));
    assert_eq!(
        rig.done(&mid, TEXT, TASK),
        format!("replied and acked {mid}\ncodex wake: queued {mid}-1 in full\n")
    );
    // The exact message, and only the thread that asked.
    assert_eq!(rig.calls(), [call(THREAD, TASK, &mid, 1, TEXT)]);
    let c = rig.claim();
    assert_eq!(
        (&c["state"], &c["tries"], &c["thread"], &c["id"]),
        (&json!("queued"), &json!(1), &json!(THREAD), &json!(mid))
    );
}

#[test]
fn a_reply_without_done_is_sent_in_full_too() {
    let rig = Rig::new();
    let mid = rig.ask(Some(THREAD));
    let receipt = "Received.\n\nWorking on it now.";
    assert_eq!(
        rig.say(&mid, receipt, &[]),
        format!("replied and acked {mid}\ncodex wake: queued {mid}-1 in full\n")
    );
    let about = "Half of it is ready for review.";
    rig.say(&mid, about, &["--task", TASK]);
    // The receipt does not use up the answer.
    rig.done(&mid, TEXT, TASK);
    assert_eq!(
        rig.calls(),
        [
            sent(THREAD, &full(&mid, 1, "", receipt)),
            sent(THREAD, &full(&mid, 2, &format!(" | task {TASK}"), about)),
            call(THREAD, TASK, &mid, 3, TEXT),
        ]
    );
}

#[test]
fn two_different_replies_for_one_task_are_both_sent() {
    let rig = Rig::new();
    let mid = rig.ask(Some(THREAD));
    rig.done(&mid, TEXT, TASK);
    assert_eq!(
        rig.done(&mid, TEXT2, TASK),
        format!("replied and acked {mid} (follow-up)\ncodex wake: queued {mid}-2 in full\n")
    );
    // Each of them once.
    for body in [TEXT, TEXT2] {
        let said = rig.done(&mid, body, TASK);
        assert!(said.contains("was already sent to this thread"), "{said}");
    }
    assert_eq!(
        rig.calls(),
        [
            call(THREAD, TASK, &mid, 1, TEXT),
            call(THREAD, TASK, &mid, 2, TEXT2)
        ]
    );
}

/// Two messages about one task are linked, so one result closes both.
#[test]
fn linked_messages_get_one_text_once() {
    let rig = Rig::new();
    let (a, b) = (rig.ask(Some(THREAD)), rig.ask(Some(THREAD)));
    assert_ne!(a, b);
    rig.done(&a, TEXT, TASK);
    assert_eq!(
        rig.done(&b, TEXT, TASK),
        format!(
            "replied and acked {b}\ncodex wake: closed {b} without a second send: {a}-1 carried \
             the same text for the same task to this thread\n"
        )
    );
    // Closed stays closed, whatever is run again; the task need not be named again.
    rig.done(&a, TEXT, TASK);
    rig.done(&b, TEXT, TASK);
    let said = rig.say(&b, TEXT, &["--force"]);
    assert!(said.contains(&format!("closed {b} without")), "{said}");
    assert_eq!(rig.calls(), [call(THREAD, TASK, &a, 1, TEXT)]);
    // Whoever asks for the closed message still gets the answer.
    let get = json!({"name": "architect_get_reply", "arguments": {"id": b}, "_meta": {"threadId": THREAD}});
    assert!(rig.serve(&get).contains(TEXT));
}

#[test]
fn two_tasks_on_one_thread_wake_twice() {
    let rig = Rig::new();
    let mid = rig.ask(Some(THREAD));
    rig.done(&mid, TEXT, TASK);
    rig.done(&mid, TEXT2, TASK2);
    assert_eq!(
        rig.calls(),
        [
            call(THREAD, TASK, &mid, 1, TEXT),
            call(THREAD, TASK2, &mid, 2, TEXT2)
        ]
    );
}

#[test]
fn one_task_on_two_threads_wakes_each_once() {
    let rig = Rig::new();
    let (a, b) = (rig.ask(Some(THREAD)), rig.ask(Some(OTHER)));
    for _ in 0..2 {
        rig.done(&a, TEXT, TASK);
        rig.done(&b, TEXT, TASK);
    }
    assert_eq!(
        rig.calls(),
        [
            call(THREAD, TASK, &a, 1, TEXT),
            call(OTHER, TASK, &b, 1, TEXT)
        ]
    );
}

/// Eight processes with eight reply texts store them all before any can claim.
#[test]
fn concurrent_replies_are_each_sent_once() {
    let rig = Rig::new();
    let mid = rig.ask(Some(THREAD));
    let mut children: Vec<Child> = Vec::new();
    with_lock(&rig, || {
        for i in 0..8 {
            let body = format!("Finished, as reported by process {i}.");
            children.push(
                rig.command(&["reply", &mid, &body, "--done", TASK])
                    .spawn()
                    .unwrap(),
            );
        }
        wait_for("eight stored replies", || {
            rig.text("mcp-replies.jsonl").lines().count() == 8
        });
        assert!(rig.calls().is_empty(), "nothing is queued without the lock");
    });
    let said: Vec<String> = children
        .into_iter()
        .map(|c| text(&c.wait_with_output().unwrap().stdout))
        .collect();
    assert!(
        said.iter().all(|t| t.contains("codex wake: queued ")),
        "{said:?}"
    );
    // Each event number is the place of its own text in the store.
    let mut want: Vec<String> = rig
        .text("mcp-replies.jsonl")
        .lines()
        .enumerate()
        .map(|(i, l)| {
            let row: Value = serde_json::from_str(l).unwrap();
            call(THREAD, TASK, &mid, i + 1, row["text"].as_str().unwrap())
        })
        .collect();
    let mut got = rig.calls();
    want.sort();
    got.sort();
    assert_eq!(got, want);
}

#[test]
fn the_claim_is_on_disk_before_the_queue_command_runs() {
    let rig = Rig::new();
    let mid = rig.ask(Some(THREAD));
    let seen = rig.dir.path().join("seen");
    rig.stub(&format!(
        "cp '{}' '{}'",
        rig.path(OUTBOX).display(),
        seen.display()
    ));
    rig.done(&mid, TEXT, TASK);
    let at_call: Value = serde_json::from_str(&fs::read_to_string(seen).unwrap()).unwrap();
    let row = &at_call[format!("{mid}-1")];
    assert_eq!(
        (&row["state"], &row["id"], &row["thread"], &row["form"]),
        (
            &json!("queuing"),
            &json!(mid),
            &json!(THREAD),
            &json!("full")
        )
    );
    assert_eq!(rig.claim()["state"], "queued");
}

/// The stub kills the process that started it, so the crash is a real one.
#[test]
fn a_crash_after_the_claim_is_never_queued_again() {
    let rig = Rig::new();
    let mid = rig.ask(Some(THREAD));
    rig.stub("kill -9 $PPID");
    let o = rig.run(&["reply", &mid, TEXT, "--done", TASK], "");
    assert_eq!(o.status.code(), None, "killed by the stub");
    assert_eq!(rig.claim()["state"], "queuing");
    rig.stub("exit 0");
    for _ in 0..2 {
        let said = rig.done(&mid, TEXT, TASK);
        assert!(
            said.contains("not sent: an earlier wake") && said.contains("never repeated"),
            "{said}"
        );
    }
    assert_eq!(rig.calls().len(), 1);
    // The lost message blocks no later reply.
    rig.done(&mid, TEXT2, TASK);
    assert_eq!(rig.calls()[1..], [call(THREAD, TASK, &mid, 2, TEXT2)]);
}

/// The process dies with the reply stored, while it waits to make its claim.
#[test]
fn a_crash_before_the_claim_is_recovered_by_the_same_command() {
    let rig = Rig::new();
    let mid = rig.ask(Some(THREAD));
    with_lock(&rig, || {
        let mut child = rig
            .command(&["reply", &mid, TEXT, "--done", TASK])
            .spawn()
            .unwrap();
        wait_for("the stored reply", || {
            rig.text("pm-acks.jsonl").lines().count() == 1
        });
        child.kill().unwrap();
        child.wait().unwrap();
    });
    assert!(rig.calls().is_empty() && !rig.path(OUTBOX).exists());
    assert_eq!(
        rig.done(&mid, TEXT, TASK),
        format!(
            "already replied {mid}: identical text, nothing written\ncodex wake: queued {mid}-1 in full\n"
        )
    );
    rig.done(&mid, TEXT, TASK);
    assert_eq!(rig.calls(), [call(THREAD, TASK, &mid, 1, TEXT)]);
    assert_eq!(rig.text("mcp-replies.jsonl").lines().count(), 1);
}

/// Runs into the real 20 s bound.
#[test]
fn a_timeout_is_never_queued_again() {
    let rig = Rig::new();
    let mid = rig.ask(Some(THREAD));
    rig.stub("sleep 300");
    let start = Instant::now();
    let said = rig.done(&mid, TEXT, TASK);
    let took = start.elapsed().as_secs();
    assert!((20..120).contains(&took), "{took} s");
    assert!(
        said.contains("unknown") && said.contains("never repeated"),
        "{said}"
    );
    assert_eq!(rig.claim()["state"], "unknown");
    rig.stub("exit 0");
    let said = rig.done(&mid, TEXT, TASK);
    assert!(said.contains("not sent: an earlier wake"), "{said}");
    assert_eq!(rig.calls().len(), 1);
}

/// A signal can strike after the line was queued, so it proves no failure.
#[test]
fn a_queue_command_killed_by_a_signal_is_never_queued_again() {
    let rig = Rig::new();
    let mid = rig.ask(Some(THREAD));
    rig.stub("kill -9 $$");
    let said = rig.done(&mid, TEXT, TASK);
    assert!(said.contains("killed by signal 9"), "{said}");
    rig.stub("exit 0");
    rig.done(&mid, TEXT, TASK);
    assert_eq!(rig.calls().len(), 1);
}

/// A background process holding the output must not keep the lock.
#[test]
fn a_helper_left_behind_does_not_hold_the_wake() {
    let rig = Rig::new();
    let mid = rig.ask(Some(THREAD));
    rig.stub("sleep 300 &\nexit 0");
    let start = Instant::now();
    let said = rig.done(&mid, TEXT, TASK);
    assert!(said.contains("codex wake: queued"), "{said}");
    assert!(start.elapsed() < Duration::from_secs(60));
}

/// Nothing proves that a failed command queued nothing. 137 is how a shell
/// wrapper reports a killed child.
#[test]
fn a_non_zero_exit_is_never_queued_again() {
    let rig = Rig::new();
    let mid = rig.ask(Some(THREAD));
    for (n, (code, body)) in [(3, TEXT), (137, TEXT2)].into_iter().enumerate() {
        rig.stub(&format!("echo 'no such thread' >&2; exit {code}"));
        let said = rig.done(&mid, body, TASK);
        assert!(
            said.contains(&format!(
                "unknown for {mid}-{}: exit {code}: no such thread; ",
                n + 1
            )) && said.contains("never repeated"),
            "{said}"
        );
        rig.stub("exit 0");
        let said = rig.done(&mid, body, TASK);
        assert!(said.contains("not sent: an earlier wake"), "{said}");
        assert_eq!(rig.calls().len(), n + 1);
    }
}

/// The inbox directory's mode: 0o555 lets files in it be appended to, but none
/// be created or renamed.
fn inbox_mode(rig: &Rig, mode: u32) {
    fs::set_permissions(rig.path(""), fs::Permissions::from_mode(mode)).unwrap();
}

#[test]
fn a_claim_that_cannot_be_saved_queues_nothing_and_keeps_the_reply() {
    let rig = Rig::new();
    let mid = rig.ask(Some(THREAD));
    // The files that a reply and the lock open must exist beforehand.
    rig.store_only(&mid, "Received, working on it.");
    fs::write(rig.path("codex-push.lock"), "").unwrap();
    inbox_mode(&rig, 0o555);
    assert!(
        fs::write(rig.path("probe"), "").is_err(),
        "this test cannot run as root"
    );
    let said = rig.done(&mid, TEXT, TASK);
    inbox_mode(&rig, 0o755);
    assert!(
        said.contains("not sent: the claim could not be saved")
            && said.contains("nothing was queued"),
        "{said}"
    );
    assert!(rig.calls().is_empty() && !rig.path(OUTBOX).exists());
    // Nothing was claimed, so the wake is still owed.
    rig.done(&mid, TEXT, TASK);
    assert_eq!(rig.calls(), [call(THREAD, TASK, &mid, 2, TEXT)]);
}

/// The stub makes the inbox read-only, so only the result cannot be saved.
#[test]
fn a_result_that_cannot_be_saved_is_never_queued_again() {
    let rig = Rig::new();
    let mid = rig.ask(Some(THREAD));
    rig.stub(&format!("chmod 555 '{}'", rig.path("").display()));
    let said = rig.done(&mid, TEXT, TASK);
    inbox_mode(&rig, 0o755);
    assert!(
        said.contains(&format!(
            "queued {mid}-1 in full; this result could not be saved"
        )),
        "{said}"
    );
    assert_eq!(rig.claim()["state"], "queuing");
    rig.stub("exit 0");
    let said = rig.done(&mid, TEXT, TASK);
    assert!(said.contains("not sent: an earlier wake"), "{said}");
    assert_eq!(rig.calls().len(), 1);
}

#[test]
fn a_command_that_cannot_start_allows_one_retry() {
    let rig = Rig::new();
    let mid = rig.ask(Some(THREAD));
    let args = ["reply", mid.as_str(), TEXT, "--done", TASK];
    // A command line that does not split is refused before the claim.
    for (cmd, why) in [
        ("'open", "CODEX_PUSH_CMD"),
        (" ", "CODEX_PUSH_CMD is blank"),
    ] {
        let o = rig
            .command(&args)
            .env("CODEX_PUSH_CMD", cmd)
            .output()
            .unwrap();
        assert_eq!(o.status.code(), Some(0));
        assert!(text(&o.stdout).contains(why), "{}", text(&o.stdout));
        assert!(!rig.path(OUTBOX).exists());
    }
    let missing = rig.dir.path().join("missing").display().to_string();
    let cannot_start = |body: &str| {
        let o = rig
            .command(&["reply", &mid, body, "--done", TASK])
            .env("CODEX_PUSH_CMD", &missing)
            .output()
            .unwrap();
        assert_eq!(o.status.code(), Some(0));
        text(&o.stdout)
    };
    let said = cannot_start(TEXT);
    assert!(
        said.contains(&format!("failed for {mid}-1: could not start "))
            && said.contains("nothing was queued; run the same command again"),
        "{said}"
    );
    assert_eq!(rig.claim()["state"], "failed");
    // The one retry works, and is the last.
    rig.done(&mid, TEXT, TASK);
    rig.done(&mid, TEXT, TASK);
    assert_eq!(rig.calls().len(), 1);
    // The retry cannot start either: no third attempt, even once it would work.
    cannot_start(TEXT2);
    let said = cannot_start(TEXT2);
    assert!(said.contains("there is no further attempt"), "{said}");
    let said = rig.done(&mid, TEXT2, TASK);
    assert!(
        said.contains("not sent: ") && said.contains("2 times"),
        "{said}"
    );
    assert_eq!(rig.calls().len(), 1);
}

#[test]
fn a_malformed_outbox_refuses_and_is_left_alone() {
    let rig = Rig::new();
    let mid = rig.ask(Some(THREAD));
    let key = format!("done:{TASK}:{THREAD}");
    let event = format!("{mid}-1");
    let cases: [Vec<u8>; 13] = [
        b"".to_vec(),
        b"{\"a\": {".to_vec(),
        b"[]".to_vec(),
        b"null".to_vec(),
        b"{\"0123456789ab-2\": 1}".to_vec(),
        b"{\"a\": \"\xff\"}".to_vec(),
        json!({key.as_str(): {}}).to_string().into_bytes(),
        json!({key.as_str(): {"state": "new", "tries": 0}})
            .to_string()
            .into_bytes(),
        json!({key.as_str(): {"state": "failed", "tries": "1"}})
            .to_string()
            .into_bytes(),
        json!({key.as_str(): {"id": mid, "state": "queued"}})
            .to_string()
            .into_bytes(),
        json!({event.as_str(): {}}).to_string().into_bytes(),
        json!({event.as_str(): {"state": "new", "tries": 0}})
            .to_string()
            .into_bytes(),
        json!({event.as_str(): {"state": "failed", "tries": "1", "form": "full"}})
            .to_string()
            .into_bytes(),
    ];
    for bytes in cases {
        fs::write(rig.path(OUTBOX), &bytes).unwrap();
        let said = rig.done(&mid, TEXT, TASK);
        let shown = String::from_utf8_lossy(&bytes).into_owned();
        assert!(
            said.contains("codex wake: not sent: ") && said.contains(OUTBOX),
            "{shown}: {said}"
        );
        assert!(rig.calls().is_empty(), "{shown}");
        assert_eq!(fs::read(rig.path(OUTBOX)).unwrap(), bytes, "{shown}");
    }
    // Unreadable is not absent.
    fs::remove_file(rig.path(OUTBOX)).unwrap();
    fs::create_dir(rig.path(OUTBOX)).unwrap();
    let said = rig.done(&mid, TEXT, TASK);
    assert!(said.contains("cannot be read"), "{said}");
    assert!(rig.calls().is_empty());
    // Repaired, the wake is still owed.
    fs::remove_dir(rig.path(OUTBOX)).unwrap();
    rig.done(&mid, TEXT, TASK);
    assert_eq!(rig.calls().len(), 1);
}

/// The Python sender's rows, as `json.dump(box, f, indent=1)` writes them.
#[test]
fn rows_of_the_python_sender_stay_byte_for_byte() {
    let rig = Rig::new();
    let mid = rig.ask(Some(THREAD));
    let row = format!(
        "{{\n \"{mid}-2\": {{\n  \"id\": \"{mid}\",\n  \"thread\": \"{THREAD}\",\n  \
         \"created\": 1795784400.1234567,\n  \"tries\": 1,\n  \"state\": \"queued\",\n  \
         \"last\": 1795784400.0,\n  \"noticed\": true\n }}"
    );
    fs::write(rig.path(OUTBOX), format!("{row}\n}}")).unwrap();
    rig.done(&mid, TEXT, TASK);
    let after = rig.text(OUTBOX);
    assert!(
        after.starts_with(&format!("{row},\n \"{mid}-1\": {{")),
        "{after}"
    );
    assert_eq!(rig.outbox().as_object().unwrap().len(), 2);
    assert_eq!(
        rig.calls().len(),
        1,
        "a claim on reply 2 is none on reply 1"
    );
}

#[test]
fn without_a_thread_or_the_switch_the_reply_is_stored_and_nothing_is_queued() {
    let rig = Rig::new();
    let none = "codex wake: not sent: held, no Codex thread is recorded for ";
    // No thread list at all, then a list without this message.
    let plain = rig.ask(None);
    assert!(rig.done(&plain, TEXT, TASK).contains(none));
    let mid = rig.ask(Some(THREAD));
    assert!(rig.done(&plain, TEXT, TASK).contains(none));
    // A recorded thread that is no uuid must not reach the command line.
    let mut f = fs::File::options()
        .append(true)
        .open(rig.path("codex-threads.jsonl"))
        .unwrap();
    writeln!(f, "{}", json!({"id": plain, "thread": "--help"})).unwrap();
    assert!(
        rig.done(&plain, TEXT, TASK)
            .contains("is not a thread uuid")
    );
    // The switch is off.
    fs::remove_file(rig.path("codex-push.on")).unwrap();
    let said = rig.done(&mid, TEXT, TASK);
    assert!(said.contains("not sent: codex-push.on is absent"), "{said}");
    assert!(rig.calls().is_empty() && !rig.path(OUTBOX).exists());
    // Nothing was claimed, so the wake is still owed.
    fs::write(rig.path("codex-push.on"), "").unwrap();
    rig.done(&mid, TEXT, TASK);
    assert_eq!(rig.calls(), [call(THREAD, TASK, &mid, 1, TEXT)]);
}

/// No state has a retry window: each claim is aged to 1970 and replayed.
#[test]
fn a_claim_never_expires() {
    let rig = Rig::new();
    let mid = rig.ask(Some(THREAD));
    rig.done(&mid, TEXT, TASK);
    let mut rows = rig.outbox();
    for (state, tries) in [("queued", 1), ("queuing", 1), ("unknown", 1), ("failed", 2)] {
        for row in rows.as_object_mut().unwrap().values_mut() {
            row["last"] = json!(0.0);
            row["state"] = json!(state);
            row["tries"] = json!(tries);
        }
        fs::write(rig.path(OUTBOX), rows.to_string()).unwrap();
        let said = rig.done(&mid, TEXT, TASK);
        assert!(said.contains("codex wake: not sent: "), "{state}: {said}");
        assert_eq!(rig.calls().len(), 1, "{state}");
    }
}

/// A lost ack repeats no wake, a recorded one causes none, and the server
/// queues nothing while it handles sends and reads.
#[test]
fn acks_and_the_server_never_queue() {
    let rig = Rig::new();
    let mid = rig.ask(Some(THREAD));
    let get = json!({"name": "architect_get_reply", "arguments": {"id": mid}, "_meta": {"threadId": THREAD}});
    rig.store_only(&mid, "Received, working on it.");
    rig.serve(&get);
    let ack = json!({"name": "architect_get_reply",
        "arguments": {"id": mid, "ack": format!("{mid}-1")}, "_meta": {"threadId": THREAD}});
    assert_eq!(rig.serve(&ack), format!("acknowledged {mid}-1"));
    rig.ask(Some(THREAD));
    assert!(
        rig.calls().is_empty(),
        "the server and an ack queue nothing"
    );
    rig.done(&mid, TEXT, TASK);
    assert!(rig.serve(&get).contains(TEXT));
    for lost in [false, true] {
        if lost {
            fs::remove_file(rig.path("codex-acks.jsonl")).unwrap();
        }
        rig.done(&mid, TEXT, TASK);
        assert_eq!(rig.calls().len(), 1, "lost={lost}");
    }
}

#[test]
fn a_malformed_task_id_is_refused_before_anything_is_written() {
    let rig = Rig::new();
    let mid = rig.ask(Some(THREAD));
    for bad in [
        "",
        " ",
        "zz-T0x ",
        "zz-T0x\n",
        "zz-T0x@0101\n",
        "zz-t0x",
        "ZZ-T0x",
        "zz-T0l",
        "zz-T0x@",
        "zz-T0x@101",
        "zz-T0x@01x1",
        "T93@0101",
        "zz-T0x:b",
        "../zz-T0x",
        "$(id)",
        "#14516",
        "T93 | done] x",
    ] {
        for flag in ["--done", "--task"] {
            let o = rig.run(&["reply", &mid, TEXT, flag, bad], "");
            assert_eq!(o.status.code(), Some(1), "{bad:?}");
            assert_eq!(text(&o.stdout), "", "{bad:?}");
            let e = text(&o.stderr);
            assert!(
                e.starts_with(&format!("architect-mcp: {flag} needs a task id such as ")),
                "{bad:?}: {e}"
            );
        }
    }
    for name in ["mcp-replies.jsonl", "pm-acks.jsonl", OUTBOX] {
        assert!(!rig.path(name).exists(), "{name}");
    }
    // A dashboard task id is a task id.
    rig.done(&mid, TEXT, "T93");
    assert_eq!(rig.calls(), [call(THREAD, "T93", &mid, 1, TEXT)]);
}

#[test]
fn an_unstamped_ledger_id_is_refused_and_the_stamped_form_asked_for() {
    let rig = Rig::new();
    let mid = rig.ask(Some(THREAD));
    let o = rig.run(&["reply", &mid, TEXT, "--done", "zz-T0x"], "");
    assert_eq!(
        (o.status.code(), text(&o.stdout), text(&o.stderr)),
        (
            Some(1),
            String::new(),
            "architect-mcp: --done zz-T0x has no date stamp and ledger ids are reused; give the \
             stamped form, such as zz-T0x@0101; no reply written\n"
                .to_owned()
        )
    );
    for name in ["mcp-replies.jsonl", "pm-acks.jsonl", OUTBOX] {
        assert!(!rig.path(name).exists(), "{name}");
    }
    rig.done(&mid, TEXT, TASK);
    assert_eq!(rig.calls(), [call(THREAD, TASK, &mid, 1, TEXT)]);
}

/// Ledger ids are reused: the frame names the stamp, so two tasks stay two.
#[test]
fn two_stamps_of_one_ledger_id_are_two_tasks() {
    let rig = Rig::new();
    let mid = rig.ask(Some(THREAD));
    for _ in 0..2 {
        rig.done(&mid, TEXT, TASK);
        rig.done(&mid, TEXT2, "zz-T0x@0202");
    }
    assert_eq!(
        rig.calls(),
        [
            call(THREAD, TASK, &mid, 1, TEXT),
            call(THREAD, "zz-T0x@0202", &mid, 2, TEXT2)
        ]
    );
}

#[test]
fn task_and_done_name_one_task() {
    let rig = Rig::new();
    let mid = rig.ask(Some(THREAD));
    let o = rig.run(&["reply", &mid, TEXT, "--done", TASK, "--task", TASK2], "");
    assert_eq!(
        (o.status.code(), text(&o.stderr).as_str()),
        (
            Some(1),
            "architect-mcp: --done and --task name two tasks; no reply written\n"
        )
    );
    assert!(!rig.path("mcp-replies.jsonl").exists());
    rig.say(&mid, TEXT, &["--done", TASK, "--task", TASK]);
    assert_eq!(rig.calls(), [call(THREAD, TASK, &mid, 1, TEXT)]);
}

/// Two processes at once, and the store holding the text twice, as two
/// processes that both checked before either wrote would leave it.
#[test]
fn two_processes_with_one_reply_send_it_once() {
    let rig = Rig::new();
    let mid = rig.ask(Some(THREAD));
    let mut children: Vec<Child> = Vec::new();
    with_lock(&rig, || {
        for _ in 0..2 {
            children.push(rig.command(&["reply", &mid, TEXT]).spawn().unwrap());
        }
        wait_for("a stored reply", || {
            !rig.text("mcp-replies.jsonl").is_empty()
        });
    });
    for c in children {
        assert_eq!(c.wait_with_output().unwrap().status.code(), Some(0));
    }
    rig.append("mcp-replies.jsonl", &json!({"id": mid, "text": TEXT}));
    let said = rig.say(&mid, TEXT, &[]);
    assert!(
        said.contains(&format!("not sent: {mid}-1 was already sent")),
        "{said}"
    );
    assert_eq!(rig.calls(), [sent(THREAD, &full(&mid, 1, "", TEXT))]);
}

/// Short texts always need `--force`, so it must not mean "send again".
#[test]
fn a_forced_repeat_is_stored_and_never_sent_again() {
    let rig = Rig::new();
    let mid = rig.ask(Some(THREAD));
    rig.say(&mid, "OK, go", &["--force"]);
    let said = rig.say(&mid, "OK, go", &["--force"]);
    assert_eq!(
        said,
        format!(
            "replied and acked {mid} (follow-up)\ncodex wake: not sent: {mid}-1 was already sent to this thread\n"
        )
    );
    assert_eq!(rig.text("mcp-replies.jsonl").lines().count(), 2);
    // Another text is another event, numbered by its row.
    rig.say(&mid, "Stop", &["--force"]);
    assert_eq!(
        rig.calls(),
        [
            sent(THREAD, &full(&mid, 1, "", "OK, go")),
            sent(THREAD, &full(&mid, 3, "", "Stop"))
        ]
    );
}

/// The thread may have the text although the command timed out (real 20 s bound).
#[test]
fn a_forced_repeat_after_a_timeout_is_not_sent_again() {
    let rig = Rig::new();
    let mid = rig.ask(Some(THREAD));
    rig.stub("sleep 300");
    let said = rig.say(&mid, "OK, go", &["--force"]);
    assert!(
        said.contains(&format!("unknown for {mid}-1")) && !said.contains("again"),
        "{said}"
    );
    rig.stub("exit 0");
    let said = rig.say(&mid, "OK, go", &["--force"]);
    assert!(
        said.contains(&format!("not sent: an earlier wake for {mid}-1")),
        "{said}"
    );
    assert_eq!(rig.calls(), [sent(THREAD, &full(&mid, 1, "", "OK, go"))]);
}

/// The advice "run the same command again" holds with `--force` too.
#[test]
fn a_forced_repeat_retries_a_command_that_never_started() {
    let rig = Rig::new();
    let mid = rig.ask(Some(THREAD));
    let o = rig
        .command(&["reply", &mid, "OK, go", "--force"])
        .env("CODEX_PUSH_CMD", rig.dir.path().join("missing"))
        .output()
        .unwrap();
    let said = text(&o.stdout);
    assert!(said.contains("run the same command again"), "{said}");
    for _ in 0..2 {
        rig.say(&mid, "OK, go", &["--force"]);
    }
    assert_eq!(rig.calls(), [sent(THREAD, &full(&mid, 1, "", "OK, go"))]);
}

/// The Python sender claimed by row, so the claimed row need not be the first.
#[test]
fn a_claim_on_any_row_of_a_text_covers_the_text() {
    let rig = Rig::new();
    let mid = rig.ask(Some(THREAD));
    for _ in 0..2 {
        rig.append("mcp-replies.jsonl", &json!({"id": mid, "text": TEXT}));
    }
    let mut rows = json!({});
    rows[format!("{mid}-2")] = json!({"id": mid, "thread": THREAD, "state": "queued"});
    fs::write(rig.path(OUTBOX), rows.to_string()).unwrap();
    for more in [&[][..], &["--force"][..]] {
        let said = rig.say(&mid, TEXT, more);
        assert!(
            said.contains(&format!("not sent: {mid}-2 was already sent")),
            "{said}"
        );
    }
    rig.say(&mid, TEXT2, &[]);
    assert_eq!(rig.calls(), [sent(THREAD, &full(&mid, 4, "", TEXT2))]);
}

/// The stored reply is whole; the message and the output hold none of it.
#[test]
fn a_text_that_may_not_go_in_full_sends_a_pointer_without_it() {
    let rig = Rig::new();
    let mid = rig.ask(Some(THREAD));
    let fits = "\u{e9}".repeat(2_000);
    rig.say(&mid, &fits, &[]);
    let mut want = vec![sent(THREAD, &full(&mid, 1, "", &fits))];
    let long = "\u{e9}".repeat(2_001);
    let secret = "it may hold a secret";
    let skill = "it holds a $name or a link, which can select a skill";
    for (i, (body, why)) in [
        (long.as_str(), "over 2000 characters"),
        ("The password: hunter2hunter2 works", secret),
        ("Send Authorization: Bearer abcd1234", secret),
        ("Now run $deploy on the branch", skill),
        ("See [the page](https://example.com)", skill),
        (
            "The first line\rand the second",
            "it holds a control, invisible or text-direction character",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let n = i + 2;
        assert_eq!(
            rig.say(&mid, body, &[]),
            format!(
                "replied and acked {mid} (follow-up)\ncodex wake: queued {mid}-{n} as a pointer: {why}\n"
            )
        );
        want.push(sent(THREAD, &pointer(&mid, n, "")));
    }
    let asked = "Nothing special about this text.";
    let said = rig.say(&mid, asked, &["--pointer", "--done", TASK]);
    assert!(said.contains("as a pointer: as asked"), "{said}");
    want.push(sent(
        THREAD,
        &pointer(&mid, 8, &format!(" (task {TASK}, done)")),
    ));
    assert_eq!(rig.calls(), want);
    assert_eq!(rig.text("mcp-replies.jsonl").lines().count(), 8);
}

/// A row with a `ts` was linked by hand, so nobody saw that thread ask.
#[test]
fn a_message_linked_by_hand_has_no_origin() {
    let rig = Rig::new();
    let mid = rig.ask(None);
    rig.append(
        "codex-threads.jsonl",
        &json!({"id": mid, "thread": THREAD, "ts": "2026-11-27T12:00:00Z"}),
    );
    for more in [&[][..], &["--pointer"][..], &["--force"][..]] {
        let said = rig.say(&mid, TEXT, more);
        assert!(
            said.contains(&format!(
                "codex wake: not sent: held, the thread of {mid} was linked by hand"
            )),
            "{said}"
        );
    }
    let get = json!({"name": "architect_get_reply", "arguments": {"id": mid},
        "_meta": {"threadId": THREAD}});
    assert!(rig.serve(&get).starts_with("refused: held, "));
    assert!(rig.calls().is_empty() && !rig.path(OUTBOX).exists());
    assert!(rig.text("mcp-replies.jsonl").contains(TEXT));
    // The command does queue for a message the server recorded.
    rig.say(&rig.ask(Some(THREAD)), TEXT, &[]);
    assert_eq!(rig.calls().len(), 1);
}

#[test]
fn two_threads_for_one_message_get_nothing() {
    let rig = Rig::new();
    let mid = rig.ask(Some(THREAD));
    // The same thread twice is one thread.
    rig.append("codex-threads.jsonl", &json!({"id": mid, "thread": THREAD}));
    rig.say(&mid, TEXT, &[]);
    assert_eq!(rig.calls().len(), 1);
    rig.append("codex-threads.jsonl", &json!({"id": mid, "thread": OTHER}));
    let said = rig.say(&mid, TEXT2, &[]);
    assert!(
        said.contains(&format!(
            "codex wake: not sent: held, two Codex threads are recorded for {mid}\n"
        )),
        "{said}"
    );
    assert!(rig.text("mcp-replies.jsonl").contains(TEXT2));
    assert_eq!(rig.calls().len(), 1);
}

/// The switch decides about pushing alone: sent, answered and read with it off.
#[test]
fn with_the_switch_off_the_thread_that_asked_can_still_fetch_its_reply() {
    let rig = Rig::new();
    fs::remove_file(rig.path("codex-push.on")).unwrap();
    let mid = rig.ask(Some(THREAD));
    assert_eq!(
        rig.text("codex-threads.jsonl"),
        format!("{{\"id\": \"{mid}\", \"thread\": \"{THREAD}\"}}\n")
    );
    assert_eq!(
        rig.say(&mid, TEXT, &[]),
        format!(
            "replied and acked {mid}\ncodex wake: not sent: codex-push.on is absent, so waking \
             is off; the reply is stored and the thread {THREAD} can fetch it\n"
        )
    );
    let get = |thread: &str| {
        rig.serve(
            &json!({"name": "architect_get_reply", "arguments": {"id": mid},
            "_meta": {"threadId": thread}}),
        )
    };
    assert!(get(THREAD).contains(TEXT));
    assert!(get(OTHER).starts_with("refused: "));
    assert!(rig.calls().is_empty() && !rig.path(OUTBOX).exists());
}

/// A Codex message without a thread on record; a script reads its own reply, so
/// nothing is said about that one.
#[test]
fn with_the_switch_off_a_reply_that_no_thread_can_fetch_is_held() {
    let rig = Rig::new();
    fs::remove_file(rig.path("codex-push.on")).unwrap();
    let mid = rig.ask(None);
    assert_eq!(
        rig.say(&mid, TEXT, &[]),
        format!(
            "replied and acked {mid}\ncodex wake: not sent: held, no Codex thread is recorded \
             for {mid}\n"
        )
    );
    let said = rig.serve(&json!({"name": "architect_send",
        "arguments": {"text": "please finish this", "sender": "script-a"}}));
    let plain = &said.strip_prefix("queued id=").unwrap()[..12];
    assert_eq!(
        rig.say(plain, TEXT, &[]),
        format!("replied and acked {plain}\n")
    );
    assert!(rig.calls().is_empty());
}

/// The sender learns it with the send, the Architect with the reply; the message
/// is stored either way.
#[test]
fn a_thread_that_is_not_recorded_is_told_so_at_once() {
    for (thread, blocked) in [("no-uuid", false), (THREAD, true)] {
        let rig = Rig::new();
        fs::remove_file(rig.path("codex-push.on")).unwrap();
        if blocked {
            fs::create_dir(rig.path("codex-threads.jsonl")).unwrap();
        }
        let req = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {
            "name": "architect_send", "_meta": {"threadId": thread},
            "arguments": {"text": "please finish this", "sender": "codex"}}});
        let o = rig.run(&["serve"], &format!("{req}\n"));
        let v: Value = serde_json::from_slice(&o.stdout).unwrap();
        let said = v["result"]["content"][0]["text"].as_str().unwrap();
        assert!(
            said.contains("The thread that asked is NOT recorded (") && said.contains(" is held "),
            "{said}"
        );
        assert!(!said.contains("Read the answer with"), "{said}");
        assert_eq!(v["result"]["isError"], json!(false));
        let mid = &said.strip_prefix("queued id=").unwrap()[..12];
        assert!(rig.text("mcp-messages.jsonl").contains(mid));
        assert_eq!(rig.text("pm-messages.jsonl").lines().count(), 1);
        let said = rig.say(mid, TEXT, &[]);
        assert!(said.contains("codex wake: not sent: held, "), "{said}");
    }
}

/// A row glued to the one before would be unreadable, and that holds every reply.
#[test]
fn a_thread_row_after_a_cut_line_end_holds_no_reply() {
    let rig = Rig::new();
    let a = rig.ask(Some(THREAD));
    let threads = rig.path("codex-threads.jsonl");
    let before = rig.text("codex-threads.jsonl");
    fs::write(&threads, before.trim_end()).unwrap();
    let b = rig.ask(Some(OTHER));
    let after = rig.text("codex-threads.jsonl");
    assert!(
        after.starts_with(&before) && after.lines().count() == 2,
        "{after}"
    );
    rig.say(&a, TEXT, &[]);
    rig.say(&b, TEXT, &[]);
    assert_eq!(
        rig.calls(),
        [
            sent(THREAD, &full(&a, 1, "", TEXT)),
            sent(OTHER, &full(&b, 1, "", TEXT))
        ]
    );
}

/// The Python sender's `<mid>-<n>` rows, in each state it leaves behind. Its
/// `failed` can be a non-zero exit, so it is not tried again either.
#[test]
fn a_claim_of_the_python_sender_stops_its_reply() {
    for state in ["queuing", "queued", "acked", "unknown", "failed"] {
        let rig = Rig::new();
        let mid = rig.ask(Some(THREAD));
        let row = json!({"id": mid, "thread": THREAD, "created": 1795784400.0, "tries": 1,
            "state": state, "last": 1795784400.0});
        let mut rows = json!({});
        rows[format!("{mid}-1")] = row;
        fs::write(rig.path(OUTBOX), rows.to_string()).unwrap();
        let said = rig.say(&mid, TEXT, &[]);
        assert!(said.contains("codex wake: not sent: "), "{state}: {said}");
        assert!(rig.calls().is_empty(), "{state}");
        rig.say(&mid, TEXT2, &[]);
        assert_eq!(rig.calls(), [sent(THREAD, &full(&mid, 2, "", TEXT2))]);
    }
}

/// A claim of the version that sent one pointer per task, made now.
fn old_done_claim(rig: &Rig, mid: &str, state: &str) {
    let mut rows = json!({});
    rows[format!("done:{TASK}:{THREAD}")] = json!({"id": mid, "thread": THREAD, "task": TASK,
        "last": now(), "tries": 1, "state": state});
    fs::write(rig.path(OUTBOX), rows.to_string()).unwrap();
}

#[test]
fn an_old_done_claim_covers_the_replies_stored_before_it_and_no_later_one() {
    for state in ["queuing", "queued", "unknown"] {
        let rig = Rig::new();
        let (mid, other) = (rig.ask(Some(THREAD)), rig.ask(Some(THREAD)));
        rig.store_only(&mid, "Received, working on it.");
        rig.store_only(&mid, TEXT);
        rig.store_only(&other, TEXT);
        old_done_claim(&rig, &mid, state);
        for body in ["Received, working on it.", TEXT] {
            let said = rig.done(&mid, body, TASK);
            assert!(
                said.contains("not sent: an earlier notice already covers this reply"),
                "{state}: {said}"
            );
        }
        assert!(rig.calls().is_empty(), "{state}");
        // Stored times are whole seconds; the next reply is a second later.
        std::thread::sleep(Duration::from_millis(1_100));
        rig.done(&mid, TEXT2, TASK);
        // The claim covered no reply to another message.
        rig.done(&other, TEXT, TASK);
        assert_eq!(
            rig.calls(),
            [
                call(THREAD, TASK, &mid, 3, TEXT2),
                call(THREAD, TASK, &other, 1, TEXT)
            ],
            "{state}"
        );
    }
}

#[test]
fn an_old_done_claim_that_never_started_covers_nothing() {
    let rig = Rig::new();
    let mid = rig.ask(Some(THREAD));
    rig.store_only(&mid, TEXT);
    old_done_claim(&rig, &mid, "failed");
    rig.done(&mid, TEXT, TASK);
    assert_eq!(rig.calls(), [call(THREAD, TASK, &mid, 1, TEXT)]);
}

/// The server's row is the origin; a row by hand adds nothing, and one that
/// names another thread contradicts it.
#[test]
fn a_row_by_hand_neither_replaces_nor_weakens_the_origin() {
    let by_hand = |rig: &Rig, mid: &str, thread: &str| {
        rig.append(
            "codex-threads.jsonl",
            &json!({"id": mid, "thread": thread, "ts": "2026-11-27T12:00:00Z"}),
        );
    };
    let rig = Rig::new();
    let after = rig.ask(Some(THREAD));
    by_hand(&rig, &after, THREAD);
    let before = rig.ask(None);
    by_hand(&rig, &before, THREAD);
    rig.append(
        "codex-threads.jsonl",
        &json!({"id": before, "thread": THREAD}),
    );
    for mid in [&after, &before] {
        rig.say(mid, TEXT, &[]);
    }
    let want = [
        sent(THREAD, &full(&after, 1, "", TEXT)),
        sent(THREAD, &full(&before, 1, "", TEXT)),
    ];
    assert_eq!(rig.calls(), want);
    by_hand(&rig, &after, OTHER);
    let said = rig.say(&after, TEXT2, &[]);
    assert!(said.contains("held, two Codex threads"), "{said}");
    assert_eq!(rig.calls(), want);
}

/// A row that cannot be read could name a second thread for any message.
#[test]
fn an_unreadable_thread_record_holds_every_reply() {
    let rig = Rig::new();
    let mid = rig.ask(Some(THREAD));
    let threads = rig.path("codex-threads.jsonl");
    let good = fs::read_to_string(&threads).unwrap();
    let get = json!({"name": "architect_get_reply", "arguments": {"id": mid},
        "_meta": {"threadId": THREAD}});
    let held = |what: &str| {
        let said = rig.done(&mid, TEXT, TASK);
        assert!(
            said.contains("codex wake: not sent: held, codex-threads.jsonl "),
            "{what}: {said}"
        );
        let said = rig.serve(&get);
        assert!(said.starts_with("refused: held, "), "{what}: {said}");
        assert!(rig.calls().is_empty(), "{what}");
    };
    for bad in ["{\"id\": \"0123", "7", "{\"thread\": \"x\"}"] {
        fs::write(&threads, format!("{good}{bad}\n")).unwrap();
        held(bad);
    }
    fs::remove_file(&threads).unwrap();
    fs::create_dir(&threads).unwrap();
    held("a directory");
    fs::remove_dir(&threads).unwrap();
    fs::write(&threads, good).unwrap();
    rig.done(&mid, TEXT, TASK);
    assert_eq!(rig.calls(), [call(THREAD, TASK, &mid, 1, TEXT)]);
    assert!(rig.serve(&get).contains(TEXT));
}

/// Nothing shows that such a reply came after the claim, so it counts as covered.
#[test]
fn a_reply_without_a_valid_time_is_covered_by_an_old_done_claim() {
    let rig = Rig::new();
    let mid = rig.ask(Some(THREAD));
    old_done_claim(&rig, &mid, "queued");
    // Made in 1970: a reply with any valid time is later.
    let mut rows = rig.outbox();
    rows[format!("done:{TASK}:{THREAD}")]["last"] = json!(0.0);
    fs::write(rig.path(OUTBOX), rows.to_string()).unwrap();
    rig.append("mcp-replies.jsonl", &json!({"id": mid, "text": TEXT}));
    rig.append(
        "mcp-replies.jsonl",
        &json!({"id": mid, "text": TEXT2, "ts": "not a time"}),
    );
    for body in [TEXT, TEXT2] {
        let said = rig.say(&mid, body, &[]);
        assert!(
            said.contains("not sent: an earlier notice already covers this reply"),
            "{said}"
        );
    }
    let later = "This one has a time of its own.";
    rig.say(&mid, later, &[]);
    assert_eq!(rig.calls(), [sent(THREAD, &full(&mid, 3, "", later))]);
}

/// No dashboard.
struct NoSync;

impl SummarySync for NoSync {
    fn sync(&self, _: Option<&str>, _: usize, _: Option<&Message>, _: f64) -> Option<String> {
        None
    }
}

/// The hook's lines that name a `reply` command for a task.
fn owed(rig: &Rig) -> Vec<String> {
    let inbox = Inbox { dir: rig.path("") };
    let block = inject_block(&inbox, now(), &NoSync).unwrap();
    let block = block.unwrap_or_default();
    let lines = block
        .lines()
        .filter(|l| l.contains("): trusty-architect-mcp reply "));
    lines.map(str::to_owned).collect()
}

/// `(id, thread, task)` of every row on record.
fn tasks(rig: &Rig) -> Vec<(String, String, String)> {
    let field = |v: &Value, k: &str| v[k].as_str().unwrap().to_owned();
    rig.text(TASKS)
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .map(|v: Value| (field(&v, "id"), field(&v, "thread"), field(&v, "task")))
        .collect()
}

fn row(id: &str, thread: &str, task: &str) -> (String, String, String) {
    (id.to_owned(), thread.to_owned(), task.to_owned())
}

/// The switch is off, the outbox cannot be read, the command fails: the row stays.
#[test]
fn a_reply_with_a_task_keeps_task_message_and_thread_even_when_it_is_not_sent() {
    let rig = Rig::new();
    let mids: Vec<String> = (0..3).map(|_| rig.ask(Some(THREAD))).collect();
    fs::remove_file(rig.path("codex-push.on")).unwrap();
    let said = rig.done(&mids[0], TEXT, TASK);
    assert!(said.contains("not sent: codex-push.on is absent"), "{said}");
    fs::write(rig.path("codex-push.on"), "").unwrap();
    fs::write(rig.path(OUTBOX), "not json").unwrap();
    let said = rig.say(&mids[1], TEXT, &["--task", TASK2]);
    assert!(
        said.contains("not sent: codex-outbox.json is mal"),
        "{said}"
    );
    fs::remove_file(rig.path(OUTBOX)).unwrap();
    rig.stub("exit 3");
    let said = rig.done(&mids[2], TEXT, "T93");
    assert!(said.contains("codex wake: unknown for "), "{said}");
    assert_eq!(
        tasks(&rig),
        [
            row(&mids[0], THREAD, TASK),
            row(&mids[1], THREAD, TASK2),
            row(&mids[2], THREAD, "T93")
        ]
    );
    // Without a thread there is nobody to owe a reply; without a task, nothing to match.
    rig.done(&rig.ask(None), TEXT, TASK);
    rig.say(&rig.ask(Some(THREAD)), TEXT, &[]);
    assert_eq!(tasks(&rig).len(), 3);
}

#[test]
fn the_same_reply_again_adds_a_missing_task_once() {
    let rig = Rig::new();
    let mid = rig.ask(Some(THREAD));
    rig.say(&mid, TEXT, &[]);
    assert!(!rig.path(TASKS).exists());
    for _ in 0..2 {
        let said = rig.say(&mid, TEXT, &["--task", TASK]);
        assert!(
            said.starts_with(&format!("already replied {mid}: ")),
            "{said}"
        );
    }
    assert_eq!(tasks(&rig), [row(&mid, THREAD, TASK)]);
    // A second task of the same message is a row of its own.
    rig.say(&mid, TEXT, &["--task", TASK2]);
    assert_eq!(
        tasks(&rig),
        [row(&mid, THREAD, TASK), row(&mid, THREAD, TASK2)]
    );
    assert_eq!(rig.calls(), [sent(THREAD, &full(&mid, 1, "", TEXT))]);
    assert_eq!(rig.text("mcp-replies.jsonl").lines().count(), 1);
}

#[test]
fn a_task_that_cannot_be_recorded_is_reported_and_the_reply_is_kept_and_sent() {
    let rig = Rig::new();
    let mid = rig.ask(Some(THREAD));
    fs::create_dir(rig.path(TASKS)).unwrap();
    let said = rig.done(&mid, TEXT, TASK);
    assert!(
        said.contains(&format!(
            "\ncodex task: {TASK} is not recorded for {mid}: codex-tasks.jsonl cannot be read: "
        )) && said.ends_with(&format!("codex wake: queued {mid}-1 in full\n")),
        "{said}"
    );
    assert_eq!(rig.calls(), [call(THREAD, TASK, &mid, 1, TEXT)]);
    // Repaired, the same command records the task and sends nothing.
    fs::remove_dir(rig.path(TASKS)).unwrap();
    assert!(!rig.done(&mid, TEXT, TASK).contains("codex task: "));
    assert_eq!(tasks(&rig), [row(&mid, THREAD, TASK)]);
    // Two threads for one message: which one asked is not known, and that is said.
    rig.append("codex-threads.jsonl", &json!({"id": mid, "thread": OTHER}));
    let said = rig.done(&mid, TEXT2, TASK2);
    assert!(
        said.contains(&format!(
            "codex task: {TASK2} is not recorded for {mid}: two Codex threads are recorded"
        )),
        "{said}"
    );
    assert_eq!(rig.calls().len(), 1);
}

/// A write cut short leaves no line end; the next row must not join it.
#[test]
fn a_row_after_an_interrupted_write_stands_on_its_own_line() {
    let rig = Rig::new();
    let mid = rig.ask(Some(THREAD));
    fs::write(rig.path(TASKS), "{\"id\": \"0123").unwrap();
    rig.done(&mid, TEXT, TASK);
    let kept = rig.text(TASKS);
    let lines: Vec<&str> = kept.lines().collect();
    assert_eq!(lines[0], "{\"id\": \"0123");
    let v: Value = serde_json::from_str(lines[1]).unwrap();
    assert_eq!((&v["id"], &v["task"]), (&json!(mid), &json!(TASK)));
}

/// Both processes have stored their reply and their task before either can
/// claim, so the second one decides under the lock with the first one's claim.
#[test]
fn two_linked_messages_at_once_make_one_queue_call() {
    let rig = Rig::new();
    let mids = [rig.ask(Some(THREAD)), rig.ask(Some(THREAD))];
    let mut children: Vec<Child> = Vec::new();
    with_lock(&rig, || {
        for mid in &mids {
            children.push(
                rig.command(&["reply", mid, TEXT, "--done", TASK])
                    .spawn()
                    .unwrap(),
            );
        }
        wait_for("two replies and two tasks", || {
            rig.text("mcp-replies.jsonl").lines().count() == 2
                && rig.text(TASKS).lines().count() == 2
        });
        assert!(rig.calls().is_empty(), "nothing is queued without the lock");
    });
    let said: String = children
        .into_iter()
        .map(|c| text(&c.wait_with_output().unwrap().stdout))
        .collect();
    assert_eq!(rig.calls().len(), 1, "one queue call: {said}");
    assert_eq!(rig.outbox().as_object().unwrap().len(), 1);
    assert_eq!(said.matches("codex wake: queued ").count(), 1, "{said}");
    assert_eq!(said.matches("codex wake: closed ").count(), 1, "{said}");
    for mid in &mids {
        let get = json!({"name": "architect_get_reply", "arguments": {"id": mid}, "_meta": {"threadId": THREAD}});
        assert!(rig.serve(&get).contains(TEXT));
    }
}

#[test]
fn what_is_not_the_same_linked_result_is_still_sent() {
    let rig = Rig::new();
    let a = rig.ask(Some(THREAD));
    rig.done(&a, TEXT, TASK);
    let mut want = vec![call(THREAD, TASK, &a, 1, TEXT)];
    // Another text.
    let b = rig.ask(Some(THREAD));
    rig.done(&b, TEXT2, TASK);
    want.push(call(THREAD, TASK, &b, 1, TEXT2));
    // Another thread.
    let c = rig.ask(Some(OTHER));
    rig.done(&c, TEXT, TASK);
    want.push(call(OTHER, TASK, &c, 1, TEXT));
    // Not linked: another task, and none.
    let d = rig.ask(Some(THREAD));
    rig.done(&d, TEXT, TASK2);
    want.push(call(THREAD, TASK2, &d, 1, TEXT));
    let e = rig.ask(Some(THREAD));
    rig.say(&e, TEXT, &[]);
    want.push(sent(THREAD, &full(&e, 1, "", TEXT)));
    // A first send that never started, once and for good.
    for (task, tries) in [("T93", 1), ("T94", 2)] {
        let (first, second) = (rig.ask(Some(THREAD)), rig.ask(Some(THREAD)));
        for _ in 0..tries {
            let o = rig
                .command(&["reply", &first, TEXT, "--done", task])
                .env("CODEX_PUSH_CMD", rig.dir.path().join("missing"))
                .output()
                .unwrap();
            assert!(text(&o.stdout).contains("could not start "));
        }
        rig.done(&second, TEXT, task);
        want.push(call(THREAD, task, &second, 1, TEXT));
        // Now the thread has it, so the first message is closed too.
        rig.done(&first, TEXT, task);
    }
    // And the same linked result is not sent.
    rig.done(&rig.ask(Some(THREAD)), TEXT, TASK);
    assert_eq!(rig.calls(), want);
}

/// Every state after which the thread may have the text; a claim that cannot
/// be understood queues nothing either.
#[test]
fn a_linked_text_that_may_have_arrived_is_not_sent_again() {
    let rig = Rig::new();
    let (a, b) = (rig.ask(Some(THREAD)), rig.ask(Some(THREAD)));
    rig.done(&a, TEXT, TASK);
    let key = format!("{a}-1");
    let claimed = rig.outbox();
    for state in ["queued", "acked", "queuing", "unknown"] {
        let mut rows = claimed.clone();
        rows[&key]["state"] = json!(state);
        fs::write(rig.path(OUTBOX), rows.to_string()).unwrap();
        let said = rig.done(&b, TEXT, TASK);
        assert!(
            said.contains(&format!("closed {b} without")),
            "{state}: {said}"
        );
    }
    // The Python sender's `failed` has no `form` and proves nothing.
    let mut rows = claimed.clone();
    rows[&key] = json!({"id": a, "thread": THREAD, "tries": 1, "state": "failed", "last": 0.0});
    fs::write(rig.path(OUTBOX), rows.to_string()).unwrap();
    let said = rig.done(&b, TEXT, TASK);
    assert!(said.contains(&format!("closed {b} without")), "{said}");
    rows[&key]["state"] = json!("new");
    fs::write(rig.path(OUTBOX), rows.to_string()).unwrap();
    let said = rig.done(&b, TEXT, TASK);
    assert!(
        said.contains(&format!(
            "not sent: the claim for {key} in codex-outbox.json is mal"
        )),
        "{said}"
    );
    assert_eq!(rig.calls(), [call(THREAD, TASK, &a, 1, TEXT)]);
}

/// Whether two messages are linked cannot be known then, so the text waits for
/// the repair; another text could not be a second copy and goes out.
#[test]
fn an_unreadable_task_record_sends_no_second_copy_and_keeps_the_reply() {
    let rig = Rig::new();
    let (a, b) = (rig.ask(Some(THREAD)), rig.ask(Some(THREAD)));
    rig.done(&a, TEXT, TASK);
    let good = rig.text(TASKS);
    // The row of the first message is cut, then the whole file cannot be read.
    fs::write(rig.path(TASKS), &good[..20]).unwrap();
    let why = format!("not sent: {a}-1 has the same text and may be about the same task, but ");
    let said = rig.done(&b, TEXT, TASK);
    assert!(said.contains(&why), "{said}");
    fs::remove_file(rig.path(TASKS)).unwrap();
    fs::create_dir(rig.path(TASKS)).unwrap();
    let said = rig.done(&b, TEXT, TASK);
    assert!(
        said.contains(&why) && said.contains("codex task: "),
        "{said}"
    );
    rig.done(&b, TEXT2, TASK);
    assert_eq!(
        rig.calls(),
        [
            call(THREAD, TASK, &a, 1, TEXT),
            call(THREAD, TASK, &b, 2, TEXT2)
        ]
    );
    fs::remove_dir(rig.path(TASKS)).unwrap();
    fs::write(rig.path(TASKS), &good).unwrap();
    let said = rig.done(&b, TEXT, TASK);
    assert!(said.contains(&format!("closed {b} without")), "{said}");
    assert_eq!(rig.calls().len(), 2);
}

/// A PM report makes both linked messages owed; one text sent once clears both.
#[test]
fn closing_a_linked_message_clears_what_it_is_owed() {
    let rig = Rig::new();
    let (a, b) = (rig.ask(Some(THREAD)), rig.ask(Some(THREAD)));
    for mid in [&a, &b] {
        rig.append(TASKS, &json!({"id": mid, "thread": THREAD, "task": TASK}));
    }
    rig.append(
        "pm-messages.jsonl",
        &json!({"ts": "2001-01-01T00:00:00Z", "session": "pm-example", "kind": "fyi",
            "text": format!("Task: {TASK} | done")}),
    );
    let lines = owed(&rig);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(
        lines[0].contains(&format!(
            "trusty-architect-mcp reply {a} \"<text>\" --done {TASK}; the same text to {b}"
        )),
        "{lines:?}"
    );
    rig.done(&a, TEXT, TASK);
    let lines = owed(&rig);
    assert!(
        lines.len() == 1 && lines[0].contains(&format!("reply {b} \"<text>\" --done {TASK}")),
        "{lines:?}"
    );
    rig.done(&b, TEXT, TASK);
    assert_eq!(owed(&rig), [""; 0]);
    assert_eq!(rig.calls(), [call(THREAD, TASK, &a, 1, TEXT)]);
}

/// A server or a `reply` of the build before reads these files: their rows keep
/// the keys it knows (it never reads the `task` of a claim), and the task record is a file it never opens.
#[test]
fn the_rows_an_older_build_reads_keep_their_keys() {
    let rig = Rig::new();
    let mid = rig.ask(Some(THREAD));
    rig.done(&mid, TEXT, TASK);
    let keys = |v: &Value| -> Vec<String> { v.as_object().unwrap().keys().cloned().collect() };
    let mut claim = keys(&rig.claim());
    claim.sort();
    assert_eq!(
        claim,
        [
            "created", "form", "id", "last", "state", "task", "thread", "tries"
        ]
    );
    for (name, want) in [
        ("mcp-replies.jsonl", &["from", "id", "text", "ts"][..]),
        ("codex-threads.jsonl", &["id", "thread"][..]),
        (TASKS, &["id", "task", "thread", "ts"][..]),
    ] {
        let v: Value = serde_json::from_str(rig.text(name).trim()).unwrap();
        let mut got = keys(&v);
        got.sort();
        assert_eq!(got, want, "{name}");
    }
}
