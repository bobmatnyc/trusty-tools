//! The worker's side of host death: exit when nobody can read the answer.
//!
//! Why (#13950): a worker stuck in a parser reads no stdin, so it does not
//! see a dead host's closed pipe. Only the host's time limit or `Drop` ended
//! it, and neither runs after a SIGKILL: the worker lived on under PID 1.
//!
//! What: [`exit_when_host_is_gone`] starts a thread that looks at the
//! worker's stdout twice a second and ends the process once the reading end
//! is closed. The host holds the only reading end, so the kernel closes it
//! when the host dies, by any means.
//!
//! - A host that died before the first look is seen at that look: a pipe
//!   with no reader stays that way.
//! - A live host keeps its worker. The pipe belongs to the host process, not
//!   to the thread that started the worker (as Linux's `PR_SET_PDEATHSIG`
//!   does), and closing the worker's stdin alone does not end it.
//! - A stdout that is a file, a terminal or `/dev/null` never matches.
//!
//! Targets: Unix. macOS and Linux report the closed end differently
//! (`POLLHUP`, `POLLERR`); both are accepted. On other targets the call does
//! nothing, and a worker whose host is killed runs until its conversion ends
//! and its next read or write fails, as before.
//! Test: `a_closed_reader_is_seen_and_an_open_one_is_not`;
//! `workers/summarizer-convert/tests/orphan.rs`;
//! `crates/trusty-markdown/tests/orphan.rs`

use std::io;

/// How often the worker looks for its host.
#[cfg(unix)]
const INTERVAL: std::time::Duration = std::time::Duration::from_millis(500);

/// Ends this process with status 1 soon after its stdout loses its reader,
/// whatever its other threads are doing. A worker calls it once, before its
/// hello. See the module doc.
///
/// Errors: the thread cannot be started.
#[cfg(unix)]
pub fn exit_when_host_is_gone() -> io::Result<()> {
    std::thread::Builder::new()
        .name("host-watch".into())
        .spawn(|| {
            while !reader_is_gone(libc::STDOUT_FILENO) {
                std::thread::sleep(INTERVAL);
            }
            // `_exit`, not `exit`: exit handlers may wait for a lock the
            // stuck thread holds, and there is no output left to flush.
            // SAFETY: `_exit` has no preconditions and does not return.
            unsafe { libc::_exit(1) }
        })
        .map(drop)
}

/// Does nothing on a target that is not Unix; see the module doc.
#[cfg(not(unix))]
pub fn exit_when_host_is_gone() -> io::Result<()> {
    Ok(())
}

/// Whether the pipe `fd` writes to has no reader left. Never blocks.
#[cfg(unix)]
fn reader_is_gone(fd: libc::c_int) -> bool {
    let mut poll = libc::pollfd {
        fd,
        // macOS reports a closed reader only to a poll that asks for POLLOUT.
        events: libc::POLLOUT,
        revents: 0,
    };
    // SAFETY: `poll` points at one valid pollfd for the whole call.
    let ready = unsafe { libc::poll(&mut poll, 1, 0) };
    ready > 0 && poll.revents & (libc::POLLHUP | libc::POLLERR) != 0
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::fd::AsRawFd;

    #[test]
    fn a_closed_reader_is_seen_and_an_open_one_is_not() {
        let (reader, mut writer) = io::pipe().unwrap();
        assert!(!reader_is_gone(writer.as_raw_fd()));
        writer.write_all(b"unread").unwrap();
        assert!(!reader_is_gone(writer.as_raw_fd()));
        drop(reader);
        // #14377: a process another test starts at the same moment can hold
        // a copy of the reader until it runs its program or ends.
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !reader_is_gone(writer.as_raw_fd()) {
            assert!(std::time::Instant::now() < until, "closed reader not seen");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        let file = tempfile::tempfile().unwrap();
        assert!(!reader_is_gone(file.as_raw_fd()));
    }
}
