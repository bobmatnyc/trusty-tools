//! The cross-process lock around every write of `resume-breaker.json` (#14317).
//!
//! Why: two processes rewrite the counter file — the daemon, and
//! `tm __run-finished` in the pane of a finished `tcode` run. Each reloads,
//! changes and writes the whole map. Without a lock, one writer can write back
//! a map it read before the other's write and erase a counted resume, which
//! lets a sixth automatic resume run inside 24 hours.
//! What: [`CounterLock::acquire`] takes the exclusive `flock(2)` sidecar lock
//! `trusty_common::file_lock` owns (`resume-breaker.json.lock`) on a blocking
//! thread and keeps it until the returned guard drops, so the async reload and
//! write run while it is held. A lock that cannot be taken is an error; the
//! caller treats it as an unwritable counter.
//! Test: `two_counter_writers_do_not_lose_a_counted_resume_14317`.

use std::path::Path;

/// Holds the counter lock until dropped.
///
/// What: dropping the guard drops the release channel, which ends the
/// blocking thread's wait and releases the `flock`.
#[derive(Debug)]
pub(crate) struct CounterLock {
    _release: std::sync::mpsc::Sender<()>,
}

impl CounterLock {
    /// Take the exclusive lock guarding the counter file at `path`.
    ///
    /// Why: `trusty_common::file_lock::with_exclusive_lock` runs a closure on
    /// the calling thread, and the counter's reload and write are async.
    /// What: a blocking-pool thread takes the lock, reports it, and holds it
    /// until the guard drops. Waits up to
    /// `trusty_common::file_lock::DEFAULT_LOCK_TIMEOUT`; a timeout or an
    /// unopenable sidecar is `Err(<reason>)`, and no lock is held.
    /// Test: `two_counter_writers_do_not_lose_a_counted_resume_14317`.
    pub(crate) async fn acquire(path: &Path) -> Result<Self, String> {
        let (held_tx, mut held_rx) = tokio::sync::mpsc::unbounded_channel();
        let (release, released) = std::sync::mpsc::channel::<()>();
        let path = path.to_path_buf();
        tokio::task::spawn_blocking(move || {
            let outcome = trusty_common::file_lock::with_exclusive_lock(&path, || {
                let _ = held_tx.send(Ok(()));
                // Returns once the guard's sender drops.
                let _ = released.recv();
            });
            if let Err(e) = outcome {
                let _ = held_tx.send(Err(e.to_string()));
            }
        });
        match held_rx.recv().await {
            Some(Ok(())) => Ok(Self { _release: release }),
            Some(Err(reason)) => Err(reason),
            None => Err("the lock thread ended before it took the lock".to_string()),
        }
    }
}
