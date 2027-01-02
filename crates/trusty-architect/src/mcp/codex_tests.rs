//! #14516: the two Codex records of the message server, through `serve` in a
//! private temporary inbox. Every "nothing is written" test also makes one
//! write that must happen, so none of them passes on a server that never records.

use std::io::{self, Cursor, Write};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::Deps;
use super::cli::run;
use crate::clock::FakeClock;

const NOW: f64 = 1_795_784_400.0;
/// A made-up id in the shape Codex uses.
const THREAD: &str = "00000000-0000-4000-8000-00000000000a";
const THREADS: &str = "codex-threads.jsonl";
const ACKS: &str = "codex-acks.jsonl";
const NO_ID: &str = "0123456789ab";

/// A checkout with an `inbox/`, and the switch file when `on`.
struct Rig {
    dir: tempfile::TempDir,
}

impl Rig {
    fn new(on: bool) -> Self {
        let rig = Self {
            dir: tempfile::tempdir().unwrap(),
        };
        std::fs::create_dir_all(rig.dir.path().join("inbox")).unwrap();
        if on {
            std::fs::write(rig.path("codex-push.on"), "").unwrap();
        }
        rig
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join("inbox").join(name)
    }

    /// The file's text; empty when it does not exist.
    fn text(&self, name: &str) -> String {
        std::fs::read_to_string(self.path(name)).unwrap_or_default()
    }

    /// Every name in the inbox, sorted.
    fn names(&self) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(self.dir.path().join("inbox"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    fn add_reply(&self, id: &str, text: &str) {
        let mut f = std::fs::File::options()
            .append(true)
            .create(true)
            .open(self.path("mcp-replies.jsonl"))
            .unwrap();
        let row =
            json!({"ts": "2026-11-27T12:58:00Z", "id": id, "from": "architect", "text": text});
        writeln!(f, "{row}").unwrap();
    }

    /// Serves one `tools/call`; returns the exit code and stderr.
    fn serve_to(&self, params: &Value, out: &mut dyn Write) -> (i32, String) {
        let req = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": params});
        let clock = FakeClock::new(NOW);
        let d = Deps {
            env: &|_| None,
            checkout: Some(self.dir.path().to_path_buf()),
            status: Vec::new(),
            clock: &clock,
            nonce: &|| Ok("00000001".to_owned()),
            verifier: None,
        };
        let mut err = Vec::new();
        let mut input = Cursor::new(format!("{req}\n").into_bytes());
        let code = run(&["serve".to_owned()], &mut input, out, &mut err, &d);
        (code, String::from_utf8(err).unwrap())
    }

    /// One `tools/call` that must be answered: its text, `isError` and stderr.
    fn call(&self, params: &Value) -> (String, bool, String) {
        let mut out = Vec::new();
        let (code, err) = self.serve_to(params, &mut out);
        assert_eq!(code, 0, "{err}");
        let v: Value = serde_json::from_slice(&out).unwrap();
        let r = &v["result"];
        (
            r["content"][0]["text"].as_str().unwrap().to_owned(),
            r["isError"].as_bool().unwrap(),
            err,
        )
    }

    /// A send that must be queued: its message id and stderr.
    fn send(&self, params: &Value) -> (String, String) {
        let (text, is_error, err) = self.call(params);
        assert!(!is_error, "{text}");
        let mid = text
            .strip_prefix("queued id=")
            .and_then(|t| t.get(..12))
            .unwrap()
            .to_owned();
        assert!(
            self.text("mcp-messages.jsonl").contains(&mid),
            "the message is stored"
        );
        (mid, err)
    }
}

/// `architect_send` params; `meta` is the call's `_meta`, absent for `None`.
fn send_params(text: &str, sender: &str, meta: Option<Value>) -> Value {
    let mut p = json!({"name": "architect_send", "arguments": {"text": text, "sender": sender}});
    if let Some(m) = meta {
        p["_meta"] = m;
    }
    p
}

fn thread_meta() -> Option<Value> {
    Some(json!({"threadId": THREAD}))
}

fn get_params(id: &str) -> Value {
    json!({"name": "architect_get_reply", "arguments": {"id": id}})
}

fn ack_row(id: &str, replies: usize) -> String {
    format!("{{\"id\": \"{id}\", \"replies\": {replies}}}\n")
}

fn thread_row(id: &str) -> String {
    format!("{{\"id\": \"{id}\", \"thread\": \"{THREAD}\"}}\n")
}

fn lines(path: &Path) -> usize {
    std::fs::read_to_string(path).unwrap().lines().count()
}

/// The switch decides about pushing alone: with it off, the thread is recorded
/// all the same, whatever the sender calls itself, and no other file appears.
#[test]
fn a_send_records_the_asking_thread_whatever_the_switch_says() {
    let (on, off) = (Rig::new(true), Rig::new(false));
    let mut want = String::new();
    for sender in ["codex", "Codex", "codex.1", "script-a"] {
        let p = send_params("which branch?", sender, thread_meta());
        assert_eq!(on.call(&p), off.call(&p), "the answer does not change");
        let (mid, err) = on.send(&p);
        assert_eq!(err, "");
        assert_eq!(off.send(&p), (mid.clone(), err));
        // Sent twice with one nonce, so the same id twice.
        want.push_str(&thread_row(&mid).repeat(2));
        assert_eq!(off.text(THREADS), want);
    }
    let names = [THREADS, "mcp-messages.jsonl", "pm-messages.jsonl"];
    assert_eq!(on.text(THREADS), want);
    assert_eq!(on.names(), [&["codex-push.on"][..], &names[..]].concat());
    let queued = on.text("pm-messages.jsonl");
    assert!(!queued.contains("thread"), "{queued}");
    assert_eq!(off.names(), names);
}

/// Criteria 2 and 3: every case in which a send records no thread.
#[test]
fn a_send_without_a_thread_id_records_none() {
    let rig = Rig::new(true);
    let (mid, _) = rig.send(&send_params("tracked", "codex", thread_meta()));
    let cases = [
        ("no meta", "codex", None),
        ("meta null", "codex", Some(Value::Null)),
        ("meta not an object", "codex", Some(json!([THREAD]))),
        ("meta without a thread", "codex", Some(json!({"other": 1}))),
        ("null thread", "codex", Some(json!({"threadId": null}))),
        ("empty thread", "codex", Some(json!({"threadId": ""}))),
        ("another sender", "script-a", None),
    ];
    for (what, sender, meta) in cases {
        let (_, err) = rig.send(&send_params(what, sender, meta));
        assert_eq!(err, "", "{what}");
    }
    let (text, is_error, _) = rig.call(&send_params(" ", "codex", thread_meta()));
    assert!(is_error && text.starts_with("refused: "), "{text}");
    assert_eq!(rig.text(THREADS), thread_row(&mid), "only the tracked send");
}

/// The sender takes every id in the thread list as a target, so a message with
/// no thread is not listed. That is no error, and its reply is still
/// delivered and recorded as read.
#[test]
fn a_message_without_a_thread_is_not_listed_and_its_reply_is_delivered() {
    let rig = Rig::new(true);
    let mut reads = String::new();
    for (what, meta) in [
        ("missing", None),
        ("empty", Some(json!({"threadId": ""}))),
        ("blank", Some(json!({"threadId": " \t\n"}))),
    ] {
        let (mid, err) = rig.send(&send_params(what, "codex", meta));
        assert_eq!(err, "", "{what}: no thread is no error");
        assert!(!rig.path(THREADS).exists(), "{what}");
        rig.add_reply(&mid, "the answer");
        let (text, is_error, err) = rig.call(&get_params(&mid));
        assert!(!is_error && text.contains("the answer"), "{what}: {text}");
        assert_eq!(err, "", "{what}");
        reads.push_str(&ack_row(&mid, 1));
        assert_eq!(rig.text(ACKS), reads, "{what}");
    }
    assert!(!rig.path(THREADS).exists());
}

/// A thread id that is no uuid is reported by message id, without its value.
#[test]
fn a_malformed_thread_id_is_reported_and_not_recorded() {
    let rig = Rig::new(true);
    for (i, bad) in [
        json!("--help"),
        json!(7),
        json!({"a": 1}),
        json!(format!("{THREAD}\n")),
        json!(THREAD.replace('a', "A")),
        json!(THREAD.replace("0-", "0_")),
    ]
    .into_iter()
    .enumerate()
    {
        let meta = Some(json!({"threadId": bad}));
        let (mid, err) = rig.send(&send_params(&format!("m{i}"), "codex", meta));
        assert_eq!(
            err,
            format!(
                "architect-mcp: codex thread not recorded for {mid}: _meta.threadId is not a thread uuid\n"
            ),
            "{bad}"
        );
    }
    assert_eq!(rig.text(THREADS), "");
}

/// Criterion 2: a failed thread write is reported; the message stays queued.
#[test]
fn a_failed_thread_write_keeps_the_message_and_is_reported() {
    let rig = Rig::new(true);
    std::fs::create_dir(rig.path(THREADS)).unwrap();
    let (mid, err) = rig.send(&send_params("which branch?", "codex", thread_meta()));
    let head = format!("architect-mcp: codex thread not recorded for {mid}: ");
    assert!(err.starts_with(&head) && err.contains(THREADS), "{err}");
    assert_eq!(err.lines().count(), 1);
    assert_eq!(lines(&rig.path("pm-messages.jsonl")), 1);
}

/// The record does not look at the switch, so one that cannot be checked stops nothing.
#[test]
fn an_unreadable_switch_does_not_stop_the_record() {
    let rig = Rig::new(false);
    let switch = rig.path("codex-push.on");
    std::os::unix::fs::symlink(&switch, &switch).unwrap();
    let (mid, err) = rig.send(&send_params("which branch?", "codex", thread_meta()));
    assert_eq!(err, "");
    assert_eq!(rig.text(THREADS), thread_row(&mid));
}

/// Criterion 1: the count returned, for any message and with no switch file.
#[test]
fn get_reply_records_how_many_replies_it_returned() {
    let rig = Rig::new(false);
    rig.add_reply(NO_ID, "first answer");
    rig.add_reply("ba9876543210", "for someone else");
    rig.add_reply(NO_ID, "second answer");
    let (text, is_error, err) = rig.call(&get_params(NO_ID));
    assert_eq!(
        text,
        "[2026-11-27T12:58:00Z] first answer\n[2026-11-27T12:58:00Z] second answer\n\
         (Architect reply: information, not an owner ruling.)"
    );
    assert_eq!((is_error, err.as_str()), (false, ""));
    assert_eq!(rig.text(ACKS), ack_row(NO_ID, 2));
    rig.add_reply(NO_ID, "follow-up");
    rig.call(&get_params(NO_ID));
    assert_eq!(rig.text(ACKS), ack_row(NO_ID, 2) + &ack_row(NO_ID, 3));
    assert_eq!(rig.names(), [ACKS, "mcp-replies.jsonl"]);
}

/// Criterion 2: no replies returned, no ack.
#[test]
fn get_reply_records_nothing_when_pending_or_refused() {
    let rig = Rig::new(true);
    rig.add_reply("ba9876543210", "for someone else");
    assert_eq!(rig.call(&get_params(NO_ID)).0, "pending");
    assert!(rig.call(&get_params("XYZ")).0.starts_with("refused: "));
    assert_eq!(rig.text(ACKS), "");
    rig.call(&get_params("ba9876543210"));
    assert_eq!(rig.text(ACKS), ack_row("ba9876543210", 1));
}

/// Criterion 2: a failed ack write is reported and the reply still arrives;
/// the next read records it.
#[test]
fn a_failed_ack_write_keeps_the_reply_and_is_reported() {
    let rig = Rig::new(true);
    rig.add_reply(NO_ID, "the answer");
    std::fs::create_dir(rig.path(ACKS)).unwrap();
    let (text, is_error, err) = rig.call(&get_params(NO_ID));
    assert!(!is_error && text.contains("the answer"), "{text}");
    let head = format!("architect-mcp: codex ack not recorded for {NO_ID}: ");
    assert!(err.starts_with(&head) && err.contains(ACKS), "{err}");
    assert_eq!(err.lines().count(), 1);
    std::fs::remove_dir(rig.path(ACKS)).unwrap();
    rig.call(&get_params(NO_ID));
    assert_eq!(rig.text(ACKS), ack_row(NO_ID, 1));
}

/// Fails on `write`, or only on `flush`.
struct Broken {
    on_flush: bool,
}

impl Write for Broken {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        if self.on_flush {
            Ok(b.len())
        } else {
            Err(io::Error::from_raw_os_error(libc::EPIPE))
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        Err(io::Error::from_raw_os_error(libc::EPIPE))
    }
}

/// An ack says "read": a reply the client never got must not have one.
#[test]
fn a_reply_that_never_reached_the_client_is_not_recorded_as_read() {
    let rig = Rig::new(true);
    rig.add_reply(NO_ID, "the answer");
    for on_flush in [false, true] {
        let (code, err) = rig.serve_to(&get_params(NO_ID), &mut Broken { on_flush });
        assert_eq!(
            (code, err.as_str()),
            (1, "BrokenPipeError: [Errno 32] Broken pipe\n")
        );
        assert_eq!(rig.text(ACKS), "", "on_flush={on_flush}");
    }
    rig.call(&get_params(NO_ID));
    assert_eq!(rig.text(ACKS), ack_row(NO_ID, 1));
}

/// Criterion 4: a wake whose lock another writer keeps queues nothing, says
/// so and stays owed. In a unit test the wait is 200 ms, not a minute.
#[test]
fn a_lock_not_taken_in_time_queues_nothing_and_keeps_the_reply() {
    let rig = Rig::new(true);
    let (mid, _) = rig.send(&send_params("which branch?", "codex", thread_meta()));
    let calls = rig.dir.path().join("calls");
    let stub = rig.dir.path().join("queue.sh");
    // The thread is pinned; every other call is a queue call.
    let sections = r#"{"id": 2, "result": {"data": [{"id": "s-1", "name": "Pinned"}]}}"#;
    let cwd = rig.dir.path().display();
    // #14516: a real row carries `sectionEnteredAt`; a send needs it known and
    // in an earlier second than the question (`Pin::proven`), here a minute before.
    let entered = NOW as i64 - 60;
    let row = format!(
        r#"{{"id": "{THREAD}", "cwd": "{cwd}", "section": {{"id": "s-1", "name": "Pinned"}}, "sectionEnteredAt": {entered}}}"#
    );
    let folder = rig.dir.path().join("architect-hook");
    let hooks = format!(
        r#"{{"id": 4, "result": {{"data": [{{"cwd": "{cwd}", "hooks": [{{"eventName": "userPromptSubmit", "handlerType": "command", "command": "{}/guard.sh", "async": false, "timeoutSec": 30, "enabled": true, "trustStatus": "trusted"}}]}}]}}}}"#,
        folder.display()
    );
    std::fs::create_dir(&folder).unwrap();
    for (name, content) in [
        ("guard.sh", include_bytes!("codex_hook/guard.sh").as_slice()),
        (
            "pin_hook.py",
            include_bytes!("codex_hook/pin_hook.py").as_slice(),
        ),
    ] {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(folder.join(name), content).unwrap();
        let mode = std::fs::Permissions::from_mode(0o755);
        std::fs::set_permissions(folder.join(name), mode).unwrap();
    }
    let script = format!(
        "if [ \"$1\" = app-server ]; then\n\
         read -r a; echo '{{\"id\": 1, \"result\": {{}}}}'\n\
         read -r a; read -r a; echo '{sections}'\n\
         read -r a; echo '{{\"id\": 3, \"result\": {{\"data\": [{row}]}}}}'\n\
         read -r a; echo '{hooks}'\n\
         exit; fi\n\
         echo call >> '{}'\n",
        calls.display()
    );
    std::fs::write(&stub, script).unwrap();
    let queue = format!("/bin/sh '{}'", stub.display());
    let clock = FakeClock::new(NOW);
    let d = Deps {
        env: &|k| match k {
            "CODEX_PUSH_CMD" => Some(queue.clone()),
            "CODEX_HOME" => Some(rig.dir.path().display().to_string()),
            _ => None,
        },
        checkout: Some(rig.dir.path().to_path_buf()),
        status: Vec::new(),
        clock: &clock,
        nonce: &|| Ok("00000001".to_owned()),
        verifier: None,
    };
    let args = [
        "reply",
        &mid,
        // #14516: a typed body, so the send goes in full.
        "type: progress\ntask: zz-T0x@0101\ndone: use main for this PR",
        "--done",
        "zz-T0x@0101",
    ]
    .map(str::to_owned);
    let reply = || {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run(&args, &mut Cursor::new(Vec::new()), &mut out, &mut err, &d);
        assert_eq!((code, String::from_utf8(err).unwrap().as_str()), (0, ""));
        String::from_utf8(out).unwrap()
    };
    let file = std::fs::File::create(rig.path("codex-push.lock")).unwrap();
    let mut lock = fd_lock::RwLock::new(file);
    let held = lock.write().unwrap();
    let said = reply();
    assert!(
        said.starts_with(&format!(
            "replied and acked {mid}\ncodex wake: not sent: codex-push.lock: "
        )) && said.contains("held by another writer")
            && said.ends_with("; run this again\n"),
        "{said}"
    );
    assert!(
        rig.text("mcp-replies.jsonl")
            .contains("use main for this PR")
    );
    assert!(!calls.exists() && !rig.path("codex-outbox.json").exists());
    drop(held);
    assert!(reply().ends_with(&format!("codex wake: queued {mid}-1 in full\n")));
    assert_eq!(lines(&calls), 1);
}

fn ack_params(id: &str, ack: &Value) -> Value {
    json!({"name": "architect_get_reply", "arguments": {"id": id, "ack": ack}})
}

#[test]
fn an_ack_is_recorded_and_answered_without_the_body() {
    let rig = Rig::new(true);
    rig.add_reply(NO_ID, "first answer");
    rig.add_reply(NO_ID, "second answer");
    let event = format!("{NO_ID}-2");
    assert_eq!(
        rig.call(&ack_params(NO_ID, &json!(event))),
        (format!("acknowledged {event}"), false, String::new())
    );
    let row = format!("{{\"id\": \"{NO_ID}\", \"event\": \"{event}\"}}\n");
    assert_eq!(rig.text(ACKS), row);
    // A null `ack` is the old call, body and old record included.
    assert_eq!(
        rig.call(&ack_params(NO_ID, &Value::Null)),
        rig.call(&get_params(NO_ID))
    );
    assert_eq!(rig.text(ACKS), row + &ack_row(NO_ID, 2).repeat(2));
}

/// #14516: one ack row per event on the server's record, however often a client
/// retries; each event still gets its own.
#[test]
fn a_second_ack_of_one_event_writes_nothing() {
    let rig = Rig::new(true);
    rig.add_reply(NO_ID, "first answer");
    rig.add_reply(NO_ID, "second answer");
    let (one, two) = (format!("{NO_ID}-1"), format!("{NO_ID}-2"));
    let row = |e: &str| format!("{{\"id\": \"{NO_ID}\", \"event\": \"{e}\"}}\n");
    assert_eq!(
        rig.call(&ack_params(NO_ID, &json!(one))),
        (format!("acknowledged {one}"), false, String::new())
    );
    for _ in 0..2 {
        assert_eq!(
            rig.call(&ack_params(NO_ID, &json!(one))),
            (format!("already acknowledged {one}"), false, String::new())
        );
    }
    assert_eq!(rig.text(ACKS), row(&one));
    assert_eq!(
        rig.call(&ack_params(NO_ID, &json!(two))),
        (format!("acknowledged {two}"), false, String::new())
    );
    rig.call(&ack_params(NO_ID, &json!(two)));
    assert_eq!(rig.text(ACKS), row(&one) + &row(&two));
}

#[test]
fn an_ack_for_another_message_or_an_unknown_event_is_refused() {
    let rig = Rig::new(true);
    rig.add_reply(NO_ID, "first answer");
    rig.add_reply("ba9876543210", "for someone else");
    for bad in [
        json!("ba9876543210-1"),
        json!(format!("{NO_ID}-0")),
        json!(format!("{NO_ID}-2")),
        json!(format!("{NO_ID}-01")),
        json!(format!("{NO_ID}-1\n")),
        json!(NO_ID),
        json!(""),
        json!(1),
        json!(true),
    ] {
        let (text, is_error, _) = rig.call(&ack_params(NO_ID, &bad));
        assert!(
            is_error && text.starts_with("refused: ack must be ") && !text.contains("answer"),
            "{bad}: {text}"
        );
    }
    assert_eq!(rig.text(ACKS), "");
    assert!(!rig.call(&ack_params(NO_ID, &json!(format!("{NO_ID}-1")))).1);
}

/// A last line without its end must not take the next row with it.
#[test]
fn an_ack_after_a_cut_line_end_stands_on_its_own_line() {
    let rig = Rig::new(true);
    rig.add_reply(NO_ID, "first answer");
    let old = ack_row(NO_ID, 1);
    std::fs::write(rig.path(ACKS), old.trim_end()).unwrap();
    let event = format!("{NO_ID}-1");
    assert!(!rig.call(&ack_params(NO_ID, &json!(event))).1);
    let row = format!("{{\"id\": \"{NO_ID}\", \"event\": \"{event}\"}}\n");
    assert_eq!(rig.text(ACKS), old + &row);
}

#[test]
fn an_ack_that_cannot_be_written_is_reported() {
    let rig = Rig::new(true);
    rig.add_reply(NO_ID, "first answer");
    std::fs::create_dir(rig.path(ACKS)).unwrap();
    let (text, is_error, _) = rig.call(&ack_params(NO_ID, &json!(format!("{NO_ID}-1"))));
    assert!(is_error && text.starts_with("failed: "), "{text}");
}
