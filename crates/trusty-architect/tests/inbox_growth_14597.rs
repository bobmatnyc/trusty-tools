//! #14597: reading the PM queue takes time in proportion to its rows, and the
//! hash sets that make it so change no output.
//!
//! Why: `trusty-architect-inbox unread --wake-only` runs in the Architect's
//! hook on every prompt and tool call; with about 63,000 messages and as many
//! acks its linear searches took 7.9 s of the hook's 10 s.
//! What: two growth tests, one per search, compare the time of 40,000 rows with
//! that of 10,000 (about 4 times when linear, about 16 when quadratic; no fixed
//! time limit). A control test pins the ids, the text and the order.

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

/// The time of one `read`, which must return `want` messages.
fn time(want: usize, read: impl Fn() -> Vec<Message>) -> Duration {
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
