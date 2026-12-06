//! Bounds on `secrets.migrate`'s Keychain reads and write lock, and the step
//! it was on when it stopped (#12590).
//!
//! Why: migrate read every legacy item with an unbounded `keyring` call,
//! under a write lock it waited for with no bound. One unanswered Keychain
//! prompt held the request past its deadline, and nothing said where it
//! waited.
//! What: [`Progress`] holds the current [`Step`]. [`write_lock`] waits for
//! the blob's write lock and [`read`] for one item, each at most the time
//! left before the request deadline (`MIGRATE_DEADLINE`), not the 20 s
//! `KEYCHAIN_CALL_TIMEOUT` other callers keep (#12479 AC2); past it they
//! answer [`SecretsError::Timeout`]. A read runs on its
//! own thread. One past its bound is abandoned, not stopped, and holds no
//! lock; until it ends, a later read of the same item is refused at once
//! instead of raising a second prompt. [`may_write`] refuses a write once
//! the deadline has passed; a step calls it before each Keychain write or
//! delete, so a late step starts no write after the reply.
//! [`stop_reason`] and [`late_reason`] name the step and the cause for the
//! audit record and the reply. Outside a request (no deadline) every call is
//! direct and unbounded, as before.
//! Test: `migrate_with_a_legacy_read_that_never_answers_fails_before_the_deadline`,
//! `migrate_waiting_on_a_held_write_lock_fails_before_the_deadline`,
//! `stop_reason_names_the_step_and_the_cause`, `gui_session_answers_on_macos`,
//! `finish_held_past_the_deadline_starts_no_later_delete`,
//! `rollback_past_the_deadline_starts_no_later_write`.

use std::collections::BTreeSet;
use std::fmt;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use zeroize::Zeroizing;

use super::vault_blob::{BlobStore, ItemId, item_error};
use crate::api::{BackendId, SecretsError};

/// How often [`write_lock`] retries a held lock.
const LOCK_POLL: Duration = Duration::from_millis(10);

/// The `operation` of a write-lock time-out.
const LOCK_OPERATION: &str = "write_lock";
/// The `operation` of a read refused because one is still in flight.
const REFUSED_OPERATION: &str = "read_refused";

/// Where a migration step is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Step {
    /// Not yet waiting on anything.
    #[default]
    Starting,
    /// Waiting for the blob's write lock.
    WriteLock,
    /// Reading the vault blob item: the first Keychain call, the probe.
    Probe,
    /// Reading legacy item `n` (1-based) of `of`.
    Legacy { n: usize, of: usize },
    /// Reading migration backup slot `slot`.
    Backup { slot: usize },
    /// Writing (and verifying) the new migration backup.
    WritingBackup,
    /// Writing (and verifying) the vault blob.
    WritingBlob,
    /// Re-pinning the vault blob's access control.
    Repin,
    /// `finish`: deleting the old per-item items, `done` of `of` handled.
    // #12590: the count says how far a stop or a late step got.
    Finishing { done: usize, of: usize },
    /// `rollback`: writing the per-item items back, `done` of `of` written.
    RollingBack { done: usize, of: usize },
}

impl Step {
    /// Whether no Keychain write has started yet at this step.
    fn before_writes(self) -> bool {
        matches!(
            self,
            Self::Starting
                | Self::WriteLock
                | Self::Probe
                | Self::Legacy { .. }
                | Self::Backup { .. }
        )
    }
}

impl fmt::Display for Step {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Starting => f.write_str("starting"),
            Self::WriteLock => f.write_str("waiting for the store write lock"),
            Self::Probe => f.write_str("reading the vault blob item (the first Keychain call)"),
            Self::Legacy { n, of } => write!(f, "reading legacy item {n} of {of}"),
            Self::Backup { slot } => write!(f, "reading migration backup slot {slot}"),
            Self::WritingBackup => f.write_str("writing the migration backup"),
            Self::WritingBlob => f.write_str("writing the vault blob"),
            Self::Repin => f.write_str("re-pinning the vault blob"),
            Self::Finishing { done, of } => {
                write!(f, "deleting the old per-item items, {done} of {of} done")
            }
            Self::RollingBack { done, of } => {
                write!(f, "writing the per-item items back, {done} of {of} done")
            }
        }
    }
}

/// The step a running migration is on, shared with the handler that waits
/// for it.
#[derive(Debug, Default)]
pub(crate) struct Progress(Mutex<Step>);

impl Progress {
    /// Move to `step`.
    pub(crate) fn set(&self, step: Step) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = step;
    }

    /// The current step.
    pub(crate) fn current(&self) -> Step {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Time left before this thread's request deadline; `None` outside one.
#[cfg(any(feature = "server", feature = "cli-backends"))]
fn remaining() -> Option<Duration> {
    super::deadline::remaining()
}

#[cfg(not(any(feature = "server", feature = "cli-backends")))]
fn remaining() -> Option<Duration> {
    None
}

/// The bound on one wait: the time left before the request deadline.
///
/// Why: a person may take longer than `KEYCHAIN_CALL_TIMEOUT` (20 s) to
/// answer a migrate prompt; cutting the wait there dropped the approval.
/// Test: `migrate_blob_read_held_25s_still_saves_its_approval`.
// #12479: the migrate deadline alone bounds the wait, not the 20 s cut-off.
fn bound() -> Option<Duration> {
    remaining()
}

/// A Keychain time-out on item `id`.
fn timeout(id: &ItemId, operation: &'static str, waited: Duration) -> SecretsError {
    SecretsError::Timeout {
        backend: BackendId::KEYCHAIN.to_string(),
        operation,
        vault: id.service.clone(),
        key: id.account.clone(),
        waited,
    }
}

/// Take the blob's write lock, waiting at most the bound.
///
/// # Errors
///
/// [`SecretsError::Timeout`] (operation `write_lock`) when the lock is
/// still held at the bound.
pub(crate) fn write_lock<'s>(
    store: &'s BlobStore,
    progress: &Progress,
) -> Result<MutexGuard<'s, ()>, SecretsError> {
    progress.set(Step::WriteLock);
    let Some(limit) = bound() else {
        return Ok(store.write_lock());
    };
    let start = Instant::now();
    loop {
        if let Some(guard) = store.try_write_lock() {
            return Ok(guard);
        }
        let waited = start.elapsed();
        if waited >= limit {
            return Err(timeout(&ItemId::blob(), LOCK_OPERATION, limit));
        }
        std::thread::sleep(LOCK_POLL.min(limit - waited));
    }
}

/// Clears an item from the in-flight set when its read thread ends, panic
/// included.
struct InFlight(Arc<Mutex<BTreeSet<ItemId>>>, ItemId);

impl Drop for InFlight {
    fn drop(&mut self) {
        lock(&self.0).remove(&self.1);
    }
}

fn lock(set: &Mutex<BTreeSet<ItemId>>) -> MutexGuard<'_, BTreeSet<ItemId>> {
    set.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Read item `id`, waiting at most the bound.
///
/// # Errors
///
/// The item store's error; [`SecretsError::Timeout`] past the bound, with
/// no time left, or (operation `read_refused`) at once while an earlier
/// read of `id` is still running.
// See #7524: a read past its bound is abandoned, not stopped. It stays
// blocked until its prompt is answered or dismissed, writes nothing, and
// holds no lock.
pub(crate) fn read(
    store: &BlobStore,
    id: &ItemId,
) -> Result<Option<Zeroizing<String>>, SecretsError> {
    let Some(limit) = bound() else {
        return store.items().read(id);
    };
    if limit.is_zero() {
        return Err(timeout(id, "read", Duration::ZERO));
    }
    if !lock(store.in_flight()).insert(id.clone()) {
        return Err(timeout(id, REFUSED_OPERATION, Duration::ZERO));
    }
    let flight = InFlight(Arc::clone(store.in_flight()), id.clone());
    let (items, item) = (store.items_handle(), id.clone());
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("trusty-secrets-migrate-read".to_owned())
        .spawn(move || {
            let read = items.read(&item);
            drop(flight);
            let _ = tx.send(read);
        })
        .map_err(|e| item_error(id, format!("cannot start the read thread: {e}")))?;
    match rx.recv_timeout(limit) {
        Ok(read) => read,
        Err(RecvTimeoutError::Timeout) => Err(timeout(id, "read", limit)),
        Err(RecvTimeoutError::Disconnected) => Err(item_error(id, "the read ended with no result")),
    }
}

/// Move to write step `step`, refused once the request deadline has passed.
///
/// Called before every Keychain write or delete (#12590), not once per step.
///
/// # Errors
///
/// [`SecretsError::Timeout`] with no wait when no time is left.
pub(crate) fn may_write(progress: &Progress, step: Step) -> Result<(), SecretsError> {
    progress.set(step);
    match remaining() {
        Some(left) if left.is_zero() => Err(timeout(&ItemId::blob(), "write", Duration::ZERO)),
        _ => Ok(()),
    }
}

/// Whether this process's security session can show a window, so a
/// Keychain prompt; `None` when that cannot be read (#12590).
///
/// What: `SessionGetInfo` for the caller's session, bit
/// `sessionHasGraphicAccess`. A server started from an SSH login has none.
/// It says nothing about whether the screen is locked or the window is
/// in front.
#[cfg(target_os = "macos")]
pub(crate) fn gui_session() -> Option<bool> {
    // Security/AuthSession.h.
    const CALLER_SECURITY_SESSION: u32 = u32::MAX;
    const SESSION_HAS_GRAPHIC_ACCESS: u32 = 0x0010;
    #[link(name = "Security", kind = "framework")]
    unsafe extern "C" {
        fn SessionGetInfo(session: u32, session_id: *mut u32, attributes: *mut u32) -> i32;
    }
    let (mut session_id, mut attributes) = (0_u32, 0_u32);
    // SAFETY: both out-pointers are locals that outlive the call.
    let status =
        unsafe { SessionGetInfo(CALLER_SECURITY_SESSION, &mut session_id, &mut attributes) };
    (status == 0).then_some(attributes & SESSION_HAS_GRAPHIC_ACCESS != 0)
}

/// No macOS session to ask about.
#[cfg(not(target_os = "macos"))]
pub(crate) fn gui_session() -> Option<bool> {
    None
}

/// The audit and reply text for a step stopped by `err`; `None` when `err`
/// is no bounded stop.
///
/// What: names `step`, then the cause: the lock still held, an earlier
/// read still waiting, no time left, no session that can show a prompt,
/// or a read that did not answer, with whether `gui` says this session can
/// show a prompt. It never claims a prompt was shown: that is not knowable.
/// A stop before any write says nothing was changed. Never a key or value.
pub(crate) fn stop_reason(step: Step, err: &SecretsError, gui: Option<bool>) -> Option<String> {
    let cause = match err {
        SecretsError::KeychainNoSession { status, .. } => format!(
            "no Keychain prompt could be shown: this trusty-secrets server has no GUI login \
             session access to the Keychain (OS status {status})"
        ),
        SecretsError::Timeout {
            operation, waited, ..
        } if *operation == LOCK_OPERATION => format!(
            "the lock was still held after {:.1} s by another `secrets.migrate` or Keychain \
             write, most often one waiting on a Keychain prompt",
            waited.as_secs_f64()
        ),
        SecretsError::Timeout { operation, .. } if *operation == REFUSED_OPERATION => {
            "an earlier read of this item is still waiting on its Keychain prompt; answer or \
             dismiss it, then retry"
                .to_owned()
        }
        SecretsError::Timeout { waited, .. } if waited.is_zero() => {
            "no time was left before the request deadline".to_owned()
        }
        SecretsError::Timeout { waited, .. } => {
            // #12590 AC3: the session says whether a prompt CAN show, never
            // whether one did.
            let seen = match gui {
                Some(true) => {
                    "; this server's session can show a prompt, so one may be waiting for \
                     the logged-in user"
                }
                Some(false) => "; this server's session cannot show a Keychain prompt",
                None => "; whether this server's session can show a prompt is unknown",
            };
            format!(
                "a Keychain read did not answer within {:.1} s{seen}",
                waited.as_secs_f64()
            )
        }
        _ => return None,
    };
    let unchanged = if step.before_writes() {
        "; nothing was changed"
    } else {
        ""
    };
    Some(format!("stopped while {step}: {cause}{unchanged}"))
}

/// The audit and reply text for a step still running at the deadline.
pub(crate) fn late_reason(step: Step) -> String {
    format!(
        "stopped while {step}: the step did not finish by the request deadline; the Keychain \
         call it waits on was abandoned, not stopped, so a write under way may still land, \
         and no further write or delete starts"
    )
}

#[cfg(test)]
#[path = "migrate_bounds_tests.rs"]
mod tests;
