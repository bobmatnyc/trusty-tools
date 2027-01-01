//! #14516: one IL formatter behind both entry points, `reply` (the Architect by
//! hand) and `forward` (a PM's outcome, the automatic path), through real
//! `trusty-architect-mcp` processes in a private temporary checkout.
//!
//! `CODEX_PUSH_CMD` is the shell stand-in of `tests/codex_stand_in`; the real
//! `codex` never runs. A test that expects no call also makes one that must
//! happen, or counts the one that did.

use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};
use trusty_architect::inbox::cursor::Inbox;

mod codex_stand_in;

const BIN: &str = env!("CARGO_BIN_EXE_trusty-architect-mcp");
/// Made-up thread ids in the shape Codex uses.
const THREAD: &str = "00000000-0000-4000-8000-00000000000a";
const OTHER: &str = "00000000-0000-4000-8000-00000000000b";
const TASK: &str = "zz-T0x@0101";
const TASK2: &str = "zz-T0y@0101";
/// The structured outcome both entry points carry: an IL body of `TASK`.
const TEXT: &str = "type: result\ntask: zz-T0x@0101\ndone: The change is merged and released.\nevidence: the release log";
const OUTBOX: &str = "codex-outbox.json";

struct Rig {
    dir: tempfile::TempDir,
}

impl Rig {
    /// A checkout with the switch on, both threads pinned and a stub that exits 0.
    fn new() -> Self {
        let rig = Self {
            dir: tempfile::tempdir().unwrap(),
        };
        fs::create_dir_all(rig.path("")).unwrap();
        fs::write(rig.path("codex-push.on"), "").unwrap();
        codex_stand_in::pin(rig.dir.path(), &[THREAD, OTHER]);
        codex_stand_in::hook(rig.dir.path());
        codex_stand_in::stub(rig.dir.path(), "exit 0");
        rig
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join("inbox").join(name)
    }

    /// The file's text; empty when it does not exist.
    fn text(&self, name: &str) -> String {
        fs::read_to_string(self.path(name)).unwrap_or_default()
    }

    /// Every logged queue call, in order.
    fn calls(&self) -> Vec<String> {
        fs::read_to_string(self.dir.path().join("calls"))
            .unwrap_or_default()
            .split_terminator('\u{1e}')
            .map(str::to_owned)
            .collect()
    }

    /// A `CODEX_PUSH_CMD` that answers both questions of one run and is gone
    /// before the queue command, which therefore cannot start.
    fn vanishing(&self) -> String {
        let dir = self.dir.path();
        let (link, script) = (dir.join("shell"), dir.join("vanish.sh"));
        let _ = fs::remove_file(&link);
        let _ = fs::remove_file(dir.join("first"));
        std::os::unix::fs::symlink("/bin/sh", &link).unwrap();
        fs::write(
            &script,
            format!(
                "if [ -e '{0}/first' ]; then rm '{0}/first' '{0}/shell'; else : > '{0}/first'; fi\n\
                 . '{0}/queue.sh'\n",
                dir.display()
            ),
        )
        .unwrap();
        format!("'{}' '{}'", link.display(), script.display())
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
            .env("CODEX_HOME", codex_stand_in::home(self.dir.path()))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        c
    }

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

    /// A message of `THREAD` with this text, sent through the server: its id.
    fn ask_with(&self, said: &str) -> String {
        let p = json!({"name": "architect_send", "arguments": {"text": said, "sender": "codex"},
            "_meta": {"threadId": THREAD}});
        let answer = self.serve(&p);
        answer.strip_prefix("queued id=").unwrap()[..12].to_owned()
    }

    /// A message of `THREAD` that names no task.
    fn ask(&self) -> String {
        self.ask_with("please finish this")
    }

    /// A PM's message with this text in the queue: its id.
    fn pm_message(&self, said: &str) -> String {
        let row = json!({"ts": "2026-12-30T12:00:00Z", "session": "pm-example",
            "sender": "pm-example", "kind": "result", "text": said});
        let mut f = fs::File::options()
            .append(true)
            .create(true)
            .open(self.path("pm-messages.jsonl"))
            .unwrap();
        writeln!(f, "{row}").unwrap();
        let inbox = Inbox { dir: self.path("") };
        inbox.messages().last().unwrap().id.clone()
    }

    /// `reply <mid> <body>` with these further arguments.
    fn reply(&self, mid: &str, body: &str, more: &[&str]) -> Output {
        self.run(&[&["reply", mid, body][..], more].concat(), "")
    }

    /// `forward --task <task> <mid> <pm>`.
    fn forward(&self, mid: &str, pm: &str, task: &str) -> Output {
        self.run(&["forward", "--task", task, mid, pm], "")
    }

    /// The one claim in the outbox.
    fn claim(&self) -> Value {
        let rows: Value = serde_json::from_str(&self.text(OUTBOX)).unwrap();
        let rows = rows.as_object().unwrap();
        assert_eq!(rows.len(), 1, "{rows:?}");
        rows.values().next().unwrap().clone()
    }

    /// The ack rows of the PM queue that name `id`.
    fn pm_acks(&self, id: &str) -> usize {
        self.text("pm-acks.jsonl")
            .lines()
            .filter(|l| l.contains(id))
            .count()
    }
}

fn text(b: &[u8]) -> String {
    String::from_utf8(b.to_vec()).unwrap()
}

/// Exit code and stdout of a run that must say nothing on stderr.
fn ok(o: &Output) -> String {
    assert_eq!((o.status.code(), text(&o.stderr)), (Some(0), String::new()));
    text(&o.stdout)
}

/// The message of the one queue call to `THREAD`, the message id as `<mid>`.
fn the_message(rig: &Rig, mid: &str) -> String {
    let calls = rig.calls();
    assert_eq!(calls.len(), 1, "{calls:?}");
    let head = format!("queue --disable daemon_auto_start --thread {THREAD} --message ");
    let message = calls[0].strip_prefix(&head).unwrap();
    message
        .strip_suffix(" stdin=[]")
        .unwrap()
        .replace(mid, "<mid>")
}

/// The `== full` message of `tests/fixtures/codex_frames/paths.txt`.
fn golden_full() -> String {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/codex_frames/paths.txt");
    let all = fs::read_to_string(path).unwrap();
    let from = all.strip_prefix("== full\n").unwrap();
    from[..from.find("\n== ").unwrap()].to_owned()
}

/// The same structured body through the real `reply` entry and the real
/// `forward` entry gives the same bytes, and those of the golden.
#[test]
fn the_same_body_by_reply_and_by_forward_is_one_inline_message() {
    let by_hand = Rig::new();
    let mid = by_hand.ask();
    let said = ok(&by_hand.reply(&mid, TEXT, &["--task", TASK]));
    assert_eq!(
        said,
        format!("replied and acked {mid}\ncodex wake: queued {mid}-1 in full\n")
    );
    let manual = the_message(&by_hand, &mid);

    let automatic = Rig::new();
    let mid = automatic.ask();
    let pm = automatic.pm_message(TEXT);
    let said = ok(&automatic.forward(&mid, &pm, TASK));
    assert_eq!(
        said,
        format!(
            "replied and acked {mid}\ncodex wake: queued {mid}-1 in full\nacked 1 of 1 (no reply sent)\n"
        )
    );
    let forwarded = the_message(&automatic, &mid);

    assert_eq!(manual, forwarded);
    assert_eq!(forwarded, golden_full());
    for banned in [
        "answer:",
        "Architect |",
        "type: reference",
        "evidence: reported by",
    ] {
        assert!(!forwarded.contains(banned), "{banned:?} in {forwarded:?}");
    }
    // The PM message is answered by the forward, once.
    assert_eq!(automatic.pm_acks(&pm), 1);
}

/// A titled, mixed or prose text is refused before it is stored, exit 1,
/// on both entry points; nothing is stored, claimed, sent or acked.
#[test]
fn a_titled_or_prose_reply_is_refused_before_it_is_stored_on_both_entry_points() {
    let rig = Rig::new();
    let mid = rig.ask();
    let refusal = |why: &str| {
        format!("architect-mcp: the reply is no IL body of {TASK}: {why}; no reply written\n")
    };
    let titled = format!("Architect | merged\n{TEXT}");
    let answer = TEXT.replace("type: result", "answer: Architect | merged");
    let cases = [
        (titled.as_str(), "not_a_field (line 1)"),
        (answer.as_str(), "unknown_field (field 'answer', line 1)"),
        (
            "Merged and released, see the release log.",
            "not_a_field (line 1)",
        ),
    ];
    let mut pms = Vec::new();
    for (body, why) in cases {
        let o = rig.reply(&mid, body, &["--task", TASK]);
        assert_eq!(
            (o.status.code(), text(&o.stdout), text(&o.stderr)),
            (Some(1), String::new(), refusal(why)),
            "reply: {body}"
        );
        let pm = rig.pm_message(body);
        let o = rig.forward(&mid, &pm, TASK);
        assert_eq!(
            (o.status.code(), text(&o.stdout), text(&o.stderr)),
            (Some(1), String::new(), refusal(why)),
            "forward: {body}"
        );
        pms.push(pm);
    }
    assert_eq!(rig.text("mcp-replies.jsonl"), "");
    assert!(rig.calls().is_empty() && !rig.path(OUTBOX).exists());
    for id in pms.iter().chain([&mid]) {
        assert_eq!(rig.pm_acks(id), 0, "{id}");
    }
    // The same entry points do store and send a body of the task.
    let pm = rig.pm_message(TEXT);
    assert!(ok(&rig.forward(&mid, &pm, TASK)).contains("queued "));
    assert_eq!(rig.calls().len(), 1);
}

/// The trusted binding: a body of another task than `--task`, and a `--task`
/// other than the one the message names, are refused on both entry points.
#[test]
fn a_body_of_another_task_is_refused_on_both_entry_points() {
    let rig = Rig::new();
    let mid = rig.ask();
    let wrong = format!(
        "architect-mcp: the reply is no IL body of {TASK2}: wrong_task (field 'task', line 2); no reply written\n"
    );
    let o = rig.reply(&mid, TEXT, &["--task", TASK2]);
    assert_eq!((o.status.code(), text(&o.stderr)), (Some(1), wrong.clone()));
    let pm = rig.pm_message(TEXT);
    let o = rig.forward(&mid, &pm, TASK2);
    assert_eq!((o.status.code(), text(&o.stderr)), (Some(1), wrong));

    // The message names its task; another `--task` is refused, with its own body too.
    let named = rig.ask_with("type: request\ntask: zz-T0x@0101\nneed: the release");
    let other = TEXT.replace(TASK, TASK2);
    let mismatch = format!(
        "architect-mcp: the task {TASK2} is not the task {TASK} that the message names (field 'task'); no reply written\n"
    );
    let o = rig.reply(&named, &other, &["--task", TASK2]);
    assert_eq!(
        (o.status.code(), text(&o.stderr)),
        (Some(1), mismatch.clone())
    );
    let pm2 = rig.pm_message(&other);
    let o = rig.forward(&named, &pm2, TASK2);
    assert_eq!((o.status.code(), text(&o.stderr)), (Some(1), mismatch));
    assert_eq!(rig.text("mcp-replies.jsonl"), "");
    assert!(rig.calls().is_empty());
    // Without a flag the reply is bound to the task the message names.
    let said = ok(&rig.reply(&named, TEXT, &[]));
    assert!(
        said.ends_with(&format!("queued {named}-1 in full\n")),
        "{said}"
    );
    assert!(rig.calls()[0].contains(&format!(" | task {TASK}]\n{TEXT} stdin=[]")));
}

/// The fleet's legacy request: a `Task: X@MMDD` header line over prose.
const LEGACY: &str = "Task: zz-T0x@0101. Please finish the release.\nThe notes are in the log.";

/// #14516: a legacy `Task:` header names its task like an IL `task` field: a
/// `--task` of another task is refused on both entry points, even with a body
/// of that other task, and nothing is stored, sent or acked.
#[test]
fn a_legacy_task_header_refuses_another_flag_on_both_entry_points() {
    let rig = Rig::new();
    let mid = rig.ask_with(LEGACY);
    let other = TEXT.replace(TASK, TASK2);
    let mismatch = refused(&format!(
        "the task {TASK2} is not the task {TASK} that the message names (field 'task')"
    ));
    let o = rig.reply(&mid, &other, &["--task", TASK2]);
    assert_eq!(
        (o.status.code(), text(&o.stdout), text(&o.stderr)),
        (Some(1), String::new(), mismatch.clone())
    );
    let pm = rig.pm_message(&other);
    let o = rig.forward(&mid, &pm, TASK2);
    assert_eq!(
        (o.status.code(), text(&o.stdout), text(&o.stderr)),
        (Some(1), String::new(), mismatch)
    );
    assert_eq!(rig.text("mcp-replies.jsonl"), "");
    assert!(rig.calls().is_empty() && !rig.path(OUTBOX).exists());
    assert_eq!(rig.pm_acks(&mid) + rig.pm_acks(&pm), 0);
}

/// #14516: a `--task` that is the task of the legacy header binds, on both entry points.
#[test]
fn a_legacy_task_header_binds_its_own_flag_on_both_entry_points() {
    // Two rigs: one text for one task to one thread is sent once (linked messages).
    let by_hand = Rig::new();
    let mid = by_hand.ask_with(LEGACY);
    let said = ok(&by_hand.reply(&mid, TEXT, &["--task", TASK]));
    assert!(
        said.ends_with(&format!("queued {mid}-1 in full\n")),
        "{said}"
    );
    let manual = the_message(&by_hand, &mid);

    let automatic = Rig::new();
    let mid = automatic.ask_with(LEGACY);
    let pm = automatic.pm_message(TEXT);
    let said = ok(&automatic.forward(&mid, &pm, TASK));
    assert!(
        said.contains(&format!("queued {mid}-1 in full\n")),
        "{said}"
    );
    let forwarded = the_message(&automatic, &mid);

    assert_eq!(manual, forwarded);
    assert_eq!(forwarded, golden_full());
    assert_eq!(automatic.pm_acks(&pm), 1);
}

/// #14516: a request with no task line names no task, so the flag binds, on
/// both entry points, whichever task it names.
#[test]
fn a_request_with_no_task_line_binds_the_flag_on_both_entry_points() {
    let rig = Rig::new();
    let asked = "Release notes\nPlease finish the release.";
    let other = TEXT.replace(TASK, TASK2);
    let by_hand = rig.ask_with(asked);
    let said = ok(&rig.reply(&by_hand, &other, &["--task", TASK2]));
    assert!(
        said.ends_with(&format!("queued {by_hand}-1 in full\n")),
        "{said}"
    );
    let by_pm = rig.ask_with(asked);
    let pm = rig.pm_message(TEXT);
    let said = ok(&rig.forward(&by_pm, &pm, TASK));
    assert!(
        said.contains(&format!("queued {by_pm}-1 in full\n")),
        "{said}"
    );
    let calls = rig.calls();
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert!(calls[0].contains(&format!(" | task {TASK2}]\n{other} stdin=[]")));
    assert!(calls[1].contains(&format!(" | task {TASK}]\n{TEXT} stdin=[]")));
}

/// #14516: a `Task:` line that names no task that can be read refuses every
/// flag, the task it seems to name too, on both entry points; nothing is
/// stored, sent or acked.
#[test]
fn an_unreadable_task_line_refuses_every_flag_on_both_entry_points() {
    let rig = Rig::new();
    let line = "Task: `zz-T0x@0101`. Please finish the release.";
    let mid = rig.ask_with(&format!("{line}\nThe notes are in the log."));
    let unread = refused(&format!(
        "the task {TASK} cannot be checked: line 1 of the message, {line:?}, names no task \
         that can be read (field 'task')"
    ));
    let o = rig.reply(&mid, TEXT, &["--task", TASK]);
    assert_eq!(
        (o.status.code(), text(&o.stdout), text(&o.stderr)),
        (Some(1), String::new(), unread.clone())
    );
    let pm = rig.pm_message(TEXT);
    let o = rig.forward(&mid, &pm, TASK);
    assert_eq!(
        (o.status.code(), text(&o.stdout), text(&o.stderr)),
        (Some(1), String::new(), unread)
    );
    assert_eq!(rig.text("mcp-replies.jsonl"), "");
    assert!(rig.calls().is_empty() && !rig.path(OUTBOX).exists());
    assert_eq!(rig.pm_acks(&mid) + rig.pm_acks(&pm), 0);
}

/// Receipt-only chatter: stored, so the message is closed, and never queued or claimed.
#[test]
fn a_receipt_is_stored_and_never_queued() {
    let rig = Rig::new();
    let receipt = "type: receipt\ntask: zz-T0x@0101\nrefs: the request of this morning";
    let not_sent = |mid: &str| {
        format!(
            "codex wake: not sent: {mid}-1 goes to no thread: it is a receipt only, and a receipt \
             goes to no thread; the reply is stored and the thread {THREAD} can fetch it\n"
        )
    };
    let mid = rig.ask();
    let said = ok(&rig.reply(&mid, receipt, &["--task", TASK]));
    assert_eq!(said, format!("replied and acked {mid}\n{}", not_sent(&mid)));
    let by_pm = rig.ask();
    let pm = rig.pm_message(receipt);
    let said = ok(&rig.forward(&by_pm, &pm, TASK));
    assert!(said.contains(&not_sent(&by_pm)), "{said}");
    assert!(rig.calls().is_empty() && !rig.path(OUTBOX).exists());
    assert_eq!(rig.text("mcp-replies.jsonl").lines().count(), 2);
    // The outcome after it goes out.
    let said = ok(&rig.reply(&mid, TEXT, &["--done", TASK]));
    assert!(
        said.ends_with(&format!("queued {mid}-2 in full\n")),
        "{said}"
    );
    assert_eq!(rig.calls().len(), 1);
}

/// A retry on the automatic path sends once, and the thread's ack, given
/// twice, is one row on the server's record.
#[test]
fn forward_after_a_failed_try_sends_once_and_its_ack_is_recorded_once() {
    let rig = Rig::new();
    let mid = rig.ask();
    let pm = rig.pm_message(TEXT);
    let o = rig
        .command(&["forward", "--task", TASK, &mid, &pm])
        .env("CODEX_PUSH_CMD", rig.vanishing())
        .output()
        .unwrap();
    let said = ok(&o);
    assert!(
        said.contains(&format!("failed for {mid}-1: could not start ")),
        "{said}"
    );
    assert_eq!(rig.claim()["state"], "failed");
    for _ in 0..2 {
        ok(&rig.forward(&mid, &pm, TASK));
    }
    assert_eq!(rig.calls().len(), 1);
    assert_eq!(rig.claim()["tries"], 2);
    // Three forwards of one PM message ack it once.
    assert_eq!(rig.pm_acks(&pm), 1);
    let ack = json!({"name": "architect_get_reply",
        "arguments": {"id": mid, "ack": format!("{mid}-1")}, "_meta": {"threadId": THREAD}});
    assert_eq!(rig.serve(&ack), format!("acknowledged {mid}-1"));
    assert_eq!(rig.serve(&ack), format!("already acknowledged {mid}-1"));
    assert_eq!(rig.text("codex-acks.jsonl").lines().count(), 1);
}

/// Both entry points ask Codex at the moment of the send. Unpinned, the
/// reply is held and nothing is sent; pinned again, nothing goes by itself.
#[test]
fn forward_to_an_unpinned_thread_is_held_and_sends_nothing() {
    let rig = Rig::new();
    let (by_hand, by_pm) = (rig.ask(), rig.ask());
    let pm = rig.pm_message(TEXT);
    codex_stand_in::pin(rig.dir.path(), &[OTHER]);
    let held = format!(
        "codex wake: not sent: held, the thread {THREAD} is not pinned; the reply is stored and \
         the thread {THREAD} can fetch it; only the same command with --send-held sends it\n"
    );
    let before = codex_stand_in::asked(rig.dir.path());
    let said = ok(&rig.reply(&by_hand, TEXT, &["--task", TASK]));
    assert!(said.ends_with(&held), "{said}");
    let asked = codex_stand_in::asked(rig.dir.path());
    assert!(asked > before, "reply asked Codex at the send");
    let said = ok(&rig.forward(&by_pm, &pm, TASK));
    assert!(said.contains(&held), "{said}");
    assert!(
        codex_stand_in::asked(rig.dir.path()) > asked,
        "forward asked Codex at the send"
    );
    assert!(rig.calls().is_empty());
    let rows: Value = serde_json::from_str(&rig.text(OUTBOX)).unwrap();
    for mid in [&by_hand, &by_pm] {
        assert_eq!(rows[format!("{mid}-1")]["state"], "held", "{mid}");
    }
    codex_stand_in::pin(rig.dir.path(), &[THREAD, OTHER]);
    let said = ok(&rig.forward(&by_pm, &pm, TASK));
    assert!(
        said.contains(&format!("{by_pm}-1 was held before")),
        "{said}"
    );
    assert!(rig.calls().is_empty());
    // The one reply sent, by hand, names its message and asks Codex once more.
    ok(&rig.reply(&by_hand, TEXT, &["--task", TASK, "--send-held"]));
    assert_eq!(rig.calls().len(), 1);
}

/// `stderr` of a reply refused before anything is written.
fn refused(why: &str) -> String {
    format!("architect-mcp: {why}; no reply written\n")
}

/// The refusal of a reply whose envelope names no task.
const NO_TASK: &str =
    "the reply names no task, and an IL body is bound to one (field 'task'); give --task or --done";

/// #14516: the task comes from the envelope only. A body that names its own
/// task binds nothing when no flag and no task of the message that asked does;
/// asked about another task, the same body is of the wrong task.
#[test]
fn a_body_that_names_its_own_task_binds_nothing() {
    let rig = Rig::new();
    let mid = rig.ask();
    let o = rig.reply(&mid, TEXT, &[]);
    assert_eq!(
        (o.status.code(), text(&o.stdout), text(&o.stderr)),
        (Some(1), String::new(), refused(NO_TASK))
    );
    let named = rig.ask_with(&format!("type: request\ntask: {TASK2}\nneed: the release"));
    let o = rig.reply(&named, TEXT, &[]);
    assert_eq!(
        (o.status.code(), text(&o.stdout), text(&o.stderr)),
        (
            Some(1),
            String::new(),
            refused(&format!(
                "the reply is no IL body of {TASK2}: wrong_task (field 'task', line 2)"
            ))
        )
    );
    assert_eq!(rig.text("mcp-replies.jsonl"), "");
    assert!(rig.calls().is_empty() && !rig.path(OUTBOX).exists());
    assert_eq!(rig.pm_acks(&mid) + rig.pm_acks(&named), 0);
}

/// #14516: a thread record that cannot be read fails closed. A prose reply is
/// refused before it is stored, exit 1, and the error says why; a body of its
/// task is stored and held, as before.
#[test]
fn an_unreadable_thread_record_refuses_a_prose_reply_before_it_is_stored() {
    let rig = Rig::new();
    let mid = rig.ask();
    let threads = rig.path("codex-threads.jsonl");
    let good = fs::read_to_string(&threads).unwrap();
    // #14516: a cut row is no JSON; `7` is JSON that names no message.
    fs::write(&threads, format!("{good}{{\"id\": \"0123\n")).unwrap();
    let unread = "codex-threads.jsonl has a row that cannot be read; repair it, so the reply is \
                  checked as one for a Codex thread";
    let prose = "Merged, see the release log.";
    for (more, why) in [
        (&[][..], NO_TASK.to_owned()),
        (
            &["--task", TASK][..],
            format!("the reply is no IL body of {TASK}: not_a_field (line 1)"),
        ),
    ] {
        let o = rig.reply(&mid, prose, more);
        assert_eq!(
            (o.status.code(), text(&o.stdout), text(&o.stderr)),
            (Some(1), String::new(), refused(&format!("{unread}: {why}"))),
            "{more:?}"
        );
    }
    assert_eq!(rig.text("mcp-replies.jsonl"), "");
    let said = ok(&rig.reply(&mid, TEXT, &["--task", TASK]));
    assert!(
        said.contains("codex wake: not sent: held, codex-threads.jsonl "),
        "{said}"
    );
    assert!(rig.calls().is_empty());
}

/// #14516: `forward` sends only a PM's own message: never one that came through
/// the server, never the message it answers, never an unknown one.
#[test]
fn forward_refuses_a_source_that_is_no_pm_message() {
    let rig = Rig::new();
    let mid = rig.ask();
    // A message of another agent whose text is a valid body of the task.
    let outside = rig.ask_with(TEXT);
    for (source, why) in [
        (
            outside.clone(),
            format!("{outside} came through the server from an outside agent, not from a PM"),
        ),
        (
            mid.clone(),
            format!("{mid} is the message answered, not a PM message"),
        ),
        (
            "0123456789ab".to_owned(),
            "unknown message id 0123456789ab".to_owned(),
        ),
    ] {
        let o = rig.forward(&mid, &source, TASK);
        assert_eq!(
            (o.status.code(), text(&o.stdout), text(&o.stderr)),
            (Some(1), String::new(), refused(&why)),
            "{source}"
        );
    }
    assert_eq!(rig.text("mcp-replies.jsonl"), "");
    assert!(rig.calls().is_empty() && !rig.path(OUTBOX).exists());
    assert_eq!(rig.pm_acks(&mid) + rig.pm_acks(&outside), 0);
}

/// #14516: acks of one event given at the same moment by several server
/// processes are one row on the record, and exactly one of them says so first.
#[test]
fn acks_of_one_event_at_once_are_one_record() {
    let rig = Rig::new();
    let mid = rig.ask();
    ok(&rig.reply(&mid, TEXT, &["--task", TASK]));
    let event = format!("{mid}-1");
    let req = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {
        "name": "architect_get_reply", "arguments": {"id": mid, "ack": event},
        "_meta": {"threadId": THREAD}}});
    let line = format!("{req}\n");
    // Every process is up before any is given its call.
    let mut children: Vec<_> = (0..8)
        .map(|_| rig.command(&["serve"]).spawn().unwrap())
        .collect();
    let pipes: Vec<_> = children
        .iter_mut()
        .map(|c| c.stdin.take().unwrap())
        .collect();
    for mut pipe in pipes {
        pipe.write_all(line.as_bytes()).unwrap();
    }
    let mut said: Vec<String> = children
        .into_iter()
        .map(|c| {
            let o = c.wait_with_output().unwrap();
            let v: Value = serde_json::from_slice(&o.stdout).unwrap();
            v["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    said.sort();
    let mut want = vec![format!("acknowledged {event}")];
    want.extend((0..7).map(|_| format!("already acknowledged {event}")));
    want.sort();
    assert_eq!(said, want);
    let rows = rig.text("codex-acks.jsonl");
    let acks = rows.lines().filter(|l| l.contains("\"event\"")).count();
    assert_eq!(acks, 1, "{rows}");
}
