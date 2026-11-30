//! What a timed-out backend write does if it lands after all (#11429).
//!
//! Why: a `set` cut at the Keychain time limit is abandoned, not stopped
//! (`store::time_limit`). Once its access prompt is approved, the value
//! lands in the Keychain, but the caller already got the
//! `keychain_access_prompt` error and the index row was never written. So
//! `tm secrets list`, the check that reply names, still showed a new key as
//! missing, and the approved write looked failed.
//! What: [`scoped`] runs one backend write with a [`LateHook`] parked on this
//! thread. The time limit takes it with [`take`] when it starts the write on
//! a thread of its own. It runs the hook on that thread only when its caller
//! already gave up and the write then returned `Ok`, before a later call on
//! the item may start. Every other path drops the hook unrun. A hook holds
//! names and a length, never a value.
//! Test: `time_limited_set_that_lands_after_its_timeout_runs_its_late_hook`,
//! `set_approved_after_its_keychain_timeout_is_listed`.

use std::cell::RefCell;

/// The work a write owes once it lands after its caller gave up.
pub(crate) type LateHook = Box<dyn FnOnce() + Send + 'static>;

thread_local! {
    static HOOK: RefCell<Option<LateHook>> = const { RefCell::new(None) };
}

/// Puts the thread's previous hook back, dropping one left unused, on every
/// exit from [`scoped`], a panic included.
struct Restore(Option<LateHook>);

impl Drop for Restore {
    fn drop(&mut self) {
        HOOK.set(self.0.take());
    }
}

/// Run `write` with `hook` parked on this thread.
///
/// What: a backend call inside `write` that runs under the time limit takes
/// the hook; one that does not leaves it, and it is dropped unrun when
/// `write` returns.
pub(crate) fn scoped<T>(hook: LateHook, write: impl FnOnce() -> T) -> T {
    let _restore = Restore(HOOK.replace(Some(hook)));
    write()
}

/// The hook parked on this thread, if any; it is parked no longer.
pub(crate) fn take() -> Option<LateHook> {
    HOOK.take()
}
