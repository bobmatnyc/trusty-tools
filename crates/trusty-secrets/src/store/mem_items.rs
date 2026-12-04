//! An in-memory [`ItemStore`] with injectable faults, for tests only
//! (#10524).
//!
//! Why: no test may read or write the real login Keychain; the blob, the
//! migration and the unlock snapshot are all proven against this fake.
//! What: a map of item id to text, a read counter (a Keychain read is a
//! prompt), and faults: a failing read, write or delete for one item, a
//! write that stores other text than it was given (a read-back mismatch),
//! a delete budget after which every delete fails, a delay inside each
//! write to widen races, a one-shot hook run inside a read, and a log of
//! every call. #12479: it models the Keychain ACL too — an item created by
//! a write trusts the fake caller's requirement, an update keeps the
//! item's old requirement, and a delete drops it — plus a write fault that
//! fires once per armed item. #12590: a one-shot hook inside a write or
//! delete, to hold one Keychain change past a deadline.
//! Test: used by `vault_blob_tests.rs`, `blob_migrate_tests.rs` and the
//! server's unlock tests.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use zeroize::Zeroizing;

use super::caller_signing::{AD_HOC_REASON, CallerSigning};
use super::vault_blob::{Blob, ItemId, ItemStore, item_error};
use crate::api::SecretsError;

/// The fake store. Every field is public to the tests that arm it.
#[derive(Debug, Default)]
pub(crate) struct MemItems {
    pub(crate) items: Mutex<BTreeMap<ItemId, String>>,
    pub(crate) reads: AtomicUsize,
    pub(crate) fail_read: Mutex<BTreeSet<ItemId>>,
    pub(crate) fail_write: Mutex<BTreeSet<ItemId>>,
    pub(crate) garble_write: Mutex<BTreeSet<ItemId>>,
    /// Deletes allowed before every later one fails; `None` is unlimited.
    pub(crate) delete_budget: Mutex<Option<usize>>,
    pub(crate) write_delay: Mutex<Option<Duration>>,
    /// Every call in order: `("read" | "write" | "delete", item)`.
    pub(crate) calls: Mutex<Vec<(&'static str, ItemId)>>,
    /// Run once inside the next read of its item, after the text is read.
    pub(crate) read_hook: Mutex<Option<ReadHook>>,
    /// The process the calls come from (#12479).
    pub(crate) caller: Mutex<FakeCaller>,
    /// The requirement each item's ACL trusts (#12479).
    pub(crate) trusts: Mutex<BTreeMap<ItemId, String>>,
    /// Items whose next write fails, once each (#12479).
    pub(crate) fail_write_once: Mutex<BTreeSet<ItemId>>,
    /// Run once inside the next write or delete of its item, before it
    /// lands: a Keychain change held past a deadline (#12590).
    pub(crate) change_hook: Mutex<Option<ReadHook>>,
}

/// The calling binary, as a Keychain ACL sees it (#12479).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum FakeCaller {
    /// Ad-hoc: its requirement is `cdhash <hash>`.
    AdHoc(String),
    /// Developer ID: its requirement is this designated requirement.
    Signed(String),
}

impl Default for FakeCaller {
    fn default() -> Self {
        Self::AdHoc("0000".to_owned())
    }
}

impl FakeCaller {
    /// The requirement an item this caller creates trusts.
    pub(crate) fn requirement(&self) -> String {
        match self {
            Self::AdHoc(hash) => format!("cdhash {hash}"),
            Self::Signed(requirement) => requirement.clone(),
        }
    }
}

/// A one-shot hook inside a read of item `.0`: the write window of a
/// Keychain prompt, made deterministic (#11786).
pub(crate) struct ReadHook(pub(crate) ItemId, pub(crate) Box<dyn FnOnce() + Send>);

impl std::fmt::Debug for ReadHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("ReadHook").field(&self.0).finish()
    }
}

impl MemItems {
    /// The store holding `items`.
    pub(crate) fn with(items: &[(&ItemId, &str)]) -> Self {
        let store = Self::default();
        for (id, text) in items {
            store.put_raw(id, text);
        }
        store
    }

    /// Act as `caller` from now on.
    pub(crate) fn act_as(&self, caller: FakeCaller) {
        *self.caller.lock().unwrap() = caller;
    }

    /// The requirement item `id`'s ACL trusts, if it exists.
    pub(crate) fn trusted_by(&self, id: &ItemId) -> Option<String> {
        self.trusts.lock().unwrap().get(id).cloned()
    }

    /// Record that the current caller created `id`, unless it already exists.
    fn pin_if_new(&self, id: &ItemId) {
        let requirement = self.caller.lock().unwrap().requirement();
        self.trusts
            .lock()
            .unwrap()
            .entry(id.clone())
            .or_insert(requirement);
    }

    /// Store `text` at `id` with no fault and no count.
    pub(crate) fn put_raw(&self, id: &ItemId, text: &str) {
        self.pin_if_new(id);
        self.items
            .lock()
            .unwrap()
            .insert(id.clone(), text.to_owned());
    }

    /// The raw text at `id`, uncounted.
    pub(crate) fn raw(&self, id: &ItemId) -> Option<String> {
        self.items.lock().unwrap().get(id).cloned()
    }

    /// Record one call on `id`.
    fn log(&self, op: &'static str, id: &ItemId) {
        self.calls.lock().unwrap().push((op, id.clone()));
    }

    /// How many reads ran.
    pub(crate) fn read_count(&self) -> usize {
        self.reads.load(Ordering::SeqCst)
    }

    /// Run [`Self::change_hook`] if it is armed for `id` (#12590).
    fn run_change_hook(&self, id: &ItemId) {
        let hook = {
            let mut armed = self.change_hook.lock().unwrap();
            match armed.as_ref() {
                Some(ReadHook(item, _)) if item == id => armed.take(),
                _ => None,
            }
        };
        if let Some(ReadHook(_, hook)) = hook {
            hook();
        }
    }
}

/// `text` changed but still well formed: a blob loses its first item, any
/// other text gains a byte.
fn garbled(id: &ItemId, text: &str) -> String {
    match Blob::decode(id, text) {
        Ok(mut blob) if blob.len() > 0 => {
            let first = blob.items().next().map(|(id, _)| id.clone());
            if let Some(first) = first {
                blob.remove(&first);
            }
            blob.encode().map(|t| t.to_string()).unwrap_or_default()
        }
        _ => format!("{text}x"),
    }
}

impl ItemStore for MemItems {
    fn read(&self, id: &ItemId) -> Result<Option<Zeroizing<String>>, SecretsError> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        self.log("read", id);
        if self.fail_read.lock().unwrap().contains(id) {
            return Err(item_error(id, "injected read failure"));
        }
        let text = self.raw(id).map(Zeroizing::new);
        let hook = {
            let mut armed = self.read_hook.lock().unwrap();
            match armed.as_ref() {
                Some(ReadHook(item, _)) if item == id => armed.take(),
                _ => None,
            }
        };
        if let Some(ReadHook(_, hook)) = hook {
            hook();
        }
        Ok(text)
    }

    fn write(&self, id: &ItemId, text: &str) -> Result<(), SecretsError> {
        self.log("write", id);
        if self.fail_write.lock().unwrap().contains(id)
            || self.fail_write_once.lock().unwrap().remove(id)
        {
            return Err(item_error(id, "injected write failure"));
        }
        let delay = *self.write_delay.lock().unwrap();
        if let Some(delay) = delay {
            std::thread::sleep(delay);
        }
        self.run_change_hook(id);
        let stored = if self.garble_write.lock().unwrap().contains(id) {
            garbled(id, text)
        } else {
            text.to_owned()
        };
        self.pin_if_new(id);
        self.items.lock().unwrap().insert(id.clone(), stored);
        Ok(())
    }

    fn delete(&self, id: &ItemId) -> Result<bool, SecretsError> {
        self.log("delete", id);
        self.run_change_hook(id);
        let mut budget = self.delete_budget.lock().unwrap();
        if let Some(left) = budget.as_mut() {
            if *left == 0 {
                return Err(item_error(id, "injected delete failure"));
            }
            *left -= 1;
        }
        self.trusts.lock().unwrap().remove(id);
        Ok(self.items.lock().unwrap().remove(id).is_some())
    }

    fn signing(&self) -> CallerSigning {
        match *self.caller.lock().unwrap() {
            FakeCaller::Signed(_) => CallerSigning::Designated,
            FakeCaller::AdHoc(_) => CallerSigning::AdHoc(AD_HOC_REASON),
        }
    }
}
