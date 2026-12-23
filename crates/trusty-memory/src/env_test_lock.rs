//! The lib target's one env lock (#5937, #7995; hoisted out of `commands` by
//! #9271).
//!
//! Why: the engine's tests now share a process with the daemon's, and a
//! `--no-default-features` test build has no `commands` module, so the lock
//! has to live where every feature set compiles it.
//! Test: `env_lock_ratchet_tests::env_writing_tests_take_env_test_lock`,
//! `a_waiter_panics_naming_the_holder_when_the_lock_never_changes_hands`,
//! `a_later_waiter_panics_at_once_after_the_bound_trips`.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Mutex as StdMutex, OnceLock, PoisonError};
use std::time::Duration;

use tokio::sync::{Mutex, MutexGuard, oneshot};

/// How long the lock may go without changing hands before a waiter panics.
///
/// Why: #11949 — a holder that never released (a test blocked on the
/// binary's stdin) hung every later env-locked test until the job was killed.
/// What: 300 s. The longest legitimate hold is a cold embedder load under the
/// lock, itself bounded by `DEFAULT_EMBEDDER_INIT_SECS` (180 s); 300 s clears
/// it with margin and still fails a stall well inside CI's 45-minute test job.
/// The clock restarts at every hand-off, so a deep queue of short holders
/// never adds up to the bound.
/// Test: `a_waiter_panics_naming_the_holder_when_the_lock_never_changes_hands`.
const HAND_OFF_BOUND: Duration = Duration::from_secs(300);

/// The env lock with a bounded wait.
///
/// Why: #11949 — an unbounded `tokio::sync::Mutex` wait turns one stalled
/// holder into a hung test binary; a bounded wait turns it into failed tests
/// that name the holder.
/// What: wraps the `tokio::sync::Mutex<()>` and keeps its `lock()` /
/// `blocking_lock()` names and guard type, so call sites are unchanged. Each
/// acquisition records the acquiring thread's name (the test name under
/// libtest) and bumps a hand-off counter. A waiter panics once the counter
/// stays still for a whole `bound`; that trips a latch, and while it is set
/// every later waiter panics at once. The next hand-off clears it.
/// Test: `a_waiter_panics_naming_the_holder_when_the_lock_never_changes_hands`,
/// `a_later_waiter_panics_at_once_after_the_bound_trips`.
pub(crate) struct EnvTestLock {
    mutex: Mutex<()>,
    hand_offs: AtomicU64,
    holder: StdMutex<String>,
    bound: Duration,
    // #12275: set when a waiter's bound trips, so later waiters fail at once
    // instead of each waiting its own `bound` on the same stalled holder.
    stalled: AtomicBool,
}

impl EnvTestLock {
    /// A lock whose waiters give up after `bound` with no hand-off.
    fn with_bound(bound: Duration) -> Self {
        Self {
            mutex: Mutex::new(()),
            hand_offs: AtomicU64::new(0),
            holder: StdMutex::new(String::new()),
            bound,
            stalled: AtomicBool::new(false),
        }
    }

    /// Acquire the lock from async code.
    ///
    /// Why: #11949 — a stalled holder must fail this waiter, not hang it.
    /// What: takes the lock at once when it is free. Otherwise it races the
    /// lock against a watchdog thread, which fires when no hand-off happens
    /// for a whole `bound`; then this call panics naming the bound and the
    /// holder. The watchdog uses no tokio timer, so a paused or timer-less
    /// runtime neither fires it early nor breaks it. After one waiter's
    /// bound trips, a waiter that finds the lock held panics at once.
    /// Test: `a_waiter_panics_naming_the_holder_when_the_lock_never_changes_hands`,
    /// `a_later_waiter_panics_at_once_after_the_bound_trips`.
    pub(crate) async fn lock(&'static self) -> MutexGuard<'static, ()> {
        if let Ok(guard) = self.mutex.try_lock() {
            return self.took(guard);
        }
        // #12275: the holder is already known stalled; do not wait again.
        if self.stalled.load(Ordering::Acquire) {
            panic!(
                "env_test_lock: an earlier waiter already waited {:?} with no hand-off; \
                 holder `{}` still holds it (#12275, #11949)",
                self.bound,
                self.holder_name()
            );
        }
        let (fire, fired) = oneshot::channel::<String>();
        // Dropping `_stop` when this call returns ends the watchdog.
        let (_stop, stopped) = mpsc::channel::<()>();
        std::thread::spawn(move || self.watch(&stopped, fire));
        tokio::select! {
            biased;
            guard = self.mutex.lock() => self.took(guard),
            Ok(holder) = fired => {
                self.stalled.store(true, Ordering::Release);
                panic!(
                    "env_test_lock: no hand-off for {:?}; holder `{holder}` never released it \
                     (#11949)",
                    self.bound
                )
            }
        }
    }

    /// Acquire the lock from sync code; the same bound as [`Self::lock`].
    ///
    /// What: takes the lock at once when it is free, else drives
    /// [`Self::lock`] on a throwaway current-thread runtime. Like tokio's own
    /// `blocking_lock`, it panics when called from inside a runtime.
    /// Test: `a_waiter_panics_naming_the_holder_when_the_lock_never_changes_hands`.
    pub(crate) fn blocking_lock(&'static self) -> MutexGuard<'static, ()> {
        if let Ok(guard) = self.mutex.try_lock() {
            return self.took(guard);
        }
        tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("env_test_lock: build the waiter runtime")
            .block_on(self.lock())
    }

    /// Record the new holder and count the hand-off.
    fn took(&self, guard: MutexGuard<'static, ()>) -> MutexGuard<'static, ()> {
        let name = std::thread::current()
            .name()
            .unwrap_or("<unnamed thread>")
            .to_owned();
        *self.holder.lock().unwrap_or_else(PoisonError::into_inner) = name;
        self.hand_offs.fetch_add(1, Ordering::Release);
        // #12275: a hand-off proves the lock moves again.
        self.stalled.store(false, Ordering::Release);
        guard
    }

    /// The name `took` last recorded.
    fn holder_name(&self) -> String {
        self.holder
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Fire `fire` with the holder's name once a whole `bound` passes with no
    /// hand-off; return early when the waiter drops its end of `stopped`.
    fn watch(&self, stopped: &mpsc::Receiver<()>, fire: oneshot::Sender<String>) {
        let mut seen = self.hand_offs.load(Ordering::Acquire);
        loop {
            match stopped.recv_timeout(self.bound) {
                Err(RecvTimeoutError::Timeout) => {}
                Ok(()) | Err(RecvTimeoutError::Disconnected) => return,
            }
            let now = self.hand_offs.load(Ordering::Acquire);
            if now == seen {
                let holder = self.holder_name();
                // The waiter may have just taken the lock and gone; no one to tell.
                let _ = fire.send(holder);
                return;
            }
            seen = now;
        }
    }
}

/// Process-wide lock for tests that mutate `TRUSTY_DATA_DIR_OVERRIDE` and
/// related env vars.
///
/// Why: Rust's default test runner executes tests in the same process with
/// thread parallelism, but `std::env::set_var` / `remove_var` mutate
/// process-wide state. Tests that pin the data dir override to a tempdir
/// can otherwise observe each other's writes mid-run, with the symptom that
/// the handler resolves the *real* user data dir and the test asserts the
/// wrong directory. Acquiring this lock at the top of each env-touching
/// test forces them to run one-at-a-time without pulling in `serial_test`.
/// What: an [`EnvTestLock`] around a `tokio::sync::Mutex<()>` (chosen over
/// `std::sync::Mutex` so the guard can be held across `.await` points
/// without tripping clippy's `await_holding_lock` lint). Tests hold the guard
/// for the duration of the env-sensitive section.
/// Test: indirectly via the integration tests in `prompt_context` and
/// `inbox_check`.
// #11949: returns the bounded wrapper, not the bare mutex, so a stalled
// holder fails its waiters within `HAND_OFF_BOUND` instead of hanging them.
pub(crate) fn env_test_lock() -> &'static EnvTestLock {
    static LOCK: OnceLock<EnvTestLock> = OnceLock::new();
    LOCK.get_or_init(|| EnvTestLock::with_bound(HAND_OFF_BOUND))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    /// Run one waiter on its own thread; return its panic text, or `None` if
    /// it acquired the lock. A 30 s guard turns an unbounded wait into a
    /// failure instead of a hang.
    fn waiter_panic(lock: &'static EnvTestLock, blocking: bool) -> Option<String> {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let waited = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if blocking {
                    drop(lock.blocking_lock());
                } else {
                    let rt = tokio::runtime::Builder::new_current_thread()
                        .build()
                        .expect("runtime");
                    drop(rt.block_on(lock.lock()));
                }
            }));
            let text = waited.err().map(|payload| {
                payload
                    .downcast_ref::<String>()
                    .cloned()
                    .unwrap_or_else(|| "<non-string panic>".to_owned())
            });
            let _ = tx.send(text);
        });
        rx.recv_timeout(Duration::from_secs(30))
            .expect("waiter still blocked after 30 s: the env_test_lock wait is unbounded")
    }

    /// This thread's name, as `EnvTestLock::took` records it.
    fn this_thread() -> String {
        std::thread::current()
            .name()
            .unwrap_or("<unnamed thread>")
            .to_owned()
    }

    /// Why: #11949 — a holder that never releases must fail its waiters
    /// within the bound, in both acquire forms.
    /// What: holds a private 300 ms lock on this thread for the whole test.
    /// A blocking waiter, then an async one, must each panic naming the
    /// bound and this thread as holder.
    /// Test: this function IS the test.
    #[test]
    fn a_waiter_panics_naming_the_holder_when_the_lock_never_changes_hands() {
        let lock: &'static EnvTestLock = Box::leak(Box::new(EnvTestLock::with_bound(
            Duration::from_millis(300),
        )));
        let _held = lock.blocking_lock();
        let holder = this_thread();
        for blocking in [true, false] {
            let message =
                waiter_panic(lock, blocking).expect("waiter acquired a lock that is still held");
            assert!(
                message.contains("300ms") && message.contains(&holder),
                "blocking={blocking}: panic must name the bound and holder `{holder}`: {message}"
            );
        }
    }

    /// Why: #12275 — once one waiter's bound trips, the holder is known
    /// stalled; every later waiter waiting its own bound turns 114 call
    /// sites into a run that outlasts the CI job.
    /// What: holds a private lock with a 1 s bound. The first waiter panics
    /// on its bound. A second waiter must then panic in under the bound,
    /// with the latch message naming this thread as the original holder.
    /// Test: this function IS the test.
    #[test]
    fn a_later_waiter_panics_at_once_after_the_bound_trips() {
        let bound = Duration::from_secs(1);
        let lock: &'static EnvTestLock = Box::leak(Box::new(EnvTestLock::with_bound(bound)));
        let _held = lock.blocking_lock();
        let holder = this_thread();
        let first = waiter_panic(lock, true).expect("first waiter acquired a held lock");
        assert!(
            first.contains("1s"),
            "first waiter must trip its bound: {first}"
        );

        let started = Instant::now();
        let second = waiter_panic(lock, false).expect("second waiter acquired a held lock");
        let waited = started.elapsed();
        assert!(
            second.contains("#12275") && second.contains(&holder),
            "second waiter must fail on the latch naming holder `{holder}`: {second}"
        );
        assert!(
            waited < bound,
            "second waiter waited {waited:?}, not less than the {bound:?} bound"
        );
    }
}
