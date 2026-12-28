//! #14382: a process whose allocator is [`LimitedAlloc`] stops at the limit,
//! whatever its threads hold. Each test runs itself again as a child with a
//! limit of 64 MB; the blocks asked for are never written, so none uses memory.
#![cfg(unix)]

use std::process::{Command, Output, Stdio};
use std::sync::{Barrier, Mutex};

use trusty_summarizer::worker::memory_limit::{LimitedAlloc, MEMORY_LIMIT_ENV, MEMORY_LIMIT_EXIT};

#[global_allocator]
static ALLOC: LimitedAlloc = LimitedAlloc::new();

const LINE: &str = "stopped: more memory needed than the limit of 64 MB\n";

/// In the child, whose environment names the limit, runs `body` and must not
/// return; in the test, returns that child's output.
fn child(test: &str, body: fn()) -> Output {
    if std::env::var_os(MEMORY_LIMIT_ENV).is_some() {
        ALLOC.limit_from_env().unwrap();
        body();
        println!("went on past the limit");
        std::process::exit(0);
    }
    Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test, "--nocapture"])
        .env(MEMORY_LIMIT_ENV, "64")
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

fn stopped(out: &Output) -> String {
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(MEMORY_LIMIT_EXIT), "{out:?}");
    assert!(!text.contains("went on"), "{text}");
    String::from_utf8(out.stderr.clone()).unwrap()
}

/// `mb` MB, asked for and not written.
fn take(mb: usize) -> Vec<u8> {
    std::hint::black_box(Vec::with_capacity(mb << 20))
}

#[test]
fn an_allocation_inside_locks_and_a_catch_stops_the_process() {
    static LOCK: Mutex<()> = Mutex::new(());
    let out = child(
        "an_allocation_inside_locks_and_a_catch_stops_the_process",
        || {
            let _held = (LOCK.lock(), std::io::stderr().lock());
            let _ = std::panic::catch_unwind(|| take(65));
        },
    );
    assert_eq!(stopped(&out), LINE);
}

/// 40 MB is within the limit; growing it to 80 is not.
#[test]
fn a_growing_block_stops_the_process() {
    let out = child("a_growing_block_stops_the_process", || {
        let mut block = take(40);
        block.reserve_exact(80 << 20);
        std::hint::black_box(&block);
    });
    assert_eq!(stopped(&out), LINE);
}

/// Each of eight threads asks for 65 MB at the same moment.
#[test]
fn threads_at_the_limit_together_stop_the_process() {
    let out = child("threads_at_the_limit_together_stop_the_process", || {
        let start = Barrier::new(8);
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| {
                    start.wait();
                    take(65)
                });
            }
        });
    });
    let lines = stopped(&out);
    assert!(lines.starts_with(LINE), "{lines:?}");
    assert_eq!(lines.replace(LINE, ""), "");
}

/// A stderr nobody reads is full; the process ends without its line.
#[test]
fn a_full_stderr_does_not_hold_the_process() {
    let out = child("a_full_stderr_does_not_hold_the_process", || {
        let (_reader, writer) = std::io::pipe().unwrap();
        use std::os::fd::AsRawFd;
        // SAFETY: plain calls on descriptors this process owns; `write` reads
        // one valid byte.
        unsafe {
            assert_eq!(libc::dup2(writer.as_raw_fd(), libc::STDERR_FILENO), 2);
            let flags = libc::fcntl(2, libc::F_GETFL);
            libc::fcntl(2, libc::F_SETFL, flags | libc::O_NONBLOCK);
            while libc::write(2, b"x".as_ptr().cast(), 1) == 1 {}
            libc::fcntl(2, libc::F_SETFL, flags);
        }
        take(65);
    });
    assert_eq!(stopped(&out), "");
}
