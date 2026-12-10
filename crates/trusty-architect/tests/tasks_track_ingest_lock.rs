//! The ingest lock's exclusivity, in a test binary of its own (#12520).
//!
//! Why: `Lock` is a `flock` on an open file description. A sibling test in the
//! same process that spawns a child (`sqlite3`, as every test in
//! `tasks_track_ingest.rs` does) copies the fd table at fork, so the child
//! holds the description, and the lock, until its `exec` closes the
//! close-on-exec fd. A `drop(held)` in that window leaves the lock held and a
//! zero-wait re-acquire sees `None`.
//! What: this binary runs no test that spawns a process, so nothing in the
//! process can hold a copy of the lock fd.
//! Test: `ingest_lock_is_exclusive`.
//!
//! Keep every test in this file free of `Command`, `fork` and anything that
//! spawns a process.

use std::time::Duration;

use trusty_architect::tasks::track::ingest_db::Lock;

#[test]
fn ingest_lock_is_exclusive() {
    let tmp = tempfile::tempdir().expect("tmp");
    let p = tmp.path().join("tasks.db.lock");
    let held = Lock::acquire(&p, Duration::ZERO)
        .expect("lock")
        .expect("free");
    let second = Lock::acquire(&p, Duration::from_millis(120)).expect("lock");
    assert!(second.is_none(), "a second ingest waits, then gives up");
    drop(held);
    assert!(
        Lock::acquire(&p, Duration::ZERO).expect("lock").is_some(),
        "the lock is free once the holder drops it"
    );
}
