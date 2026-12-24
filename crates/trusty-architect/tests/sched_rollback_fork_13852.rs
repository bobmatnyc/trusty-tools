//! #13852: a child between fork and exec holds a lock its parent released.
//!
//! Why: `poll.lock` is a `flock`, shared by every copy of its descriptor. A
//! child forked by any thread while the lock is held has a copy until its
//! exec closes it. A rollback that knew no cycle timeout and tried the lock
//! once then refused although no cycle ran.
//! What: the first rollback's start forks a child and stops it before its
//! exec, so the lock outlives that rollback. The child goes on at the second
//! rollback's first wait. It is released by that wait and not by time, so the
//! result never depends on the host's load. This file holds one test: a
//! parallel one's lock would be copied too.
//! Test: this file.
#![cfg(unix)]

mod cycle_support;
mod sched_support;

use std::cell::RefCell;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::process::{Command, ExitStatus};
use std::thread::JoinHandle;
use std::time::Duration;

use cycle_support::TestResult;
use sched_support::{T0, layout};
use trusty_architect::poller::PollLock;
use trusty_architect::sched::cutover::{Mode, Ops, read_mode, rollback};
use trusty_architect::{Clock, SystemClock};

/// A child stopped between fork and exec.
struct Forked {
    go: UnixStream,
    done: JoinHandle<std::io::Result<ExitStatus>>,
}

impl Forked {
    /// Returns once the child is forked and stopped.
    fn start() -> std::io::Result<Self> {
        let (mut go, stop) = UnixStream::pair()?;
        let done = std::thread::spawn(move || {
            let mut cmd = Command::new("true");
            let hold = move || {
                (&stop).write_all(&[1])?;
                (&stop).read_exact(&mut [0])
            };
            // SAFETY: the closure only writes to and reads from an open
            // socket, which is async-signal-safe.
            unsafe { cmd.pre_exec(hold) };
            cmd.status()
        });
        go.read_exact(&mut [0])?;
        Ok(Self { go, done })
    }

    /// Lets the child exec, and waits for its end.
    fn finish(mut self) -> TestResult {
        self.go.write_all(&[1])?;
        assert!(self.done.join().map_err(|_| "spawn panicked")??.success());
        Ok(())
    }
}

/// The first start forks the child; the first sleep lets it go.
#[derive(Default)]
struct World {
    child: RefCell<Option<Forked>>,
    starts: RefCell<u32>,
}

impl Ops for World {
    fn stop_supervisor(&self) -> Result<String, String> {
        Err("a rollback stops nothing".to_owned())
    }
    fn start_supervisor(&self) -> Result<String, String> {
        *self.starts.borrow_mut() += 1;
        if *self.starts.borrow() == 1 {
            let child = Forked::start().map_err(|e| e.to_string())?;
            self.child.replace(Some(child));
        }
        Ok("started".to_owned())
    }
    fn running_relays(&self) -> Result<Vec<u32>, String> {
        Ok(Vec::new())
    }
}

impl Clock for World {
    fn now_unix(&self) -> f64 {
        T0 as f64
    }
    fn sleep(&self, _: Duration) {
        if let Some(child) = self.child.take() {
            child.finish().expect("the child runs");
        }
    }
}

/// No registry, so the cycle timeout is unknown; no cycle runs either.
#[test]
fn rollback_with_an_unknown_timeout_outwaits_a_forked_copy_of_the_lock() -> TestResult {
    let dir = tempfile::tempdir()?;
    let (l, w) = (layout(dir.path()), World::default());
    rollback(&l, &w, T0, &l.registry(), &SystemClock)?;
    let copied = PollLock::acquire(&l.poll_lock()).is_err();
    let again = rollback(&l, &w, T0 + 1, &l.registry(), &w);
    // Let go before any check, so a failed one leaves no stopped child.
    w.sleep(Duration::ZERO);
    assert!(copied, "the child held the released lock");
    let msg = again?;
    assert!(msg.contains("running cycle is not known"), "{msg}");
    assert_eq!(*w.starts.borrow(), 2);
    assert_eq!(read_mode(&l)?, Mode::Shadow);
    assert!(!l.alerts().exists(), "nothing was refused");
    Ok(())
}
