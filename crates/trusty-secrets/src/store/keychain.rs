//! The OS Keychain backend over the `keyring` crate (DOC-74 §15.4).
//!
//! Why: the Keychain is the zero-configuration default backend (DOC-74 §6.1)
//! and ships first (§15.4 "Order"). macOS is the only supported platform.
//! What: [`KeychainBackend`] maps a vault to the entry's service and the key
//! to its account: service `trusty/<owner>/<repo>`, account `KEY`. #10386:
//! a key's agent deny is a second item, service [`AGENTS_DENY_SERVICE`],
//! account `<vault>/<key>`, present when the key is denied to agents; a
//! vault's migration marker is service [`DENY_MIGRATED_SERVICE`], account
//! `<vault>`; the pre-#10386 opt-in flag ([`AGENTS_SERVICE`], #9070) is read
//! once by that migration. #10524: once `tm secrets migrate` has run, every
//! one of these items lives inside the one vault blob item
//! (`store::vault_blob`); before it, each is its own item, as above. Every
//! read goes to the OS; nothing is cached here (§15.5); the server's unlock
//! grant holds its own snapshot. `keyring` errors are mapped to
//! fixed diagnostic text by `keyring_reason`, which drops the bytes a
//! `BadEncoding` error carries. On any target but macOS the crate links no
//! `keyring` (#9064), and every operation fails closed with
//! [`SecretsError::UnknownBackend`] rather than reaching `keyring`'s
//! in-memory mock store.
//! #7524 P2-L7: every call runs under [`KEYCHAIN_CALL_TIMEOUT`] (see
//! `store::time_limit`), so an unanswered access prompt cannot hold the
//! caller.
//! Test: `keychain_tests.rs` beside this file (error mapping and the
//! no-backend arm, no OS access); the ignored
//! `keychain_real_roundtrip_store_list_remove` touches the OS.

use std::sync::{Arc, LazyLock};
use std::time::Duration;

use zeroize::Zeroizing;

use super::blob_keychain::BlobKeychain;
use super::caller_signing::CallerSigning;
use super::time_limit::TimeLimited;
#[cfg(target_os = "macos")]
use super::vault_blob::item_error;
use super::vault_blob::{BlobStore, ItemId, ItemStore};
use super::{Capabilities, ControlItem, SecretBackend};
use crate::api::{BackendId, SecretKey, SecretValue, SecretsError, VaultName};

/// How long one Keychain call may run before the caller gets
/// [`SecretsError::Timeout`] (#7524 P2-L7).
///
/// Why: a Keychain call waits on an OS access prompt for as long as the
/// prompt is open. #11429: 20 s, under the 30 s a dashboard bridge waits on
/// `tm secrets set`, so the caller gets the `keychain_access_prompt` reply
/// (outcome unknown, verify with `tm secrets list`) before it gives up itself.
/// What: the default and only limit; a server request's earlier deadline
/// cuts it further. Not configurable.
/// Test: `keychain_backend_runs_every_call_under_the_time_limit`,
/// `time_limited_call_that_never_returns_times_out_on_every_operation`.
pub const KEYCHAIN_CALL_TIMEOUT: Duration = Duration::from_secs(20);

/// The Keychain service holding the pre-#10386 "agents may use" flag items
/// (#9070). Read only by the deny migration.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) const AGENTS_SERVICE: &str = "trusty-secrets.agents";

/// The Keychain service holding the per-key agent deny items (#10386).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) const AGENTS_DENY_SERVICE: &str = "trusty-secrets.agents-deny";

/// The Keychain service holding the per-key push-only marks (#10998).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) const AGENTS_PUSH_ONLY_SERVICE: &str = "trusty-secrets.agents-push-only";

/// The Keychain service holding each vault's deny-migration marker (#10386).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) const DENY_MIGRATED_SERVICE: &str = "trusty-secrets.agents-deny-migrated";

/// The text a control item stores. Only the item's presence is read.
pub(crate) const AGENTS_MARKER: &str = "1";

/// The service holding `item`'s Keychain items.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn control_service(item: ControlItem) -> &'static str {
    match item {
        ControlItem::AgentDeny => AGENTS_DENY_SERVICE,
        ControlItem::LegacyAgentsFlag => AGENTS_SERVICE,
        ControlItem::DenyMigrated => DENY_MIGRATED_SERVICE,
        ControlItem::PushOnly => AGENTS_PUSH_ONLY_SERVICE,
    }
}

/// A control item's account: `<vault>/<key>`, or `<vault>` for a per-vault
/// item.
///
/// What: a key name holds no `/`, so the last segment is always the key and
/// two (vault, key) pairs never share an account.
/// Test: `keychain_agents_account_is_vault_then_key`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn agents_account(vault: &VaultName, key: Option<&SecretKey>) -> String {
    match key {
        Some(key) => format!("{}/{}", vault.as_str(), key.as_str()),
        None => vault.as_str().to_string(),
    }
}

/// The OS keychain, addressed by vault (service) and key (account).
///
/// Why: see the module docs.
/// What: stateless. Capabilities are `READ | WRITE`: the Keychain cannot
/// list a service's accounts, so listing goes through the names-only index.
/// Test: `keychain_capabilities_are_read_write_only`.
#[derive(Debug, Default, Clone, Copy)]
pub struct KeychainBackend {
    _private: (),
}

impl KeychainBackend {
    /// The Keychain backend.
    pub fn new() -> Self {
        Self::default()
    }

    /// The OS Keychain behind [`KEYCHAIN_CALL_TIMEOUT`].
    // #7524 P2-L7: one process-wide wrapper, so every `KeychainBackend`
    // sees which items still have an abandoned call running.
    fn limited() -> &'static TimeLimited {
        static KEYCHAIN: LazyLock<TimeLimited> = LazyLock::new(|| {
            TimeLimited::new(
                Arc::new(BlobKeychain::new(os_blob_store())),
                KEYCHAIN_CALL_TIMEOUT,
            )
        });
        &KEYCHAIN
    }
}

/// The one OS item store every [`KeychainBackend`] shares, with the vault
/// blob layered over it (#10524).
///
/// Why: the blob's write lock only orders writes when every caller in the
/// process goes through the same [`BlobStore`].
pub(crate) fn os_blob_store() -> Arc<BlobStore> {
    static STORE: LazyLock<Arc<BlobStore>> =
        LazyLock::new(|| Arc::new(BlobStore::new(Arc::new(OsItems))));
    Arc::clone(&STORE)
}

/// The unbounded `keyring` item calls; reached through [`TimeLimited`] or
/// the server's unlock snapshot and migration, which bound them themselves.
#[derive(Debug, Clone, Copy)]
struct OsItems;

#[cfg(target_os = "macos")]
fn os_entry(id: &ItemId) -> Result<keyring::Entry, SecretsError> {
    keyring::Entry::new(&id.service, &id.account).map_err(|e| os_error(id, &e))
}

impl ItemStore for OsItems {
    #[cfg(target_os = "macos")]
    fn read(&self, id: &ItemId) -> Result<Option<Zeroizing<String>>, SecretsError> {
        map_read(id, os_entry(id)?.get_password())
    }

    #[cfg(not(target_os = "macos"))]
    fn read(&self, _: &ItemId) -> Result<Option<Zeroizing<String>>, SecretsError> {
        Err(no_os_backend())
    }

    #[cfg(target_os = "macos")]
    fn write(&self, id: &ItemId, text: &str) -> Result<(), SecretsError> {
        os_entry(id)?
            .set_password(text)
            .map_err(|e| os_error(id, &e))
    }

    #[cfg(not(target_os = "macos"))]
    fn write(&self, _: &ItemId, _: &str) -> Result<(), SecretsError> {
        Err(no_os_backend())
    }

    #[cfg(target_os = "macos")]
    fn delete(&self, id: &ItemId) -> Result<bool, SecretsError> {
        map_remove(id, os_entry(id)?.delete_credential())
    }

    #[cfg(not(target_os = "macos"))]
    fn delete(&self, _: &ItemId) -> Result<bool, SecretsError> {
        Err(no_os_backend())
    }

    fn signing(&self) -> CallerSigning {
        super::caller_signing::current()
    }
}

/// Diagnostic text for a `keyring` error, built without any value bytes.
///
/// Why: `keyring::Error::BadEncoding` carries the stored bytes, which are the
/// secret. Its `Debug` prints them. This function is the only path from a
/// `keyring` error to text, and it never formats the error itself for that
/// variant.
/// What: one fixed sentence per variant; platform errors append the OS
/// message (an OS status, never the value); attribute errors name the
/// attribute only. Unknown future variants get a fixed sentence.
/// Test: `keychain_error_text_never_carries_value_bytes`.
#[cfg(target_os = "macos")]
pub(crate) fn keyring_reason(err: &keyring::Error) -> String {
    match err {
        keyring::Error::PlatformFailure(e) => format!("platform secure-storage failure: {e}"),
        keyring::Error::NoStorageAccess(e) => format!("secure storage is not accessible: {e}"),
        keyring::Error::NoEntry => "no such entry".to_string(),
        keyring::Error::BadEncoding(_) => "the stored value is not valid UTF-8".to_string(),
        keyring::Error::TooLong(attr, limit) => {
            format!("the {attr} attribute exceeds the platform limit of {limit}")
        }
        keyring::Error::Invalid(attr, _) => format!("the {attr} attribute is invalid"),
        keyring::Error::Ambiguous(_) => "more than one entry matches".to_string(),
        _ => "unrecognised keyring error".to_string(),
    }
}

/// The macOS `OSStatus` values that mean this process's security session
/// cannot reach the Keychain (#10589).
///
/// Why: a server started from an SSH login runs outside the GUI login
/// session; the Keychain refuses it with one of these, and the caller saw
/// only "the secrets backend failed".
/// What: `errSecInteractionNotAllowed` (-25308), `errSecNotAvailable`
/// (-25291) and `errSecNoSuchKeychain` (-25294).
/// Test: `keychain_no_session_statuses_are_classified`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn is_no_session_status(status: i32) -> bool {
    matches!(status, -25308 | -25291 | -25294)
}

/// The `OSStatus` a `keyring` platform error carries, if any.
#[cfg(target_os = "macos")]
fn os_status(err: &keyring::Error) -> Option<i32> {
    match err {
        keyring::Error::PlatformFailure(e) | keyring::Error::NoStorageAccess(e) => e
            .downcast_ref::<security_framework::base::Error>()
            .map(|e| e.code()),
        _ => None,
    }
}

/// The store error for a failed `keyring` call on item `id`.
///
/// What: a no-session status (see [`is_no_session_status`]) is
/// [`SecretsError::KeychainNoSession`]; anything else is the item's
/// `Backend` error with [`keyring_reason`]'s text.
/// Test: `keychain_interaction_not_allowed_maps_to_no_session`.
#[cfg(target_os = "macos")]
pub(crate) fn os_error(id: &ItemId, err: &keyring::Error) -> SecretsError {
    // #10589: name the cause instead of a generic backend failure.
    match os_status(err).filter(|s| is_no_session_status(*s)) {
        Some(status) => SecretsError::KeychainNoSession {
            vault: id.service.clone(),
            key: id.account.clone(),
            status,
        },
        None => item_error(id, keyring_reason(err)),
    }
}

/// The Keychain service of the item the doctor probe writes, then removes.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) const PROBE_SERVICE: &str = "trusty-secrets.doctor-probe";

/// How long the doctor probe waits for the Keychain (#10589).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub const KEYCHAIN_PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// Write, then remove, the probe item from this process (#10589).
///
/// Why: doctor reported `READ | WRITE` from the backend's flags alone, so a
/// server with no Keychain access looked healthy.
/// What: runs on its own thread under [`KEYCHAIN_PROBE_TIMEOUT`]; a time-out
/// is [`SecretsError::Timeout`] with operation `probe`.
/// Test: `keychain_real_probe_round_trips` (ignored; touches the OS).
#[cfg(target_os = "macos")]
fn probe_os() -> Result<(), SecretsError> {
    let id = ItemId::new(PROBE_SERVICE, "probe");
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let call_id = id.clone();
    std::thread::Builder::new()
        .name("trusty-secrets-keychain-probe".to_string())
        .spawn(move || {
            let result = OsItems
                .write(&call_id, AGENTS_MARKER)
                .and_then(|()| OsItems.delete(&call_id).map(|_| ()));
            let _ = tx.send(result);
        })
        .map_err(|e| item_error(&id, format!("cannot start the probe thread: {e}")))?;
    rx.recv_timeout(KEYCHAIN_PROBE_TIMEOUT).unwrap_or_else(|_| {
        Err(SecretsError::Timeout {
            backend: BackendId::KEYCHAIN.to_string(),
            operation: "probe",
            vault: id.service.clone(),
            key: id.account.clone(),
            waited: KEYCHAIN_PROBE_TIMEOUT,
        })
    })
}

/// Map a `get_password` result: `NoEntry` is a miss, anything else an error
/// whose text carries no value bytes.
///
/// Test: `keychain_read_maps_no_entry_to_none_and_failures_to_errors`,
/// `keychain_error_text_never_carries_value_bytes`.
#[cfg(target_os = "macos")]
pub(crate) fn map_read(
    id: &ItemId,
    result: keyring::Result<String>,
) -> Result<Option<Zeroizing<String>>, SecretsError> {
    match result {
        Ok(value) => Ok(Some(Zeroizing::new(value))),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(e) => Err(os_error(id, &e)),
    }
}

/// Map a `delete_credential` result: `NoEntry` is "nothing existed".
///
/// Test: `keychain_remove_maps_no_entry_to_false_and_failures_to_errors`.
#[cfg(target_os = "macos")]
pub(crate) fn map_remove(id: &ItemId, result: keyring::Result<()>) -> Result<bool, SecretsError> {
    match result {
        Ok(()) => Ok(true),
        Err(keyring::Error::NoEntry) => Ok(false),
        Err(e) => Err(os_error(id, &e)),
    }
}

// #7524 P2-L7: each call goes through `TimeLimited`, never to `keyring`
// directly. `list_names` keeps the trait default: the Keychain cannot list.
impl SecretBackend for KeychainBackend {
    fn id(&self) -> BackendId {
        BackendId::keychain()
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities::READ | Capabilities::WRITE
    }

    fn get(&self, vault: &VaultName, key: &SecretKey) -> Result<Option<SecretValue>, SecretsError> {
        Self::limited().get(vault, key)
    }

    fn set(
        &self,
        vault: &VaultName,
        key: &SecretKey,
        value: &SecretValue,
    ) -> Result<(), SecretsError> {
        Self::limited().set(vault, key, value)
    }

    // #14103: one time-limited call, not two.
    fn set_noting_prior(
        &self,
        vault: &VaultName,
        key: &SecretKey,
        value: &SecretValue,
    ) -> Result<bool, SecretsError> {
        Self::limited().set_noting_prior(vault, key, value)
    }

    fn delete(&self, vault: &VaultName, key: &SecretKey) -> Result<bool, SecretsError> {
        Self::limited().delete(vault, key)
    }

    fn holds_agent_controls(&self) -> bool {
        Self::limited().holds_agent_controls()
    }

    fn control_item(
        &self,
        item: ControlItem,
        vault: &VaultName,
        key: Option<&SecretKey>,
    ) -> Result<bool, SecretsError> {
        Self::limited().control_item(item, vault, key)
    }

    fn set_control_item(
        &self,
        item: ControlItem,
        vault: &VaultName,
        key: Option<&SecretKey>,
        present: bool,
    ) -> Result<(), SecretsError> {
        Self::limited().set_control_item(item, vault, key, present)
    }

    // #10524: the store itself, for the unlock snapshot and the migration.
    fn blob_store(&self) -> Option<Arc<BlobStore>> {
        Self::limited().blob_store()
    }

    // #10589: doctor tests the Keychain from the server's own session.
    #[cfg(target_os = "macos")]
    fn probe(&self) -> Result<(), SecretsError> {
        probe_os()
    }

    #[cfg(not(target_os = "macos"))]
    fn probe(&self) -> Result<(), SecretsError> {
        Err(no_os_backend())
    }
}

/// The error every Keychain operation returns on a target with no OS backend.
///
/// Why: #9064 — `keyring` with no platform feature falls back to an
/// in-memory mock that accepts a write and loses it at exit. A store that
/// reported success there would lose secrets silently, so this build links no
/// `keyring` off macOS and refuses instead.
/// What: [`SecretsError::UnknownBackend`] naming `keychain`. Compiled on every
/// target so the macOS test suite covers it too.
/// Test: `keychain_without_os_backend_fails_closed`,
/// `keychain_backend_fails_closed_off_macos`.
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub(crate) fn no_os_backend() -> SecretsError {
    SecretsError::UnknownBackend {
        backend: BackendId::KEYCHAIN.to_string(),
    }
}

#[cfg(test)]
#[path = "keychain_tests.rs"]
mod tests;
