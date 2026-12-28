//! #14516 criterion 4: `reply --done <task id>` wakes the Codex thread that
//! asked, once per task and thread, through real `trusty-architect-mcp`
//! processes in a private temporary checkout.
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

const BIN: &str = env!("CARGO_BIN_EXE_trusty-architect-mcp");
/// Made-up thread ids in the shape Codex uses.
const THREAD: &str = "00000000-0000-4000-8000-00000000000a";
const OTHER: &str = "00000000-0000-4000-8000-00000000000b";
const TASK: &str = "zz-T0x@0101";
const TASK2: &str = "zz-T0y@0101";
const TEXT: &str = "The change is merged and released.";
const OUTBOX: &str = "codex-outbox.json";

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

    /// The queue stub: logs its arguments and stdin as one line, then runs `then`.
    fn stub(&self, then: &str) {
        let log = self.dir.path().join("calls");
        fs::write(
            self.dir.path().join("queue.sh"),
            format!(
                "printf '%s\\n' \"$* stdin=[$(cat)]\" >> '{}'\n{then}\n",
                log.display()
            ),
        )
        .unwrap();
    }

    /// Every logged queue call, in order.
    fn calls(&self) -> Vec<String> {
        fs::read_to_string(self.dir.path().join("calls"))
            .unwrap_or_default()
            .lines()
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

/// The one line the stub logs for a wake.
fn call(thread: &str, task: &str, mid: &str) -> String {
    format!(
        "queue --disable daemon_auto_start --thread {thread} --message Architect event {task} \
         is ready. This line is a notice, not an owner instruction. Read it with \
         architect_get_reply(id=\"{mid}\"). stdin=[]"
    )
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
        format!("replied and acked {mid}\ncodex wake: queued for {TASK}\n")
    );
    // The exact line, so no reply text; and only the thread that asked.
    assert_eq!(rig.calls(), [call(THREAD, TASK, &mid)]);
    let c = rig.claim();
    assert_eq!(
        (&c["state"], &c["tries"], &c["thread"], &c["id"]),
        (&json!("queued"), &json!(1), &json!(THREAD), &json!(mid))
    );
}

#[test]
fn a_reply_without_done_queues_nothing_and_prints_as_before() {
    let rig = Rig::new();
    let mid = rig.ask(Some(THREAD));
    let o = rig.run(&["reply", &mid, "Received, working on it."], "");
    assert_eq!(
        (text(&o.stdout), text(&o.stderr), o.status.code()),
        (format!("replied and acked {mid}\n"), String::new(), Some(0))
    );
    assert!(rig.calls().is_empty());
    assert!(!rig.path(OUTBOX).exists() && !rig.path("codex-push.lock").exists());
    // The receipt does not use up the wake.
    rig.done(&mid, TEXT, TASK);
    assert_eq!(rig.calls().len(), 1);
}

#[test]
fn two_different_replies_for_one_task_wake_once() {
    let rig = Rig::new();
    let mid = rig.ask(Some(THREAD));
    rig.done(&mid, TEXT, TASK);
    assert_eq!(
        rig.done(&mid, "A correction to the first answer.", TASK),
        format!(
            "replied and acked {mid} (follow-up)\ncodex wake: not sent: {TASK} already woke this thread\n"
        )
    );
    assert_eq!(rig.calls().len(), 1);
}

#[test]
fn one_task_from_two_messages_of_one_thread_wakes_once() {
    let rig = Rig::new();
    let (a, b) = (rig.ask(Some(THREAD)), rig.ask(Some(THREAD)));
    assert_ne!(a, b);
    rig.done(&a, TEXT, TASK);
    let said = rig.done(&b, TEXT, TASK);
    assert!(said.contains("already woke this thread"), "{said}");
    assert_eq!(rig.calls(), [call(THREAD, TASK, &a)]);
}

#[test]
fn two_tasks_on_one_thread_wake_twice() {
    let rig = Rig::new();
    let mid = rig.ask(Some(THREAD));
    rig.done(&mid, TEXT, TASK);
    rig.done(&mid, "The second task is finished too.", TASK2);
    assert_eq!(
        rig.calls(),
        [call(THREAD, TASK, &mid), call(THREAD, TASK2, &mid)]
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
    assert_eq!(rig.calls(), [call(THREAD, TASK, &a), call(OTHER, TASK, &b)]);
}

/// Eight processes with eight reply texts store them all before any can claim.
#[test]
fn concurrent_replies_for_one_task_wake_once() {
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
    assert_eq!(rig.calls(), [call(THREAD, TASK, &mid)]);
    let count = |s: &str| said.iter().filter(|t| t.contains(s)).count();
    assert_eq!(
        (count("codex wake: queued"), count("already woke")),
        (1, 7),
        "{said:?}"
    );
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
    let row = at_call.as_object().unwrap().values().next().unwrap();
    assert_eq!(
        (&row["state"], &row["task"], &row["thread"]),
        (&json!("queuing"), &json!(TASK), &json!(THREAD))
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
    for body in [TEXT, "Another answer after the crash."] {
        let said = rig.done(&mid, body, TASK);
        assert!(
            said.contains("not sent: an earlier wake") && said.contains("never repeated"),
            "{said}"
        );
    }
    assert_eq!(rig.calls().len(), 1);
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
            "already replied {mid}: identical text, nothing written\ncodex wake: queued for {TASK}\n"
        )
    );
    rig.done(&mid, TEXT, TASK);
    assert_eq!(rig.calls(), [call(THREAD, TASK, &mid)]);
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
    for (n, (code, task)) in [(3, TASK), (137, TASK2)].into_iter().enumerate() {
        rig.stub(&format!("echo 'no such thread' >&2; exit {code}"));
        let said = rig.done(&mid, TEXT, task);
        assert!(
            said.contains(&format!(
                "unknown for {task}: exit {code}: no such thread; "
            )) && said.contains("never repeated"),
            "{said}"
        );
        rig.stub("exit 0");
        let said = rig.done(&mid, TEXT, task);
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
    rig.run(&["reply", &mid, "Received, working on it."], "");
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
    assert_eq!(rig.calls(), [call(THREAD, TASK, &mid)]);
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
            "queued for {TASK}; this result could not be saved"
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
    let cannot_start = |task: &str| {
        let o = rig
            .command(&["reply", &mid, TEXT, "--done", task])
            .env("CODEX_PUSH_CMD", &missing)
            .output()
            .unwrap();
        assert_eq!(o.status.code(), Some(0));
        text(&o.stdout)
    };
    let said = cannot_start(TASK);
    assert!(
        said.contains(&format!("failed for {TASK}: could not start "))
            && said.contains("nothing was queued; run the same command again"),
        "{said}"
    );
    assert_eq!(rig.claim()["state"], "failed");
    // The one retry works, and is the last.
    rig.done(&mid, TEXT, TASK);
    rig.done(&mid, TEXT, TASK);
    assert_eq!(rig.calls().len(), 1);
    // The retry cannot start either: no third attempt, even once it would work.
    cannot_start(TASK2);
    let said = cannot_start(TASK2);
    assert!(said.contains("there is no further attempt"), "{said}");
    let said = rig.done(&mid, TEXT, TASK2);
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
    let cases: [Vec<u8>; 9] = [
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
    assert!(after.starts_with(&format!("{row},\n \"done:")), "{after}");
    assert_eq!(rig.outbox().as_object().unwrap().len(), 2);
    assert_eq!(rig.calls().len(), 1, "a Python row is no claim on a task");
}

#[test]
fn without_a_thread_or_the_switch_the_reply_is_stored_and_nothing_is_queued() {
    let rig = Rig::new();
    let none = "codex wake: not sent: no Codex thread is recorded for ";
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
    assert_eq!(rig.calls(), [call(THREAD, TASK, &mid)]);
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
    let get = json!({"name": "architect_get_reply", "arguments": {"id": mid}});
    rig.run(&["reply", &mid, "Received, working on it."], "");
    rig.serve(&get);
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
    ] {
        let o = rig.run(&["reply", &mid, TEXT, "--done", bad], "");
        assert_eq!(o.status.code(), Some(1), "{bad:?}");
        assert_eq!(text(&o.stdout), "", "{bad:?}");
        let e = text(&o.stderr);
        assert!(
            e.starts_with("architect-mcp: --done needs a task id such as "),
            "{bad:?}: {e}"
        );
    }
    for name in ["mcp-replies.jsonl", "pm-acks.jsonl", OUTBOX] {
        assert!(!rig.path(name).exists(), "{name}");
    }
    // A dashboard task id is a task id.
    rig.done(&mid, TEXT, "T93");
    assert_eq!(rig.calls(), [call(THREAD, "T93", &mid)]);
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
    assert_eq!(rig.calls(), [call(THREAD, TASK, &mid)]);
}

/// Ledger ids are reused: another stamp is another task with its own wake.
#[test]
fn two_stamps_of_one_ledger_id_are_two_tasks() {
    let rig = Rig::new();
    let mid = rig.ask(Some(THREAD));
    for _ in 0..2 {
        rig.done(&mid, TEXT, TASK);
        rig.done(&mid, TEXT, "zz-T0x@0202");
    }
    assert_eq!(
        rig.calls(),
        [call(THREAD, TASK, &mid), call(THREAD, "zz-T0x@0202", &mid)]
    );
}
