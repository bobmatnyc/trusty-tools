//! The store lock's release while another thread spawns children (#12183).

use super::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Instant;

/// A fresh descriptor's `LOCK_EX | LOCK_NB` on `path`, released at once.
fn try_exclusive(path: &Path) -> std::io::Result<bool> {
    let probe = std::fs::OpenOptions::new().write(true).open(path)?;
    // SAFETY: the fd is open for the life of `probe`; flock touches nothing else.
    let got = unsafe { libc::flock(probe.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0;
    if got {
        // SAFETY: as above; the unlock frees the lock even if a child holds a copy.
        unsafe { libc::flock(probe.as_raw_fd(), libc::LOCK_UN) };
    }
    Ok(got)
}

/// #12183: a child spawned while a lock fd is open inherits a copy of it, so
/// closing the fd alone left the lock held until that child exec'd. A dropped
/// guard must free the lock at once, whatever another thread spawns.
#[test]
fn a_dropped_lock_is_free_at_once_while_another_thread_spawns_children()
-> Result<(), Box<dyn std::error::Error>> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join(LOCK_FILE);
    let stop = Arc::new(AtomicBool::new(false));
    let spawned = Arc::new(AtomicUsize::new(0));
    let spawner = {
        let (stop, spawned) = (Arc::clone(&stop), Arc::clone(&spawned));
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                let _ = std::process::Command::new("/bin/sh")
                    .args(["-c", "exit 0"])
                    .status();
                spawned.fetch_add(1, Ordering::Relaxed);
            }
        })
    };
    let mut held_after_drop = 0;
    let start = Instant::now();
    // Enough spawns to overlap many drops, bounded in time on a slow host.
    while spawned.load(Ordering::Relaxed) < 300 && start.elapsed() < Duration::from_secs(20) {
        drop(acquire(tmp.path(), Duration::from_secs(5))?);
        if !try_exclusive(&path)? {
            held_after_drop += 1;
        }
        drop(acquire_shared(tmp.path(), Duration::from_secs(5))?);
        if !try_exclusive(&path)? {
            held_after_drop += 1;
        }
    }
    stop.store(true, Ordering::Relaxed);
    spawner.join().map_err(|_| "the spawner panicked")?;
    assert_eq!(
        held_after_drop, 0,
        "lock still held after its guard dropped"
    );
    Ok(())
}
