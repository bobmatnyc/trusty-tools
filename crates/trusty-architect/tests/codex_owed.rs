//! #14516 criterion 6: the hook block names the `reply` commands still owed to
//! Codex threads, read from records in a private temporary inbox.
//!
//! No process runs here and nothing is sent. Every test that expects an empty
//! block also makes one that must not be empty, so none passes on a hook that
//! never looks.

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use trusty_architect::inbox::cursor::{Inbox, Message};
use trusty_architect::inbox::escalate::{SummarySync, inject_block};

/// Made-up thread ids in the shape Codex uses.
const THREAD: &str = "00000000-0000-4000-8000-00000000000a";
const OTHER: &str = "00000000-0000-4000-8000-00000000000b";
const TASK: &str = "zz-T0x@0101";
const TASK2: &str = "zz-T0y@0101";
const MID: &str = "0123456789aa";
const MID2: &str = "0123456789ab";
const TASKS: &str = "codex-tasks.jsonl";
const QUEUE: &str = "pm-messages.jsonl";
const REPLIES: &str = "mcp-replies.jsonl";
const HEAD: &str = "CODEX REPLIES OWED (a PM reported the outcome and the thread that asked has no later reply; an ack does not clear this)";

/// No dashboard.
struct NoSync;

impl SummarySync for NoSync {
    fn sync(&self, _: Option<&str>, _: usize, _: Option<&Message>, _: f64) -> Option<String> {
        None
    }
}

/// `12:00:<sec>` of one made-up day.
fn at(sec: u32) -> String {
    format!("2026-01-01T12:00:{sec:02}Z")
}

struct Rig {
    dir: tempfile::TempDir,
}

impl Rig {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
        }
    }

    /// A message `id` of `thread`, on record for `task`. `reply` records a task
    /// only for a message it finds in the queue, so the queue exists before.
    fn asked(&self, id: &str, thread: &str, task: &str) {
        if !self.path(QUEUE).exists() {
            self.report(0, "An earlier message.");
        }
        self.append(
            TASKS,
            &json!({"id": id, "thread": thread, "task": task, "ts": at(0)}),
        );
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn append(&self, name: &str, row: &Value) {
        self.append_text(name, &format!("{row}\n"));
    }

    fn append_text(&self, name: &str, text: &str) {
        let old = fs::read_to_string(self.path(name)).unwrap_or_default();
        fs::write(self.path(name), old + text).unwrap();
    }

    /// A PM report; the kind `fyi` keeps it out of the unread block.
    fn report(&self, sec: u32, text: &str) {
        self.append(
            QUEUE,
            &json!({"ts": at(sec), "session": "pm-example", "kind": "fyi", "text": text}),
        );
    }

    fn reply(&self, sec: u32, id: &str) {
        self.append(
            REPLIES,
            &json!({"ts": at(sec), "id": id, "from": "architect", "text": "some answer"}),
        );
    }

    fn inbox(&self) -> Inbox {
        Inbox {
            dir: self.dir.path().to_path_buf(),
        }
    }

    /// The hook's block; empty when it shows nothing.
    fn block(&self) -> String {
        inject_block(&self.inbox(), 1_767_268_800.0, &NoSync)
            .unwrap()
            .unwrap_or_default()
    }

    /// The lines of the block that name a `reply` command for a task.
    fn commands(&self) -> Vec<String> {
        let block = self.block();
        let owed = block
            .lines()
            .filter(|l| l.contains("): trusty-architect-mcp reply "));
        owed.map(str::to_owned).collect()
    }

    /// The id of the newest PM message.
    fn last_report(&self) -> String {
        self.inbox().messages().last().unwrap().id.clone()
    }
}

/// The command line for the newest report.
fn owed(rig: &Rig, state: &str, id: &str, task: &str) -> String {
    let flag = if state == "done" { "--done" } else { "--task" };
    format!(
        "{task} {state} (PM message {}): trusty-architect-mcp reply {id} \"<text>\" {flag} {task}",
        rig.last_report()
    )
}

#[test]
fn an_outcome_is_owed_until_a_later_reply_also_after_the_ack() {
    let rig = Rig::new();
    rig.asked(MID, THREAD, TASK);
    // Stored before the report, and in the very second of it.
    rig.reply(1, MID);
    rig.reply(5, MID);
    assert_eq!(rig.block(), "", "no report yet");
    rig.append(
        QUEUE,
        &json!({"ts": at(5), "session": "pm-example", "kind": "done",
            "text": format!("The change is merged. Task: {TASK} | done")}),
    );
    let line = owed(&rig, "done", MID, TASK);
    let unread = rig.block();
    assert!(unread.contains("PM MESSAGES UNREAD"), "{unread}");
    assert!(unread.ends_with(&format!("\n{HEAD}\n{line}")), "{unread}");
    // The ack ends the unread block, not the debt.
    rig.append("pm-acks.jsonl", &json!({"id": rig.last_report()}));
    assert_eq!(rig.block(), format!("{HEAD}\n{line}"));
    // A reply to another message pays nothing.
    rig.reply(9, MID2);
    assert_eq!(rig.commands(), [line]);
    rig.reply(6, MID);
    assert_eq!(rig.block(), "");
    // The next outcome is owed again.
    rig.report(20, &format!("Task: {TASK} | blocked"));
    assert_eq!(rig.commands(), [owed(&rig, "blocked", MID, TASK)]);
}

#[test]
fn only_an_explicit_mark_is_owed() {
    let rig = Rig::new();
    rig.asked(MID, THREAD, TASK);
    rig.asked(MID2, THREAD, "T93");
    for text in [
        format!("Half of it is done. Task: {TASK}"),
        format!("Task: {TASK} done"),
        format!("Task: {TASK} | done: tests | est: 2h | remaining: 1h | pct: 50"),
        format!("Task: {TASK} | done with part 1"),
        format!("Task: {TASK} | done so far"),
        format!("Task: {TASK} | done so far: the tests"),
        format!("Task: {TASK} | done 3 of 5"),
        format!("Task: {TASK} | nearly done: the tests"),
        format!("Task: {TASK} | progress"),
        format!("Task: {TASK} | not done"),
        // A standing task.
        format!("Task: {TASK} | standing"),
        format!("Task: {TASK} | standing | done"),
        format!("Task: {TASK} | standing | done: the daily run"),
        // Ledger ids are reused: another stamp, or none, is another task.
        "Task: zz-T0x@0202 | done".to_owned(),
        "Task: zz-T0x | done".to_owned(),
        // No Codex message asked for this one.
        format!("Task: {TASK2} | done"),
        // The mark must stand on the line of its task.
        format!("Task: {TASK}\n| done"),
    ] {
        rig.report(5, &text);
        assert_eq!(rig.block(), "", "{text}");
    }
    // Who else may write a mark: nobody but a PM.
    let marked = format!("Task: {TASK} | done");
    let mcp = |sender: &str| {
        json!({"ts": at(5), "session": format!("mcp:{sender}"), "kind": "fyi", "source": "mcp",
            "sender": sender, "nonce": "00000001", "text": marked})
    };
    rig.append(QUEUE, &mcp("codex"));
    rig.append(
        QUEUE,
        &json!({"ts": at(5), "session": "pm-example", "kind": "fyi",
            "source": "owner-panel", "text": marked}),
    );
    assert!(rig.commands().is_empty());
    rig.append(QUEUE, &mcp("tm-example"));
    assert_eq!(rig.commands(), [owed(&rig, "done", MID, TASK)]);
    // Each state, with a full stop; the newest counts.
    for state in ["failed", "blocked", "done"] {
        rig.report(6, &format!("Stopped.\nTask: {TASK} | {state}."));
        assert_eq!(rig.commands(), [owed(&rig, state, MID, TASK)]);
    }
    // The same with what was done, which may hold colons, bars and full stops.
    for state in ["failed", "blocked", "done"] {
        rig.report(6, &format!("Task: {TASK} | {state}: 3 of 5. See: a | b"));
        assert_eq!(rig.commands(), [owed(&rig, state, MID, TASK)]);
    }
    rig.report(
        6,
        &format!("Task: {TASK} | done: all | est: 2h | remaining: 0h | pct: 100"),
    );
    assert_eq!(rig.commands(), [owed(&rig, "done", MID, TASK)]);
    // Two marks in one line count each on its own, bare or with text.
    for (first, second) in [("failed.", "done"), ("failed: no disk.", "done: merged")] {
        rig.report(7, &format!("Task: {TASK} | {first} Task: T93 | {second}"));
        assert_eq!(
            rig.commands(),
            [
                owed(&rig, "failed", MID, TASK),
                owed(&rig, "done", MID2, "T93")
            ]
        );
    }
}

#[test]
fn each_thread_that_asked_is_owed_one_reply() {
    let rig = Rig::new();
    let linked = "0123456789ac";
    rig.asked(MID, THREAD, TASK);
    rig.asked(MID2, OTHER, TASK);
    rig.asked(linked, THREAD, TASK);
    // The same row twice is one message.
    rig.asked(MID2, OTHER, TASK);
    for sec in [5, 6] {
        // The second report of one outcome asks for no second reply.
        rig.report(sec, &format!("Report {sec}. Task: {TASK} | done"));
    }
    let first = owed(&rig, "done", MID, TASK);
    let second = owed(&rig, "done", MID2, TASK);
    assert_eq!(
        rig.commands(),
        [
            format!("{first}; the same text to {linked} closes it too"),
            second.clone()
        ]
    );
    // A reply to one thread leaves the other's.
    rig.reply(8, MID);
    rig.reply(8, linked);
    assert_eq!(rig.commands(), [second]);
    rig.reply(8, MID2);
    assert_eq!(rig.block(), "");
}

#[test]
fn an_unreadable_record_is_reported_and_not_read_as_nothing_owed() {
    let rig = Rig::new();
    rig.asked(MID, THREAD, TASK);
    rig.report(5, &format!("Task: {TASK} | done"));
    let line = owed(&rig, "done", MID, TASK);

    // A row that is cut, or holds what no writer wrote; the good row still counts.
    let good = fs::read_to_string(rig.path(TASKS)).unwrap();
    for bad in [
        "{\"id\": \"0123".to_owned(),
        json!({"id": MID, "thread": THREAD}).to_string(),
        json!({"id": MID, "thread": "--help", "task": TASK}).to_string(),
        json!({"id": MID, "thread": THREAD, "task": "$(id)"}).to_string(),
        json!({"id": "../x", "thread": THREAD, "task": TASK}).to_string(),
    ] {
        fs::write(rig.path(TASKS), format!("{bad}\n{good}")).unwrap();
        let block = rig.block();
        assert!(
            block.starts_with("CODEX REPLIES OWED: 1 rows of codex-tasks.jsonl cannot be read"),
            "{bad}: {block}"
        );
        assert_eq!(rig.commands(), [line.as_str()], "{bad}");
        // With no good row left it still says so.
        fs::write(rig.path(TASKS), &bad).unwrap();
        let block = rig.block();
        assert!(block.contains("cannot be read"), "{bad}: {block}");
    }
    fs::write(rig.path(TASKS), &good).unwrap();

    // A cut report that names the task; one that names another says nothing.
    let queue = fs::read_to_string(rig.path(QUEUE)).unwrap();
    fs::write(
        rig.path(QUEUE),
        format!("{{\"text\": \"Task: {TASK2} | do\n"),
    )
    .unwrap();
    assert_eq!(rig.block(), "");
    fs::write(
        rig.path(QUEUE),
        format!("{{\"text\": \"Task: {TASK} | do\n"),
    )
    .unwrap();
    let block = rig.block();
    assert!(
        block.starts_with("CODEX REPLIES OWED: 1 rows of pm-messages.jsonl that name a task"),
        "{block}"
    );
    fs::write(rig.path(QUEUE), &queue).unwrap();

    // A report without a readable time is owed whatever was replied.
    fs::write(rig.path(QUEUE), queue.replace(&at(5), "some day")).unwrap();
    rig.reply(9, MID);
    assert_eq!(rig.commands(), [owed(&rig, "done", MID, TASK)]);
    fs::write(rig.path(QUEUE), &queue).unwrap();
    assert_eq!(rig.block(), "", "paid once the time can be read");

    // Each file unreadable as a whole: a directory stands in its place.
    for name in [REPLIES, QUEUE, TASKS] {
        fs::remove_file(rig.path(name)).unwrap();
        fs::create_dir(rig.path(name)).unwrap();
        let block = rig.block();
        assert!(
            block.starts_with(&format!(
                "CODEX REPLIES OWED: not known, {name} cannot be read: "
            )),
            "{name}: {block}"
        );
    }
}

/// A task on record proves there was a queue, so a missing one was lost.
#[test]
fn a_lost_queue_is_not_known_and_a_new_inbox_owes_nothing() {
    let rig = Rig::new();
    assert_eq!(rig.block(), "", "no task and no queue yet");

    rig.asked(MID, THREAD, TASK);
    assert_eq!(rig.block(), "", "the queue holds no report");
    let not_known = |what: &str| {
        let block = rig.block();
        assert!(
            block.starts_with(&format!(
                "CODEX REPLIES OWED: not known, {QUEUE} cannot be read: "
            )),
            "{what}: {block}"
        );
    };
    fs::remove_file(rig.path(QUEUE)).unwrap();
    not_known("lost");
    fs::create_dir(rig.path(QUEUE)).unwrap();
    not_known("a directory");
}

/// An inbox as builds before `codex-tasks.jsonl` left it.
#[test]
fn an_inbox_without_task_records_shows_nothing_owed() {
    let rig = Rig::new();
    rig.append("codex-threads.jsonl", &json!({"id": MID, "thread": THREAD}));
    rig.report(5, &format!("Task: {TASK} | done"));
    rig.reply(1, MID);
    assert_eq!(rig.block(), "");
    rig.asked(MID, THREAD, TASK);
    assert_eq!(rig.commands(), [owed(&rig, "done", MID, TASK)]);
}

/// The inbox of `n` Codex messages, each with its own task, report and reply;
/// every reply but ten is later than its report.
fn grown(n: usize) -> Rig {
    let rig = Rig::new();
    let (mut tasks, mut queue, mut replies) = (String::new(), String::new(), String::new());
    for i in 0..n {
        let (id, task) = (format!("{i:012x}"), format!("z{i:06}-T0x@0101"));
        let sec = if i.is_multiple_of(n / 10) { 1 } else { 9 };
        tasks += &format!("{}\n", json!({"id": id, "thread": THREAD, "task": task}));
        let said = format!("Task: {task} | done");
        queue += &format!("{}\n", json!({"ts": at(5), "kind": "fyi", "text": said}));
        replies += &format!("{}\n", json!({"ts": at(sec), "id": id, "text": "answer"}));
    }
    fs::write(rig.path(TASKS), tasks).unwrap();
    fs::write(rig.path(QUEUE), queue).unwrap();
    fs::write(rig.path(REPLIES), replies).unwrap();
    rig
}

/// Why: the hook runs on every prompt and tool call (#14597).
/// What: 20,000 messages must take less than 8 times as long as 5,000: about 4
/// when linear, about 16 when quadratic. Each size keeps its fastest of three.
/// Test: this test.
#[test]
fn the_hook_block_grows_linearly_with_the_inbox() {
    let (small, large) = (grown(5_000), grown(20_000));
    let time = |rig: &Rig| {
        let start = Instant::now();
        assert_eq!(rig.commands().len(), 10);
        start.elapsed()
    };
    let (mut s, mut l) = (Duration::MAX, Duration::MAX);
    for _ in 0..3 {
        s = s.min(time(&small));
        l = l.min(time(&large));
    }
    let ratio = l.as_secs_f64() / s.as_secs_f64();
    println!("5,000 messages {s:?}, 20,000 messages {l:?}, ratio {ratio:.1}");
    assert!(ratio < 8.0, "ratio {ratio:.1} ({l:?} against {s:?})");
}
