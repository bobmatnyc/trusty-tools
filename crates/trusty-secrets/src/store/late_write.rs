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
//! names and a length, never a value. [`late_row`] is the hook a `set`
//! parks: it writes the key's index row, retrying a busy index lock.
//! Test: `time_limited_set_that_lands_after_its_timeout_runs_its_late_hook`,
//! `set_approved_after_its_keychain_timeout_is_listed`,
//! `late_row_retries_past_a_held_index_lock`,
//! `late_row_records_a_permanent_index_lock_failure`.

use std::cell::RefCell;
use std::sync::Arc;

use super::index::DEFAULT_LOCK_TIMEOUT;
use super::keychain::KEYCHAIN_CALL_TIMEOUT;
use super::{NamesIndex, platform};
use crate::api::{SecretKey, SecretsError, VaultName};

/// The work a write owes once it lands after its caller gave up.
pub(crate) type LateHook = Box<dyn FnOnce() + Send + 'static>;

/// Records a late index row that could not be written, names only (#11429).
pub(crate) type LateRowAudit = Arc<dyn Fn(&VaultName, &SecretKey, SecretsError) + Send + Sync>;

/// How many index-lock waits a late row makes before it gives up (#11429).
///
/// Why: a `set` holds its vault's index lock across its Keychain call, for
/// up to [`KEYCHAIN_CALL_TIMEOUT`]. One wait of [`DEFAULT_LOCK_TIMEOUT`]
/// lost the row behind a second `set` hung on its own prompt.
/// What: three waits of the index's lock bound, 30 s by default.
pub(crate) const LATE_ROW_ATTEMPTS: u32 = 3;

// #11429: the late row waits out a whole `set` that holds the index lock.
const _: () = assert!(
    DEFAULT_LOCK_TIMEOUT.as_secs() * LATE_ROW_ATTEMPTS as u64 > KEYCHAIN_CALL_TIMEOUT.as_secs()
);

/// The index row a `set` of `key` still owes if its backend write lands
/// after the caller gave up on it (#11429).
///
/// Why: the reply to a Keychain time-out says to verify with
/// `tm secrets list`, which reads only the index; without the row, an
/// approved write still looked failed.
/// What: a [`LateHook`] that upserts `key`'s row (`length`, the time it
/// runs) in `vault`. A lock time-out is retried up to [`LATE_ROW_ATTEMPTS`]
/// waits in all; any other error ends it at once. A row still not written
/// goes to stderr and to `audit`, names and the error only, because no
/// caller is left to answer. The hook holds no value, and runs for at most
/// [`LATE_ROW_ATTEMPTS`] lock waits.
/// Test: `late_row_retries_past_a_held_index_lock`,
/// `late_row_records_a_permanent_index_lock_failure`,
/// `set_approved_after_its_keychain_timeout_is_listed`.
pub(crate) fn late_row(
    index: NamesIndex,
    vault: &VaultName,
    key: &SecretKey,
    length: usize,
    audit: Option<LateRowAudit>,
) -> LateHook {
    let (vault, key) = (vault.clone(), key.clone());
    Box::new(move || {
        let mut attempt = 1;
        let failed = loop {
            match index.upsert(&vault, &key, length, platform::now_unix()) {
                Ok(_) => return,
                Err(SecretsError::LockTimeout { .. }) if attempt < LATE_ROW_ATTEMPTS => {
                    attempt += 1;
                }
                Err(e) => break e,
            }
        };
        eprintln!(
            "trusty-secrets: {key} in {vault} landed after its set timed out, \
             but its index row was not written after {attempt} attempt(s): {failed}"
        );
        if let Some(record) = audit {
            record(&vault, &key, failed);
        }
    })
}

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
