//! #14597: reading and sweeping the PM queue takes time in proportion to its
//! rows, and the hash sets that make it so change no output.
//!
//! Why: `trusty-architect-inbox unread --wake-only` runs in the Architect's
//! hook on every prompt and tool call; with about 63,000 messages and as many
//! acks its linear searches took 7.9 s of the hook's 10 s.
//! What: growth tests for `messages`, `unread` and `ack_through` compare the time
//! of 40,000 rows with that of 10,000 (about 4 times when linear, about 16 when
//! quadratic; no fixed time limit). Two control tests pin the ids, the text, the
//! order, the skipped messages and the written ack rows.

use std::path::Path;
use std::time::{Duration, Instant};

use trusty_architect::inbox::cursor::{Inbox, Message, line};

/// The small queue's rows.
const SMALL: usize = 10_000;
/// The large queue's rows: four times [`SMALL`].
const LARGE: usize = 4 * SMALL;
/// The large queue must take less than this many times the small one's time.
const MAX_RATIO: f64 = 8.0;
/// Timed rounds; each size keeps its fastest one, so a busy moment does not count.
const ROUNDS: usize = 3;
/// One message in this many has no ack.
const UNACKED_EVERY: usize = 10;
/// The rows of the rare kind in an `ack_through` queue, whatever its size.
const FEW: usize = 10;

/// `n` distinct rows, kept short so that parsing and hashing them stays cheap.
fn rows(n: usize) -> Vec<String> {
    (0..n)
        .map(|i| format!("{{\"n\":{}}}\n", 100_000 + i))
        .collect()
}

/// An inbox at `dir` whose queue is `rows`.
fn inbox_with(dir: &Path, rows: &[String]) -> Inbox {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(dir.join("pm-messages.jsonl"), rows.concat()).unwrap();
    Inbox {
        dir: dir.to_path_buf(),
    }
}

/// The ids of `rows`, read in small queues so that a slow `messages()` does not slow the setup.
fn ids_of(scratch: &Path, rows: &[String]) -> Vec<String> {
    rows.chunks(200)
        .flat_map(|c| inbox_with(scratch, c).messages())
        .map(|m| m.id)
        .collect()
}

/// The time of one `read`, which must return `want` items.
fn time<T>(want: usize, read: impl FnOnce() -> Vec<T>) -> Duration {
    let start = Instant::now();
    let got = read();
    let took = start.elapsed();
    assert_eq!(got.len(), want);
    took
}

/// Fails when `large` takes [`MAX_RATIO`] times as long as `small`, fastest of
/// [`ROUNDS`] each. The sizes alternate, so both see the same machine load.
fn assert_linear(what: &str, small: impl Fn() -> Duration, large: impl Fn() -> Duration) {
    let (mut s, mut l) = (Duration::MAX, Duration::MAX);
    for _ in 0..ROUNDS {
        s = s.min(small());
        l = l.min(large());
    }
    let ratio = l.as_secs_f64() / s.as_secs_f64();
    println!("{what}: {SMALL} rows {s:?}, {LARGE} rows {l:?}, ratio {ratio:.1}");
    assert!(
        ratio < MAX_RATIO,
        "{what}: {LARGE} rows took {ratio:.1} times as long as {SMALL} ({l:?} against {s:?}); linear is about 4, the limit is {MAX_RATIO}"
    );
}

/// Why: a search through the earlier messages for each new id is quadratic.
/// What: times `messages()` alone, over distinct rows and no acks.
/// Test: this test; red while `messages()` searches a list.
#[test]
fn messages_time_grows_linearly_with_distinct_rows() {
    let tmp = tempfile::tempdir().unwrap();
    let small = inbox_with(&tmp.path().join("small"), &rows(SMALL));
    let large = inbox_with(&tmp.path().join("large"), &rows(LARGE));
    assert_linear(
        "messages()",
        || time(SMALL, || small.messages()),
        || time(LARGE, || large.messages()),
    );
}

/// Why: a search through the ack list for each message is quadratic too, even
/// when `messages()` is linear.
/// What: times `unread(false)` with acks for nine messages in ten.
/// Test: this test; red while `unread()` or `messages()` searches a list.
#[test]
fn unread_time_grows_linearly_with_messages_and_acks() {
    let tmp = tempfile::tempdir().unwrap();
    let acked_inbox = |name: &str, n: usize| {
        let rows = rows(n);
        let acks: String = ids_of(&tmp.path().join("scratch"), &rows)
            .iter()
            .enumerate()
            .filter(|(i, _)| !i.is_multiple_of(UNACKED_EVERY))
            .map(|(_, id)| format!("{{\"id\":\"{id}\"}}\n"))
            .collect();
        let inbox = inbox_with(&tmp.path().join(name), &rows);
        std::fs::write(inbox.path("pm-acks.jsonl"), acks).unwrap();
        inbox
    };
    let small = acked_inbox("small", SMALL);
    let large = acked_inbox("large", LARGE);
    assert_linear(
        "unread()",
        || time(SMALL / UNACKED_EVERY, || small.unread(false)),
        || time(LARGE / UNACKED_EVERY, || large.unread(false)),
    );
}

/// Each message as `unread` prints it.
fn printed(msgs: &[Message]) -> Vec<String> {
    msgs.iter()
        .map(|m| format!("{} [{}]", line(m), m.cls()))
        .collect()
}

/// Why: the queue's order is the order the Architect reads and acks in.
/// What: a queue with duplicate, unacked, acked, MCP and unreadable rows; a
/// duplicate shows once, at its first place, and both `unread` lists keep the
/// queue's order. The ids are literals, `sha1(line)[:12]` taken outside this crate.
/// Test: this test; green before and after #14597.
#[test]
fn messages_and_unread_keep_order_and_the_first_of_equal_rows() {
    const TS: &str = "2026-12-28T10:00:00Z";
    let pm = |kind: &str, text: &str| {
        format!(r#"{{"ts":"{TS}","session":"tm-pm-01","kind":"{kind}","text":"{text}"}}"#) + "\n"
    };
    let mcp = |text: &str| {
        format!(
            r#"{{"ts":"{TS}","source":"mcp","session":"mcp:codex-9","kind":"fyi","text":"{text}"}}"#
        ) + "\n"
    };
    let queue = [
        pm("blocker", "wake one"),
        pm("fyi", "hold one"),
        pm("done", "acked one"),
        mcp("mcp open"),
        pm("blocker", "wake one"),
        "not json\n".to_owned(),
        "[1]\n".to_owned(),
        "\n".to_owned(),
        mcp("mcp acked"),
        pm("done", "acked one"),
        pm("done", "wake two"),
        mcp("mcp open"),
        pm("fyi", "hold one"),
    ];
    let wake_one = "[pm] 2a0aed5ed7a7 2026-12-28T10:00:00Z tm-pm-01 blocker wake one [wake]";
    let hold_one = "[pm] 81b5b7d2ee03 2026-12-28T10:00:00Z tm-pm-01 fyi hold one [hold]";
    let acked_one = "[pm] 53eefd321fe5 2026-12-28T10:00:00Z tm-pm-01 done acked one [wake]";
    let mcp_open = "[MCP] 07d1469f50fa 2026-12-28T10:00:00Z mcp:codex-9 fyi mcp open [hold]";
    let mcp_acked = "[MCP] 7e676d7a5fa5 2026-12-28T10:00:00Z mcp:codex-9 fyi mcp acked [hold]";
    let wake_two = "[pm] d4e699245ecf 2026-12-28T10:00:00Z tm-pm-01 done wake two [wake]";

    let tmp = tempfile::tempdir().unwrap();
    let inbox = inbox_with(tmp.path(), &queue);
    let all = [wake_one, hold_one, acked_one, mcp_open, mcp_acked, wake_two];
    assert_eq!(printed(&inbox.messages()), all);
    assert_eq!(printed(&inbox.unread(false)), all, "no ack file");

    // Out of queue order, one id twice, one unknown id and one unreadable row.
    let acks = "{\"id\":\"7e676d7a5fa5\"}\n{\"id\":\"53eefd321fe5\"}\nnot json\n{\"id\":\"000000000000\"}\n{\"id\":\"7e676d7a5fa5\"}\n";
    std::fs::write(inbox.path("pm-acks.jsonl"), acks).unwrap();
    assert_eq!(printed(&inbox.messages()), all, "acks do not change it");
    assert_eq!(
        printed(&inbox.unread(false)),
        [wake_one, hold_one, mcp_open, wake_two]
    );
    assert_eq!(printed(&inbox.unread(true)), [wake_one, mcp_open, wake_two]);
}

/// The files of one `ack_through` queue, and what a sweep of it must do.
struct Sweep {
    /// `pm-messages.jsonl`, `pm-acks.jsonl` and `mcp-replies.jsonl`.
    files: [(&'static str, String); 3],
    /// The last message's id: the sweep covers the whole queue.
    last: String,
    /// The messages without an ack.
    open: usize,
}

impl Sweep {
    /// `n` MCP messages: [`FEW`] of them open when `few_open`, else all but
    /// [`FEW`]. Every open one has a reply, so a sweep acks it and skips none.
    fn new(n: usize, few_open: bool) -> Self {
        let rows: Vec<String> = (0..n)
            .map(|i| format!("{{\"n\":{},\"source\":\"mcp\"}}\n", 100_000 + i))
            .collect();
        let tmp = tempfile::tempdir().unwrap();
        let ids = ids_of(tmp.path(), &rows);
        let (mut acks, mut replies, mut open) = (String::new(), String::new(), 0);
        for (i, id) in ids.iter().enumerate() {
            let row = format!("{{\"id\":\"{id}\"}}\n");
            if i.is_multiple_of(n / FEW) == few_open {
                replies.push_str(&row);
                open += 1;
            } else {
                acks.push_str(&row);
            }
        }
        Self {
            files: [
                ("pm-messages.jsonl", rows.concat()),
                ("pm-acks.jsonl", acks),
                ("mcp-replies.jsonl", replies),
            ],
            last: ids[n - 1].clone(),
            open,
        }
    }

    /// A fresh copy of the queue in its own directory.
    fn copy(&self) -> (tempfile::TempDir, Inbox) {
        let tmp = tempfile::tempdir().unwrap();
        for (name, content) in &self.files {
            std::fs::write(tmp.path().join(name), content).unwrap();
        }
        let dir = tmp.path().to_path_buf();
        (tmp, Inbox { dir })
    }

    /// The time of one `ack_through` over a fresh copy; the copying is not timed.
    fn time(&self) -> Duration {
        let (_tmp, inbox) = self.copy();
        let mut skipped = Vec::new();
        let took = time(self.open, || {
            inbox
                .ack_through(&self.last, "swept", 0.0, false, &mut skipped)
                .unwrap()
                .unwrap()
        });
        assert!(skipped.is_empty(), "every open message has a reply");
        took
    }

    /// The time of the three file reads alone. What a linear sweep takes beyond
    /// it is mostly the writing of the ack rows.
    fn time_reads(&self) -> Duration {
        let (_tmp, inbox) = self.copy();
        let start = Instant::now();
        let read = (inbox.messages(), inbox.acked_ids(), inbox.replied_ids());
        let took = start.elapsed();
        assert_eq!(read.0.len(), read.1.len() + read.2.len());
        took
    }
}

/// Why: a search through the ack list for each message is quadratic.
/// What: times `ack_through` over a queue with [`FEW`] open messages, so nearly
/// every message is looked up among the acks and hardly a row is written.
/// Test: this test; red while `ack_through()` searches the ack list.
#[test]
fn ack_through_time_grows_linearly_with_few_open() {
    let (small, large) = (Sweep::new(SMALL, true), Sweep::new(LARGE, true));
    assert_linear("ack_through(), few open", || small.time(), || large.time());
}

/// Why: a search through the messages, or the replies, for each open id is
/// quadratic too, even when the ack lookup is not.
/// What: times `ack_through` with all but [`FEW`] messages open, each an MCP
/// message with a reply, so every open id is looked up in both lists. The
/// writing of the ack rows is timed as well; it is linear, and the printed read
/// time shows its share.
/// Test: this test; red while `split_stranded()` searches either list.
#[test]
fn ack_through_time_grows_linearly_with_most_open() {
    let (small, large) = (Sweep::new(SMALL, false), Sweep::new(LARGE, false));
    println!(
        "ack_through(), most open, the reads alone: {SMALL} rows {:?}, {LARGE} rows {:?}",
        small.time_reads(),
        large.time_reads()
    );
    assert_linear("ack_through(), most open", || small.time(), || large.time());
}

/// Why: a sweep must ack what it did before, in the same order, and must never
/// ack an MCP message that still waits for a reply unless told to.
/// What: a queue with open, acked, duplicate and MCP rows, the MCP ones with and
/// without a reply; pins the returned ids, the skipped ids, the refusal and the
/// ack file, byte for byte, with and without `no_reply_needed`. `ack` shares the
/// reply lookup, so one refusal and one ack of it are here too.
/// Test: this test; green before and after #14597.
#[test]
fn ack_through_keeps_ids_skips_errors_and_written_rows() {
    const TS: &str = "2026-12-28T10:00:00Z";
    let pm = |kind: &str, text: &str| {
        format!(r#"{{"ts":"{TS}","session":"tm-pm-01","kind":"{kind}","text":"{text}"}}"#) + "\n"
    };
    let mcp = |text: &str| {
        format!(
            r#"{{"ts":"{TS}","source":"mcp","session":"mcp:codex-9","kind":"fyi","text":"{text}"}}"#
        ) + "\n"
    };
    let queue = [
        pm("blocker", "wake one"),
        mcp("mcp open"),
        pm("done", "acked one"),
        mcp("mcp replied"),
        pm("blocker", "wake one"),
        mcp("mcp acked"),
        mcp("mcp two"),
        mcp("mcp open"),
        pm("done", "wake two"),
        pm("fyi", "hold one"),
        mcp("mcp replied"),
    ];
    // `sha1(line)[:12]` of the rows, taken outside this crate.
    let wake_one = "2a0aed5ed7a7";
    let mcp_open = "07d1469f50fa";
    let acked_one = "53eefd321fe5";
    let mcp_replied = "4d5b5064d674";
    let mcp_acked = "7e676d7a5fa5";
    let mcp_two = "04183d8bcc6a";
    let wake_two = "d4e699245ecf";

    let old_acks = format!(
        "{{\"id\":\"{mcp_acked}\"}}\nnot json\n{{\"id\":\"{acked_one}\"}}\n{{\"id\":\"{mcp_acked}\"}}\n"
    );
    let fresh = |dir: &Path| {
        let inbox = inbox_with(dir, &queue);
        std::fs::write(inbox.path("pm-acks.jsonl"), &old_acks).unwrap();
        // A reply to an unknown id and to a plain message change nothing.
        let replies = format!(
            "{{\"id\":\"000000000000\"}}\n{{\"id\":\"{mcp_replied}\"}}\n{{\"id\":\"{wake_one}\"}}\n"
        );
        std::fs::write(inbox.path("mcp-replies.jsonl"), replies).unwrap();
        inbox
    };
    let ack_file = |inbox: &Inbox| std::fs::read_to_string(inbox.path("pm-acks.jsonl")).unwrap();
    let row = |id: &str, outcome: &str| {
        format!(
            "{{\"ts\": \"1970-01-01T00:00:00Z\", \"id\": \"{id}\", \"outcome\": \"{outcome}\"}}\n"
        )
    };
    let tmp = tempfile::tempdir().unwrap();

    // Without `no_reply_needed`: the two MCP messages without a reply are skipped.
    let inbox = fresh(&tmp.path().join("skip"));
    let swept = old_acks.clone()
        + &row(wake_one, "swept")
        + &row(mcp_replied, "swept")
        + &row(wake_two, "swept");
    let mut skipped = Vec::new();
    let got = inbox.ack_through(wake_two, "swept", 0.0, false, &mut skipped);
    assert_eq!(got.unwrap().unwrap(), [wake_one, mcp_replied, wake_two]);
    assert_eq!(skipped, [mcp_open, mcp_two]);
    assert_eq!(ack_file(&inbox), swept);

    // A second sweep acks nothing and names the same two again.
    let mut skipped = Vec::new();
    let got = inbox.ack_through(wake_two, "again", 0.0, false, &mut skipped);
    assert!(got.unwrap().unwrap().is_empty());
    assert_eq!(skipped, [mcp_open, mcp_two]);
    assert_eq!(ack_file(&inbox), swept);

    // With it: all are acked, the prefixed rows after the plain ones.
    let inbox = fresh(&tmp.path().join("no-reply"));
    let mut skipped = Vec::new();
    let got = inbox.ack_through(wake_two, "swept", 0.0, true, &mut skipped);
    assert_eq!(
        got.unwrap().unwrap(),
        [wake_one, mcp_open, mcp_replied, mcp_two, wake_two]
    );
    assert!(skipped.is_empty());
    let prefixed = "no-reply-needed: swept";
    assert_eq!(
        ack_file(&inbox),
        swept + &row(mcp_open, prefixed) + &row(mcp_two, prefixed)
    );

    // An unknown id, and an `ack` of a message without a reply, write nothing.
    let inbox = fresh(&tmp.path().join("refused"));
    let mut skipped = Vec::new();
    let got = inbox.ack_through("ffffffffffff", "swept", 0.0, false, &mut skipped);
    assert_eq!(
        got.unwrap().unwrap_err().to_string(),
        "unknown message id: ffffffffffff"
    );
    assert!(skipped.is_empty());
    let ids = |ids: &[&str]| -> Vec<String> { ids.iter().map(|i| (*i).to_owned()).collect() };
    let got = inbox.ack(&ids(&[mcp_replied, mcp_open]), "one", 0.0, false);
    let refusal = got.unwrap().unwrap_err().to_string();
    assert!(refusal.contains(mcp_open) && !refusal.contains(mcp_replied));
    assert_eq!(ack_file(&inbox), old_acks);

    // `ack` keeps the given order.
    let got = inbox.ack(&ids(&[mcp_replied, wake_one]), "one", 0.0, false);
    assert_eq!(got.unwrap().unwrap(), [mcp_replied, wake_one]);
    assert_eq!(
        ack_file(&inbox),
        old_acks.clone() + &row(mcp_replied, "one") + &row(wake_one, "one")
    );
}
