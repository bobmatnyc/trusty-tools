//! AES-256-GCM sealing of pairing keys, wrapping key in a [`KeyStore`].
//!
//! Why: `registry.sqlite3` holds each browser key sealed by `vault.py`; the
//! Rust broker must open those rows without a re-pair and write rows Python
//! can open (the no-re-pair guarantee, plan section 3 items 9-10).
//! What: sealed = `tb1.` + urlsafe-base64(nonce12 || ciphertext || tag), AAD =
//! the purpose (`browser:<profile>`). The 32-byte key is a base64 generic
//! password, service [`SERVICE`], account = the canonical state path, read
//! under `state/keychain.lock`. The store is a trait so tests never touch a
//! real Keychain; `KeyringStore` is the macOS login-Keychain backend, its
//! reads bounded by [`BoundedKeyStore`] (#12110).
//! Test: `fixture_registry_unseals_every_pairing`, `rust_seal_round_trips_and_binds_aad`
//! in `tests/parity_registry.rs`, `throwaway_keychain_round_trip` (opt-in) in
//! `tests/keychain_optin.rs`.

use std::collections::HashMap;
use std::fs;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use aes_gcm::aead::{Aead, Generate, KeyInit, Nonce, Payload};
use aes_gcm::{Aes256Gcm, Key};
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE};

use crate::private;

/// Sealed-value prefix.
pub const PREFIX: &str = "tb1.";
/// Keychain service of the wrapping key.
pub const SERVICE: &str = "com.trusty.browser.local-credentials";
const NONCE: usize = 12;
const TAG: usize = 16;

/// Why the vault refused.
#[derive(Debug, thiserror::Error)]
pub enum VaultError {
    /// The state directory is not owner-only.
    #[error("Credential directory must be private")]
    NotPrivate,
    /// No key exists and the caller only reads.
    #[error("Trusty Browser Keychain item is missing")]
    Missing,
    /// The key store failed.
    #[error("Cannot access the Trusty Browser login Keychain item: {0}")]
    Store(String),
    /// The stored key is not base64 of 32 bytes.
    #[error("Trusty Browser Keychain item is malformed")]
    BadKey,
    /// Not a `tb1.` value.
    #[error("Invalid sealed credential")]
    Invalid,
    /// Wrong key, wrong purpose, tampered or non-UTF-8 plaintext.
    #[error("Cannot open credential for this workflow or profile")]
    CannotOpen,
    /// Encryption or randomness failed.
    #[error("Cannot seal credential")]
    Seal,
    /// The state path or lock file failed.
    #[error("vault I/O: {0}")]
    Io(#[from] std::io::Error),
    /// #12110: the key store read did not answer within the bound.
    #[error("The login Keychain did not answer within {0:?}; answer any Keychain prompt and retry")]
    KeychainTimeout(Duration),
    /// #12110: an earlier read is still blocked, so this one is refused at once.
    #[error(
        "An earlier login Keychain read is still waiting; answer any Keychain prompt and retry"
    )]
    KeychainBusy,
}

impl VaultError {
    /// True for [`VaultError::KeychainTimeout`] and [`VaultError::KeychainBusy`].
    pub fn is_keychain_stall(&self) -> bool {
        matches!(
            self,
            VaultError::KeychainTimeout(_) | VaultError::KeychainBusy
        )
    }
}

/// A generic-password store addressed by service and account.
pub trait KeyStore: Send + Sync {
    /// The stored value, `None` when absent.
    fn get(&self, service: &str, account: &str) -> Result<Option<String>, VaultError>;
    /// Create or replace the value.
    fn set(&self, service: &str, account: &str, value: &str) -> Result<(), VaultError>;
    /// Remove the value; `Ok(false)` when there was none.
    fn delete(&self, service: &str, account: &str) -> Result<bool, VaultError>;
}

/// An in-memory store for tests and fixtures.
#[derive(Debug, Default)]
pub struct MemoryKeyStore {
    items: Mutex<HashMap<(String, String), String>>,
}

impl MemoryKeyStore {
    /// An empty store.
    pub fn new() -> MemoryKeyStore {
        MemoryKeyStore::default()
    }
}

impl KeyStore for MemoryKeyStore {
    fn get(&self, service: &str, account: &str) -> Result<Option<String>, VaultError> {
        let items = self
            .items
            .lock()
            .map_err(|_| VaultError::Store("poisoned".into()))?;
        Ok(items
            .get(&(service.to_owned(), account.to_owned()))
            .cloned())
    }
    fn set(&self, service: &str, account: &str, value: &str) -> Result<(), VaultError> {
        let mut items = self
            .items
            .lock()
            .map_err(|_| VaultError::Store("poisoned".into()))?;
        items.insert((service.to_owned(), account.to_owned()), value.to_owned());
        Ok(())
    }
    fn delete(&self, service: &str, account: &str) -> Result<bool, VaultError> {
        let mut items = self
            .items
            .lock()
            .map_err(|_| VaultError::Store("poisoned".into()))?;
        Ok(items
            .remove(&(service.to_owned(), account.to_owned()))
            .is_some())
    }
}

/// How long one Keychain read may take before it fails with [`VaultError::KeychainTimeout`].
///
/// Why: a read that raises a Keychain prompt under launchd never returns when
/// nobody answers, and the broker holds its state lock across the read (#12110).
/// What: 10 s. A granted read answers in milliseconds, even with a cold
/// `securityd`, so 10 s is far past any normal read; it is short enough that a
/// socket handler stalled on it still answers well inside a client's patience.
/// A person who answers the prompt after the bound succeeds on the next call,
/// because the blocked read then completes and frees the slot.
/// Test: `a_blocked_get_returns_the_timeout_error_within_the_bound` in `tests/keychain_timeout.rs`.
pub const KEYCHAIN_GET_TIMEOUT: Duration = Duration::from_secs(10);

/// A [`KeyStore`] whose `get` returns within a fixed bound.
///
/// Why: the `keyring` read cannot be cancelled, so the bound runs it on a
/// worker thread and stops waiting for it (#12110).
/// What: `get` runs the inner read on one worker thread and waits at most
/// `bound`. On timeout it answers [`VaultError::KeychainTimeout`] and leaves
/// the worker blocked. Only one worker may exist at a time: while it is
/// blocked past its bound, every `get` answers [`VaultError::KeychainBusy`] at
/// once; while it is merely running, a second `get` waits for it inside the
/// same bound. So at most one thread is ever stuck. When the stuck read
/// returns, its result is dropped and the slot frees. `set` and `delete` call
/// the inner store directly.
/// Test: `a_blocked_get_returns_the_timeout_error_within_the_bound`,
/// `a_second_get_while_one_is_stuck_fails_fast_without_a_second_thread`,
/// `an_answering_store_still_returns_its_value` in `tests/keychain_timeout.rs`.
pub struct BoundedKeyStore {
    inner: Arc<dyn KeyStore>,
    gate: Arc<Gate>,
}

impl std::fmt::Debug for BoundedKeyStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BoundedKeyStore")
            .field("bound", &self.gate.bound)
            .finish_non_exhaustive()
    }
}

impl BoundedKeyStore {
    /// `inner` with every `get` bounded by `bound`.
    pub fn new(inner: Arc<dyn KeyStore>, bound: Duration) -> BoundedKeyStore {
        BoundedKeyStore {
            inner,
            gate: Arc::new(Gate {
                bound,
                slot: Mutex::new(Slot::default()),
                freed: Condvar::new(),
            }),
        }
    }
}

impl KeyStore for BoundedKeyStore {
    fn get(&self, service: &str, account: &str) -> Result<Option<String>, VaultError> {
        let inner = Arc::clone(&self.inner);
        let (service, account) = (service.to_owned(), account.to_owned());
        self.gate.run(move || inner.get(&service, &account))
    }
    fn set(&self, service: &str, account: &str, value: &str) -> Result<(), VaultError> {
        self.inner.set(service, account, value)
    }
    fn delete(&self, service: &str, account: &str) -> Result<bool, VaultError> {
        self.inner.delete(service, account)
    }
}

/// The single worker slot of a [`BoundedKeyStore`].
#[derive(Debug, Default)]
struct Slot {
    /// A worker thread exists.
    busy: bool,
    /// That worker outlived its caller's bound.
    stuck: bool,
}

struct Gate {
    bound: Duration,
    slot: Mutex<Slot>,
    freed: Condvar,
}

type Read = Result<Option<String>, VaultError>;

impl Gate {
    fn lock(&self) -> MutexGuard<'_, Slot> {
        self.slot.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Run `read` on the one worker, waiting at most `bound` in total.
    fn run(self: &Arc<Self>, read: impl FnOnce() -> Read + Send + 'static) -> Read {
        let deadline = Instant::now() + self.bound;
        let mut slot = self.lock();
        // #12110: one worker at most, so a stuck read never piles up threads.
        while slot.busy {
            if slot.stuck {
                return Err(VaultError::KeychainBusy);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(VaultError::KeychainTimeout(self.bound));
            }
            slot = match self.freed.wait_timeout(slot, left) {
                Ok((guard, _)) => guard,
                Err(poisoned) => poisoned.into_inner().0,
            };
        }
        slot.busy = true;
        drop(slot);
        let (tx, rx) = mpsc::sync_channel(1);
        let release = Release(Arc::clone(self));
        let spawned = std::thread::Builder::new()
            .name("trusty-browser-keychain-get".into())
            .spawn(move || {
                let _release = release;
                let _ = tx.send(read());
            });
        if let Err(e) = spawned {
            // The closure, and with it `release`, dropped: the slot is free again.
            return Err(VaultError::Store(e.to_string()));
        }
        match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(read) => read,
            Err(RecvTimeoutError::Disconnected) => Err(VaultError::Store(
                "the Keychain read ended without an answer".into(),
            )),
            Err(RecvTimeoutError::Timeout) => {
                let mut slot = self.lock();
                // The worker sends before it releases, so an empty channel under the
                // lock means the slot is still this worker's.
                match rx.try_recv() {
                    Ok(read) => read,
                    Err(_) => {
                        slot.stuck = true;
                        Err(VaultError::KeychainTimeout(self.bound))
                    }
                }
            }
        }
    }
}

/// Frees the slot when the worker ends, even by panic.
struct Release(Arc<Gate>);

impl Drop for Release {
    fn drop(&mut self) {
        let mut slot = self.0.lock();
        *slot = Slot::default();
        self.0.freed.notify_all();
    }
}

/// The raw `keyring` calls, unbounded; only [`KeyringStore`] uses them.
#[cfg(target_os = "macos")]
struct RawKeyring;

#[cfg(target_os = "macos")]
impl KeyStore for RawKeyring {
    fn get(&self, service: &str, account: &str) -> Result<Option<String>, VaultError> {
        let entry =
            keyring::Entry::new(service, account).map_err(|e| VaultError::Store(e.to_string()))?;
        match entry.get_password() {
            Ok(v) => Ok(Some(v)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(VaultError::Store(e.to_string())),
        }
    }
    fn set(&self, service: &str, account: &str, value: &str) -> Result<(), VaultError> {
        let entry =
            keyring::Entry::new(service, account).map_err(|e| VaultError::Store(e.to_string()))?;
        entry
            .set_password(value)
            .map_err(|e| VaultError::Store(e.to_string()))
    }
    fn delete(&self, service: &str, account: &str) -> Result<bool, VaultError> {
        let entry =
            keyring::Entry::new(service, account).map_err(|e| VaultError::Store(e.to_string()))?;
        match entry.delete_credential() {
            Ok(()) => Ok(true),
            Err(keyring::Error::NoEntry) => Ok(false),
            Err(e) => Err(VaultError::Store(e.to_string())),
        }
    }
}

/// The process-wide bounded login Keychain: one stuck read per process at most.
#[cfg(target_os = "macos")]
static KEYCHAIN: std::sync::LazyLock<BoundedKeyStore> =
    std::sync::LazyLock::new(|| BoundedKeyStore::new(Arc::new(RawKeyring), KEYCHAIN_GET_TIMEOUT));

/// The macOS login Keychain through the `keyring` crate.
///
/// Never used by default tests: its backend cannot target a keychain file,
/// so any call reaches the login Keychain (and may raise a dialog).
/// `get` is bounded by [`KEYCHAIN_GET_TIMEOUT`] through one process-wide
/// [`BoundedKeyStore`] (#12110).
#[cfg(target_os = "macos")]
#[derive(Debug, Default, Clone, Copy)]
pub struct KeyringStore;

#[cfg(target_os = "macos")]
impl KeyStore for KeyringStore {
    fn get(&self, service: &str, account: &str) -> Result<Option<String>, VaultError> {
        // #12110: an unanswered Keychain prompt must not block the caller forever.
        KEYCHAIN.get(service, account)
    }
    fn set(&self, service: &str, account: &str, value: &str) -> Result<(), VaultError> {
        RawKeyring.set(service, account, value)
    }
    fn delete(&self, service: &str, account: &str) -> Result<bool, VaultError> {
        RawKeyring.delete(service, account)
    }
}

/// The vault of one state directory.
pub struct Vault {
    state: PathBuf,
    service: String,
    store: Box<dyn KeyStore>,
}

impl std::fmt::Debug for Vault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Vault")
            .field("state", &self.state)
            .field("service", &self.service)
            .finish_non_exhaustive()
    }
}

impl Vault {
    /// The vault for `state` (canonicalised) using [`SERVICE`].
    pub fn new(state: &Path, store: Box<dyn KeyStore>) -> Result<Vault, VaultError> {
        Vault::with_service(state, SERVICE, store)
    }

    /// The vault with another Keychain service name (fixtures, tests).
    pub fn with_service(
        state: &Path,
        service: &str,
        store: Box<dyn KeyStore>,
    ) -> Result<Vault, VaultError> {
        Ok(Vault {
            state: fs::canonicalize(state)?,
            service: service.to_owned(),
            store,
        })
    }

    /// The Keychain account: `str(state.resolve())`.
    pub fn account(&self) -> String {
        self.state.to_string_lossy().into_owned()
    }

    fn key(&self, create: bool) -> Result<Key<Aes256Gcm>, VaultError> {
        if !private::private_dir(&fs::metadata(&self.state)?) {
            return Err(VaultError::NotPrivate);
        }
        let lock = private::open_nofollow(&self.state.join("keychain.lock"), false)?;
        // SAFETY: flock on an fd we own; the lock is released when `lock` drops.
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let account = self.account();
        let value = match self.store.get(&self.service, &account)? {
            Some(v) => v,
            None if create => {
                let key = Key::<Aes256Gcm>::try_generate().map_err(|_| VaultError::Seal)?;
                let value = STANDARD.encode(key.as_slice());
                self.store.set(&self.service, &account, &value)?;
                value
            }
            None => return Err(VaultError::Missing),
        };
        let raw = STANDARD
            .decode(value.as_bytes())
            .map_err(|_| VaultError::BadKey)?;
        Key::<Aes256Gcm>::try_from(raw.as_slice()).map_err(|_| VaultError::BadKey)
    }

    /// Seal `value` for `purpose`, creating the wrapping key when absent.
    pub fn seal(&self, purpose: &str, value: &str) -> Result<String, VaultError> {
        let nonce = Nonce::<Aes256Gcm>::try_generate().map_err(|_| VaultError::Seal)?;
        self.seal_with_nonce(purpose, value, nonce.as_slice())
    }

    /// Seal with a caller-chosen 12-byte nonce (deterministic fixtures only).
    pub fn seal_with_nonce(
        &self,
        purpose: &str,
        value: &str,
        nonce: &[u8],
    ) -> Result<String, VaultError> {
        let nonce = Nonce::<Aes256Gcm>::try_from(nonce).map_err(|_| VaultError::Seal)?;
        let cipher = Aes256Gcm::new(&self.key(true)?);
        let body = cipher
            .encrypt(
                &nonce,
                Payload {
                    msg: value.as_bytes(),
                    aad: purpose.as_bytes(),
                },
            )
            .map_err(|_| VaultError::Seal)?;
        let mut raw = nonce.to_vec();
        raw.extend_from_slice(&body);
        Ok(format!("{PREFIX}{}", URL_SAFE.encode(raw)))
    }

    /// Open a sealed value; the key must already exist.
    ///
    /// Why: reads never create a key (an absent key is an error, `vault.py`).
    /// What: Python decodes with `altchars=b"-_", validate=True`, which maps
    /// `-_` to `+/` and then accepts the standard alphabet; this does the same.
    /// Test: `fixture_registry_unseals_every_pairing`, `rust_seal_round_trips_and_binds_aad`.
    pub fn unseal(&self, purpose: &str, value: &str) -> Result<String, VaultError> {
        let encoded = value.strip_prefix(PREFIX).ok_or(VaultError::Invalid)?;
        let encoded: String = encoded
            .chars()
            .map(|c| match c {
                '-' => '+',
                '_' => '/',
                c => c,
            })
            .collect();
        let raw = STANDARD
            .decode(encoded.as_bytes())
            .map_err(|_| VaultError::CannotOpen)?;
        if raw.len() < NONCE + TAG {
            return Err(VaultError::CannotOpen);
        }
        let (nonce, body) = raw.split_at(NONCE);
        let nonce = Nonce::<Aes256Gcm>::try_from(nonce).map_err(|_| VaultError::CannotOpen)?;
        let cipher = Aes256Gcm::new(&self.key(false)?);
        let plain = cipher
            .decrypt(
                &nonce,
                Payload {
                    msg: body,
                    aad: purpose.as_bytes(),
                },
            )
            .map_err(|_| VaultError::CannotOpen)?;
        String::from_utf8(plain).map_err(|_| VaultError::CannotOpen)
    }
}
