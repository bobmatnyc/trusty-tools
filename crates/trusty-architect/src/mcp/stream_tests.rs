//! The MCP server holds one line of a record or a request, never all of it (ar-Tpx).
//!
//! Why: the server lives as long as its session and `architect_get_reply`
//! reads `mcp-replies.jsonl` and `codex-threads.jsonl` on every 2 s poll.
//! Reading each record whole held about four copies of it at once, and the
//! allocator kept that peak as the process's footprint (pooling design step 1).
//! What: this unit-test binary's global allocator counts, per thread and only
//! while armed, the heap bytes live and their peak. A `get_reply` over 8 MiB
//! of replies and 3 MiB of thread rows must peak under 1 MiB, and `serve` must
//! hold under 1 MiB while it reads the request after a 2 MiB one.
//! Test: `get_reply_holds_no_copy_of_its_records`,
//! `serve_keeps_no_long_request_buffer_between_requests`,
//! `a_row_that_is_no_json_beats_an_earlier_refused_row`.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::io::{self, BufRead, Cursor, Read};
use std::path::Path;

use super::Deps;
use super::rpc::serve;
use super::tools::get_reply;
use crate::clock::FakeClock;
use crate::pyjson_load::loads;

thread_local! {
    static ARMED: Cell<bool> = const { Cell::new(false) };
    static LIVE: Cell<isize> = const { Cell::new(0) };
    static PEAK: Cell<isize> = const { Cell::new(0) };
}

/// Adds `delta` bytes to this thread's live count while armed.
fn note(delta: isize) {
    let armed = ARMED.try_with(Cell::get).unwrap_or(false);
    if !armed {
        return;
    }
    let live = LIVE.try_with(|l| {
        l.set(l.get() + delta);
        l.get()
    });
    if let Ok(live) = live {
        let _ = PEAK.try_with(|p| p.set(p.get().max(live)));
    }
}

fn size(n: usize) -> isize {
    isize::try_from(n).unwrap_or(isize::MAX)
}

/// [`System`], counting this thread's bytes.
struct Counting;

// SAFETY: every call forwards to `System` with the caller's layout and pointer.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller's layout contract passes through unchanged.
        let p = unsafe { System.alloc(layout) };
        if !p.is_null() {
            note(size(layout.size()));
        }
        p
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        note(-size(layout.size()));
        // SAFETY: `ptr` came from this allocator with `layout`.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: as above; `new_size` is the caller's, unchanged.
        let p = unsafe { System.realloc(ptr, layout, new_size) };
        if !p.is_null() {
            note(size(new_size) - size(layout.size()));
        }
        p
    }
}

#[global_allocator]
static ALLOC: Counting = Counting;

/// Runs `f` armed; returns its value and the peak of bytes it held at once.
fn measured<R>(f: impl FnOnce() -> R) -> (R, isize) {
    LIVE.with(|l| l.set(0));
    PEAK.with(|p| p.set(0));
    ARMED.with(|a| a.set(true));
    let r = f();
    ARMED.with(|a| a.set(false));
    (r, PEAK.with(Cell::get))
}

/// Bytes held now, counted from the last [`measured`] start.
fn live() -> isize {
    LIVE.with(Cell::get)
}

const NOW: f64 = 1_795_784_400.0;
const MID: &str = "0123456789ab";
const THREAD: &str = "aaaaaaaa-0000-4000-8000-00000000000a";
const MIB: isize = 1024 * 1024;

fn no_env(_: &str) -> Option<String> {
    None
}

fn nonce() -> io::Result<String> {
    Ok("00000001".to_owned())
}

fn deps<'a>(root: &Path, clock: &'a FakeClock) -> Deps<'a> {
    Deps {
        env: &no_env,
        checkout: Some(root.to_path_buf()),
        status: Vec::new(),
        clock,
        nonce: &nonce,
        verifier: None,
    }
}

/// A 12-hex message id other than [`MID`].
fn other_id(i: usize) -> String {
    format!("{:012x}", i + 0x1000_0000)
}

/// Why: the replies record only grows; a copy of it per poll is the
/// footprint an idle session keeps (ar-Tpx). Red while `read_replies` and
/// `route::origin` read their records whole.
/// Test: itself.
#[test]
fn get_reply_holds_no_copy_of_its_records() {
    let dir = tempfile::tempdir().unwrap();
    let inbox_dir = dir.path().join("inbox");
    std::fs::create_dir_all(&inbox_dir).unwrap();
    let filler = "r".repeat(1000);
    let mut replies = String::new();
    for i in 0..8192 {
        let id = other_id(i);
        replies.push_str(&format!(
            "{{\"id\": \"{id}\", \"ts\": \"t\", \"text\": \"{filler}\"}}\n"
        ));
    }
    replies.push_str(&format!(
        "{{\"id\": \"{MID}\", \"ts\": \"2026-12-30T00:00:00Z\", \"text\": \"the answer\"}}\n"
    ));
    std::fs::write(inbox_dir.join("mcp-replies.jsonl"), replies).unwrap();
    let mut threads = String::new();
    for i in 0..40_000 {
        let id = other_id(i);
        threads.push_str(&format!(
            "{{\"id\": \"{id}\", \"thread\": \"00000000-0000-4000-8000-{i:012x}\"}}\n"
        ));
    }
    threads.push_str(&format!(
        "{{\"id\": \"{MID}\", \"thread\": \"{THREAD}\"}}\n"
    ));
    std::fs::write(inbox_dir.join("codex-threads.jsonl"), threads).unwrap();
    let clock = FakeClock::new(NOW);
    let d = deps(dir.path(), &clock);
    let inbox = d.inbox().unwrap();
    let args = loads(&format!(r#"{{"id": "{MID}"}}"#)).unwrap();
    let meta = loads(&format!(r#"{{"threadId": "{THREAD}"}}"#)).unwrap();

    let (got, peak) = measured(|| get_reply(&args, Some(&meta), &d, &inbox));

    let (text, ack) = got.unwrap();
    assert_eq!(
        text,
        "[2026-12-30T00:00:00Z] the answer\n(Architect reply: information, not an owner ruling.)"
    );
    assert_eq!(ack.map(|a| (a.id, a.replies)), Some((MID.to_owned(), 1)));
    assert!(peak < MIB, "get_reply held {peak} bytes at once");
}

/// A reader that notes the bytes held when the read of the second line starts.
struct Probe {
    inner: Cursor<Vec<u8>>,
    first_len: u64,
    held: Option<isize>,
}

impl Read for Probe {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.inner.read(buf)
    }
}

impl BufRead for Probe {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        if self.held.is_none() && self.inner.position() >= self.first_len {
            self.held = Some(live());
        }
        self.inner.fill_buf()
    }

    fn consume(&mut self, n: usize) {
        self.inner.consume(n);
    }
}

/// Why: one long request must not stay in the server's heap for the rest
/// of its session (ar-Tpx). Red while `serve` keeps its line buffer's capacity.
/// Test: itself.
#[test]
fn serve_keeps_no_long_request_buffer_between_requests() {
    let dir = tempfile::tempdir().unwrap();
    let clock = FakeClock::new(NOW);
    let d = deps(dir.path(), &clock);
    let inbox = d.inbox().unwrap();
    let mut input = vec![b'x'; 2 * 1024 * 1024];
    input.push(b'\n');
    let first_len = u64::try_from(input.len()).unwrap();
    input.extend_from_slice(b"{\"jsonrpc\": \"2.0\", \"id\": 4, \"method\": \"ping\"}\n");
    let mut probe = Probe {
        inner: Cursor::new(input),
        first_len,
        held: None,
    };
    let (mut out, mut err) = (Vec::<u8>::with_capacity(4096), Vec::<u8>::new());

    let (served, _) = measured(|| serve(&mut probe, &mut out, &mut err, &d, &inbox));

    assert_eq!(served, Ok(()));
    assert_eq!(
        String::from_utf8_lossy(&out),
        concat!(
            "{\"jsonrpc\": \"2.0\", \"id\": null, \"error\": {\"code\": -32700, \"message\": \"parse error\"}}\n",
            "{\"jsonrpc\": \"2.0\", \"id\": 4, \"result\": {}}\n",
        )
    );
    let held = probe.held.unwrap();
    assert!(held < MIB, "serve held {held} bytes after a long request");
}

/// Why: a streamed record must answer what the whole read answered: a row that
/// is no JSON anywhere beats a row the caller refused before it.
/// Test: itself.
#[test]
fn a_row_that_is_no_json_beats_an_earlier_refused_row() {
    let dir = tempfile::tempdir().unwrap();
    let inbox_dir = dir.path().join("inbox");
    std::fs::create_dir_all(&inbox_dir).unwrap();
    std::fs::write(
        inbox_dir.join("codex-threads.jsonl"),
        format!("{{\"thread\": \"{THREAD}\"}}\n\n{{cut\n"),
    )
    .unwrap();
    let clock = FakeClock::new(NOW);
    let d = deps(dir.path(), &clock);
    let inbox = d.inbox().unwrap();
    assert_eq!(
        super::route::origin(&inbox, MID),
        Err("codex-threads.jsonl has a row that cannot be read; repair it".to_owned())
    );
    std::fs::write(
        inbox_dir.join("codex-threads.jsonl"),
        format!("{{\"thread\": \"{THREAD}\"}}\n"),
    )
    .unwrap();
    assert_eq!(
        super::route::origin(&inbox, MID),
        Err("codex-threads.jsonl has a row that names no message; repair it".to_owned())
    );
}
