//! A time limit on every call into a synchronous backend (#7524 P2-L7).
//!
//! Why: a Keychain call can block until someone answers an OS access
//! prompt, which may be never. The `keyring` calls take no timeout, and
//! the request deadline (`store::deadline`) only stops vendor CLIs, so a
//! caller waited on the prompt with no bound.
//! What: [`TimeLimited`] wraps a [`SecretBackend`]. Each call runs on a
//! thread of its own; the caller waits at most the limit, or less when the
//! server's request deadline leaves less, and then gets
//! [`SecretsError::Timeout`] naming the operation. A timeout is never a
//! miss, an empty value or a success. With no time left the call is not
//! started at all. While an abandoned call on an item is still running, a
//! later call on that item fails at once with the same error, so the late
//! write can never land after a newer one. #11429: a `set` that lands after
//! its caller gave up runs the hook its caller parked (`store::late_write`)
//! before the item is released.
//! Test: `time_limit_tests.rs` beside this file.

use std::collections::HashMap;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use super::late_write::{self, LateHook};
use super::{Capabilities, ControlItem, SecretBackend};
use crate::api::{BackendId, SecretKey, SecretValue, SecretsError, VaultName};

/// A backend whose every call returns within a time limit.
///
/// Why: see the module docs.
/// What: forwards each [`SecretBackend`] call to the wrapped backend on a
/// new thread and waits for the result up to the limit.
/// Test: `time_limited_call_that_never_returns_times_out_on_every_operation`,
/// `time_limited_call_passes_results_and_errors_through`,
/// `time_limited_item_with_an_abandoned_call_fails_fast_until_that_call_ends`,
/// `time_limited_set_that_lands_after_its_timeout_runs_its_late_hook`.
#[derive(Debug, Clone)]
pub(crate) struct TimeLimited {
    inner: Arc<dyn SecretBackend>,
    limit: Duration,
    abandoned: Arc<Abandoned>,
}

/// Which item of a key a call touches: its value, one of its agent-control
/// items (#9070, #10386), or the whole vault.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Part {
    Value,
    Control(ControlItem),
    Vault,
}

/// One backend item: for the Keychain, one (service, account) pair.
type Item = (Part, VaultName, Option<SecretKey>);

/// The items with an abandoned call still running, and how many.
#[derive(Debug, Default)]
struct Abandoned(Mutex<HashMap<Item, usize>>);

impl Abandoned {
    fn items(&self) -> MutexGuard<'_, HashMap<Item, usize>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Where one call is. Changed only under its own lock, which is always
/// taken before [`Abandoned`]'s.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Running,
    Abandoned,
    Done,
}

fn lock(phase: &Mutex<Phase>) -> MutexGuard<'_, Phase> {
    phase.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Ends a call on its own thread: marks it done and, if its caller gave up
/// on it, runs its late hook when the call landed, then clears its item.
/// Runs on return and on panic alike.
struct Finish {
    phase: Arc<Mutex<Phase>>,
    abandoned: Arc<Abandoned>,
    item: Item,
    /// #11429: run when the caller gave up and the call then returned `Ok`.
    late: Option<LateHook>,
    /// Set once the call returned `Ok`.
    landed: bool,
}

impl Drop for Finish {
    fn drop(&mut self) {
        let mut phase = lock(&self.phase);
        if *phase == Phase::Abandoned {
            // #11429: under the phase lock and before the item is cleared, so
            // no later call on the item starts before the hook has run. A
            // call its caller still waits for (`Running`) owes no hook: that
            // caller gets the result. A panicking hook must not keep the item
            // refused for good. Its caller no longer waits on this phase lock,
            // and a later call on the item is refused at once, never blocked;
            // `late_write::late_row` bounds its own run.
            if let (true, Some(hook)) = (self.landed, self.late.take()) {
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(hook));
            }
            let mut items = self.abandoned.items();
            if let Some(count) = items.get_mut(&self.item) {
                *count -= 1;
                if *count == 0 {
                    items.remove(&self.item);
                }
            }
        }
        *phase = Phase::Done;
    }
}

impl TimeLimited {
    /// `inner`, with each call bounded by `limit`.
    pub(crate) fn new(inner: Arc<dyn SecretBackend>, limit: Duration) -> Self {
        Self {
            inner,
            limit,
            abandoned: Arc::default(),
        }
    }

    /// Run `call` against the wrapped backend within the time limit.
    ///
    /// What: the limit is the smaller of this wrapper's and the time left
    /// before the request deadline. No time left: [`SecretsError::Timeout`]
    /// before the call starts. The call runs on its own thread; past the
    /// limit the caller gets [`SecretsError::Timeout`], and a call that
    /// panics is a [`SecretsError::Backend`] failure. While an abandoned
    /// call on the same item is still running, the call is not started and
    /// the caller gets [`SecretsError::Timeout`] at once. #11429: `late`
    /// runs on the call's thread only if the caller gave up and the call
    /// then returned `Ok`; on every other path it is dropped unrun.
    // See #7524: a timed-out call's thread is abandoned, not stopped. It
    // stays blocked until the OS call returns (for the Keychain, until its
    // prompt is answered or dismissed), and a write it carries may still
    // land then. No thread can be killed safely, so this is accepted. That
    // late write lands after the index lock is released (#9064), so until
    // the thread ends every later call on its item fails fast: the late
    // write cannot replace a newer one, and no call on that item starts
    // another thread that could be abandoned.
    fn run<T: Send + 'static>(
        &self,
        operation: &'static str,
        part: Part,
        vault: &VaultName,
        key: Option<&SecretKey>,
        late: Option<LateHook>,
        call: impl FnOnce(&dyn SecretBackend) -> Result<T, SecretsError> + Send + 'static,
    ) -> Result<T, SecretsError> {
        let item: Item = (part, vault.clone(), key.cloned());
        let limit = self.effective_limit();
        if limit.is_zero() {
            return Err(self.timeout(operation, part, vault, key, Duration::ZERO, false));
        }
        // #11215: a refusal for a still-hung item is noted as such.
        if self.abandoned.items().contains_key(&item) {
            return Err(self.timeout(operation, part, vault, key, Duration::ZERO, true));
        }
        let phase = Arc::new(Mutex::new(Phase::Running));
        let finish = Finish {
            phase: Arc::clone(&phase),
            abandoned: Arc::clone(&self.abandoned),
            item: item.clone(),
            late,
            landed: false,
        };
        // Capacity 1: a late result is sent without blocking, then dropped.
        let (tx, rx) = mpsc::sync_channel(1);
        let inner = Arc::clone(&self.inner);
        std::thread::Builder::new()
            .name("trusty-secrets-backend-call".to_string())
            .spawn(move || {
                let mut finish = finish;
                let result = call(inner.as_ref());
                finish.landed = result.is_ok();
                // The receiver is gone after a timeout; nothing to report.
                let _ = tx.send(result);
            })
            .map_err(|e| self.failure(vault, key, format!("cannot start the call thread: {e}")))?;
        let ended = || {
            self.failure(
                vault,
                key,
                format!("the {operation} call ended with no result"),
            )
        };
        match rx.recv_timeout(limit) {
            Ok(result) => result,
            Err(RecvTimeoutError::Timeout) => {
                let mut phase = lock(&phase);
                if *phase == Phase::Running {
                    *phase = Phase::Abandoned;
                    *self.abandoned.items().entry(item).or_insert(0) += 1;
                    return Err(self.timeout(operation, part, vault, key, limit, false));
                }
                // It ended between the timeout and the lock; take its result.
                drop(phase);
                rx.try_recv().unwrap_or_else(|_| Err(ended()))
            }
            Err(RecvTimeoutError::Disconnected) => Err(ended()),
        }
    }

    /// This wrapper's limit, cut to the request deadline when one is set.
    fn effective_limit(&self) -> Duration {
        #[cfg(any(feature = "server", feature = "cli-backends"))]
        if let Some(left) = super::deadline::remaining() {
            return left.min(self.limit);
        }
        self.limit
    }

    /// The time-out error for `operation`, noted for this thread (#11215).
    fn timeout(
        &self,
        operation: &'static str,
        part: Part,
        vault: &VaultName,
        key: Option<&SecretKey>,
        waited: Duration,
        abandoned_item: bool,
    ) -> SecretsError {
        // #11215: the reply and the audit row read the wait from this note.
        // #11786: the note also names the Keychain item that did not answer.
        super::timeout_note::note(
            self.inner.id().to_string(),
            waited,
            abandoned_item,
            self.service(part, vault),
            self.inner.blob_store().is_some(),
        );
        // #11786: a Keychain control item is named by its own service and
        // account, as a named item is, so the error text names the item.
        let (vault, key) = match part {
            Part::Control(item) if self.is_keychain() => (
                super::keychain::control_service(item).to_owned(),
                super::keychain::agents_account(vault, key),
            ),
            _ => (vault.to_string(), key_text(key)),
        };
        SecretsError::Timeout {
            backend: self.inner.id().to_string(),
            operation,
            vault,
            key,
            waited,
        }
    }

    fn is_keychain(&self) -> bool {
        self.inner.id().as_str() == BackendId::KEYCHAIN
    }

    /// The Keychain service of `part` in `vault`: the vault for a value, the
    /// control item's own service, `None` for a vault-wide call or a backend
    /// that is not the Keychain (#11786).
    /// Test: `time_limited_timeout_names_the_keychain_service_of_the_item`.
    fn service(&self, part: Part, vault: &VaultName) -> Option<String> {
        if !self.is_keychain() {
            return None;
        }
        match part {
            Part::Value => Some(vault.to_string()),
            Part::Control(item) => Some(super::keychain::control_service(item).to_owned()),
            Part::Vault => None,
        }
    }

    fn failure(&self, vault: &VaultName, key: Option<&SecretKey>, reason: String) -> SecretsError {
        SecretsError::Backend {
            backend: self.inner.id().to_string(),
            vault: vault.to_string(),
            key: key_text(key),
            reason,
        }
    }
}

/// The key an error names; `(none)` for a vault-wide call.
fn key_text(key: Option<&SecretKey>) -> String {
    key.map_or_else(|| "(none)".to_string(), ToString::to_string)
}

impl SecretBackend for TimeLimited {
    fn id(&self) -> BackendId {
        self.inner.id()
    }

    fn capabilities(&self) -> Capabilities {
        self.inner.capabilities()
    }

    fn get(&self, vault: &VaultName, key: &SecretKey) -> Result<Option<SecretValue>, SecretsError> {
        let (v, k) = (vault.clone(), key.clone());
        self.run("get", Part::Value, vault, Some(key), None, move |b| {
            b.get(&v, &k)
        })
    }

    fn set(
        &self,
        vault: &VaultName,
        key: &SecretKey,
        value: &SecretValue,
    ) -> Result<(), SecretsError> {
        let (v, k, value) = (vault.clone(), key.clone(), value.clone());
        // #11429: a write that lands after its caller gave up still runs
        // the hook its caller parked.
        let late = late_write::take();
        self.run("set", Part::Value, vault, Some(key), late, move |b| {
            b.set(&v, &k, &value)
        })
    }

    // #14103: read and write are one call, so a write approved after the time
    // limit still lands with its late hook.
    fn set_noting_prior(
        &self,
        vault: &VaultName,
        key: &SecretKey,
        value: &SecretValue,
    ) -> Result<bool, SecretsError> {
        let (v, k, value) = (vault.clone(), key.clone(), value.clone());
        let late = late_write::take();
        self.run("set", Part::Value, vault, Some(key), late, move |b| {
            b.set_noting_prior(&v, &k, &value)
        })
    }

    fn delete(&self, vault: &VaultName, key: &SecretKey) -> Result<bool, SecretsError> {
        let (v, k) = (vault.clone(), key.clone());
        self.run("delete", Part::Value, vault, Some(key), None, move |b| {
            b.delete(&v, &k)
        })
    }

    fn list_names(&self, vault: &VaultName) -> Result<Vec<SecretKey>, SecretsError> {
        let v = vault.clone();
        self.run("list_names", Part::Vault, vault, None, None, move |b| {
            b.list_names(&v)
        })
    }

    fn holds_agent_controls(&self) -> bool {
        self.inner.holds_agent_controls()
    }

    fn control_item(
        &self,
        item: ControlItem,
        vault: &VaultName,
        key: Option<&SecretKey>,
    ) -> Result<bool, SecretsError> {
        let (v, k) = (vault.clone(), key.cloned());
        self.run(
            "control_item",
            Part::Control(item),
            vault,
            key,
            None,
            move |b| b.control_item(item, &v, k.as_ref()),
        )
    }

    fn set_control_item(
        &self,
        item: ControlItem,
        vault: &VaultName,
        key: Option<&SecretKey>,
        present: bool,
    ) -> Result<(), SecretsError> {
        let (v, k) = (vault.clone(), key.cloned());
        self.run(
            "set_control_item",
            Part::Control(item),
            vault,
            key,
            None,
            move |b| b.set_control_item(item, &v, k.as_ref(), present),
        )
    }

    // #10524: the store is a handle, not a call; its users bound their reads.
    fn blob_store(&self) -> Option<Arc<super::vault_blob::BlobStore>> {
        self.inner.blob_store()
    }
}

#[cfg(test)]
#[path = "time_limit_tests.rs"]
mod tests;
