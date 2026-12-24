//! The names-only index: which keys each vault holds, never their values.
//!
//! Why: the OS keychain cannot enumerate a service's accounts portably, and
//! `list` must never read values to learn names. The index is the listable
//! record. It also carries per-key metadata no backend stores: value length
//! and `updated_at` (DOC-74 §15.3). #9070, #10386: the agent rule (§15.8)
//! is not index metadata; the backend holds each key's deny, because any
//! same-uid process can edit this file.
//! What: one JSON file per vault under
//! `~/.trusty-tools/trusty-secrets/index/` (root injectable), named by
//! [`VaultName::file_stem`]. Files are 0600 in a 0700 directory, published by
//! temp + rename under an exclusive cross-process lock. A file that does not
//! parse, names another vault, carries an unknown version or field, or holds
//! an invalid key is [`SecretsError::IndexCorrupt`] — never reset.
//! Test: `index_tests.rs` beside this file.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::platform;
use crate::api::methods::{KeyMeta, SetOutcome};
use crate::api::{SecretKey, SecretsError, VaultName};

/// Index directory under `$HOME`.
pub const INDEX_SUBDIR: &str = ".trusty-tools/trusty-secrets/index";

/// The on-disk format version this build reads and writes.
const INDEX_VERSION: u32 = 1;

/// How long a writer waits for the index lock by default.
pub const DEFAULT_LOCK_TIMEOUT: Duration = Duration::from_secs(10);

/// One vault's index file.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct IndexFile {
    version: u32,
    vault: String,
    keys: BTreeMap<String, IndexRow>,
}

/// One key's metadata. There is no field that could hold a value.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct IndexRow {
    length: usize,
    updated_at: u64,
    // #9070: the flag moved to the backend. Accepted so pre-#9070 files
    // still load, ignored on read, and never written.
    #[serde(default, rename = "agents_may_use", skip_serializing)]
    _legacy_agents_may_use: bool,
}

impl IndexFile {
    fn empty(vault: &VaultName) -> Self {
        Self {
            version: INDEX_VERSION,
            vault: vault.to_string(),
            keys: BTreeMap::new(),
        }
    }
}

/// The names-only index rooted at one directory.
///
/// Why: see the module docs.
/// What: stateless apart from its root, its lock bound and, on a server, the
/// per-key turns of mirrored sets, which its clones share (#14103); every
/// call reads the file fresh, so two processes always see each other's
/// published writes.
/// Test: `index_tests.rs`.
#[derive(Debug, Clone)]
pub struct NamesIndex {
    root: PathBuf,
    lock_timeout: Duration,
    #[cfg(feature = "server")]
    key_locks: std::sync::Arc<super::key_locks::KeyLocks>,
}

impl NamesIndex {
    /// An index rooted at `root`. Tests pass a temp directory.
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            lock_timeout: DEFAULT_LOCK_TIMEOUT,
            #[cfg(feature = "server")]
            key_locks: std::sync::Arc::default(),
        }
    }

    /// The per-key turns of mirrored sets, shared by every clone (#14103).
    ///
    /// Test: `dual_set_two_sets_of_one_key_never_leave_the_stores_apart`.
    #[cfg(feature = "server")]
    pub(crate) fn key_locks(&self) -> &super::key_locks::KeyLocks {
        &self.key_locks
    }

    /// The index at `~/.trusty-tools/trusty-secrets/index/`.
    ///
    /// Test: covered by the ignored `keychain_real_roundtrip_store_list_remove`
    /// through [`NamesIndex::at`]; this only resolves `$HOME`.
    pub fn default_location() -> Result<Self, SecretsError> {
        Ok(Self::at(platform::home_dir()?.join(INDEX_SUBDIR)))
    }

    /// Replace the lock wait bound.
    pub fn with_lock_timeout(mut self, timeout: Duration) -> Self {
        self.lock_timeout = timeout;
        self
    }

    /// The index root directory.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The file holding `vault`'s rows.
    ///
    /// Test: `index_file_names_are_flat_and_distinct`.
    pub fn path_for(&self, vault: &VaultName) -> PathBuf {
        self.root.join(format!("{}.json", vault.file_stem()))
    }

    /// Every vault with an index file, sorted (#10524).
    ///
    /// What: the `*.json` file stems under the root that decode to a valid
    /// vault; other files are skipped. A missing root is no vaults; any other
    /// I/O failure is an error, never an empty list.
    /// Test: `index_vaults_lists_each_indexed_vault`.
    pub fn vaults(&self) -> Result<Vec<VaultName>, SecretsError> {
        let entries = match std::fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(source) => {
                return Err(SecretsError::Io {
                    path: self.root.clone(),
                    source,
                });
            }
        };
        let mut vaults = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|source| SecretsError::Io {
                path: self.root.clone(),
                source,
            })?;
            let name = entry.file_name();
            let Some(stem) = name.to_str().and_then(|n| n.strip_suffix(".json")) else {
                continue;
            };
            if let Ok(vault) = VaultName::new(&stem.replace("%2F", "/")) {
                vaults.push(vault);
            }
        }
        vaults.sort();
        Ok(vaults)
    }

    /// Every key in `vault`, sorted by name. A missing file is an empty vault.
    ///
    /// Test: `index_rows_round_trip_without_plaintext`,
    /// `index_corrupt_file_fails_closed_and_is_never_reset`.
    pub fn list(&self, vault: &VaultName) -> Result<Vec<KeyMeta>, SecretsError> {
        let path = self.path_for(vault);
        let file = read_file(&path, vault)?;
        file.keys
            .iter()
            .map(|(name, row)| to_meta(&path, name, row))
            .collect()
    }

    /// One key's row, or `None` when the vault does not index it.
    ///
    /// Test: `index_rows_round_trip_without_plaintext`.
    pub fn get(&self, vault: &VaultName, key: &SecretKey) -> Result<Option<KeyMeta>, SecretsError> {
        let path = self.path_for(vault);
        let file = read_file(&path, vault)?;
        file.keys
            .get(key.as_str())
            .map(|row| to_meta(&path, key.as_str(), row))
            .transpose()
    }

    /// Record a write of `length` characters to `key` at `now`.
    ///
    /// What: creates or refreshes the row. Returns whether the row was new.
    /// Test: `index_rows_round_trip_without_plaintext`.
    pub fn upsert(
        &self,
        vault: &VaultName,
        key: &SecretKey,
        length: usize,
        now: u64,
    ) -> Result<SetOutcome, SecretsError> {
        self.upsert_with(vault, key, length, now, |_| Ok(()), |_, err| err)
    }

    /// [`NamesIndex::upsert`], running `write` under the index lock first.
    ///
    /// Why: #9064 — the backend write must happen only once the index is
    /// known to be readable and is locked. Writing the backend first left an
    /// orphaned Keychain entry whenever the index was corrupt or locked.
    /// What: takes the lock, re-reads the index (a corrupt file or a lock
    /// timeout fails here, before `write` runs), calls `write` with the
    /// outcome the upsert will have, and only on its success mutates and
    /// publishes the row. A `write` error leaves the index untouched. If the
    /// publish fails after `write` succeeded, `compensate` runs with the
    /// outcome and the publish error while the lock is still held, so no
    /// other writer can commit between the failed publish and the undo; its
    /// return value is the error the caller sees.
    /// Test: `store_set_fails_closed_on_the_index_before_the_backend_write`,
    /// `store_set_compensates_a_new_key_when_the_index_publish_fails`,
    /// `store_set_reports_an_orphan_when_compensation_fails`.
    pub(crate) fn upsert_with(
        &self,
        vault: &VaultName,
        key: &SecretKey,
        length: usize,
        now: u64,
        write: impl FnOnce(SetOutcome) -> Result<(), SecretsError>,
        compensate: impl FnOnce(SetOutcome, SecretsError) -> SecretsError,
    ) -> Result<SetOutcome, SecretsError> {
        self.update_or(vault, compensate, |file| {
            let outcome = if file.keys.contains_key(key.as_str()) {
                SetOutcome::Updated
            } else {
                SetOutcome::New
            };
            write(outcome)?;
            let row = file.keys.entry(key.to_string()).or_insert(IndexRow {
                length,
                updated_at: now,
                _legacy_agents_may_use: false,
            });
            row.length = length;
            row.updated_at = now;
            Ok(outcome)
        })
    }

    /// Drop `key`'s row. Returns whether a row existed.
    ///
    /// Test: `store_delete_removes_entry_and_row`.
    pub fn remove(&self, vault: &VaultName, key: &SecretKey) -> Result<bool, SecretsError> {
        self.remove_with(vault, key, |_| Ok(false))
            .map(|(_, had_row)| had_row)
    }

    /// [`NamesIndex::remove`], running `sweep` under the index lock first.
    ///
    /// Why: #7519 — a delete's backend sweep ran outside the lock, so a
    /// `set` landing between the sweep and the row removal stored a value
    /// whose row the delete then dropped.
    /// What: takes the lock and re-reads the index (a corrupt file or a lock
    /// timeout fails here, before `sweep` runs), calls `sweep`, and only on
    /// its success drops the row and publishes. A `sweep` error leaves the
    /// row in place. `sweep` is told whether the vault indexes no key other
    /// than `key` (#12577: the vault is emptied). Returns `(sweep's result,
    /// whether a row existed)`.
    /// Test: `store_delete_across_holds_the_index_lock_through_the_sweep`,
    /// `store_delete_across_keeps_the_row_when_any_backend_fails`,
    /// `store_delete_of_the_last_key_removes_the_vault_marker`.
    pub(crate) fn remove_with(
        &self,
        vault: &VaultName,
        key: &SecretKey,
        sweep: impl FnOnce(bool) -> Result<bool, SecretsError>,
    ) -> Result<(bool, bool), SecretsError> {
        self.update(vault, |file| {
            let emptied = file.keys.keys().all(|name| name == key.as_str());
            let swept = sweep(emptied)?;
            Ok((swept, file.keys.remove(key.as_str()).is_some()))
        })
    }

    /// The index no longer holds the "agents may use" flag (#9070).
    ///
    /// Why: a flag in this file is one any same-uid process can set.
    /// What: a key the vault does not index is [`SecretsError::NotFound`];
    /// `allowed` is [`SecretsError::Unsupported`], since the index cannot hold
    /// the flag ON; `false` succeeds and writes nothing. The index file is
    /// never changed.
    /// Test: `index_never_holds_the_agents_flag`.
    #[deprecated(
        since = "0.1.3",
        note = "the flag is held by the backend; use SecretStore::set_agents_may_use (#9070)"
    )]
    pub fn set_agents_may_use(
        &self,
        vault: &VaultName,
        key: &SecretKey,
        allowed: bool,
    ) -> Result<(), SecretsError> {
        self.with_row(vault, key, || {
            if allowed {
                // #9070: the index can never hold the flag ON.
                Err(SecretsError::Unsupported {
                    backend: "index".to_string(),
                    operation: "agents_may_use",
                })
            } else {
                Ok(())
            }
        })
    }

    /// Run `act` under the index lock while `key` has a row in `vault`.
    ///
    /// Why: #9070 — the flag write goes to the backend, but must not land
    /// for a key a concurrent delete is removing; a delete takes this lock.
    /// What: takes the lock and re-reads the file (a corrupt file or a lock
    /// timeout fails here), returns [`SecretsError::NotFound`] when the row
    /// is missing, else `act`'s result. Publishes nothing.
    /// Test: `store_agent_deny_survives_an_update_and_clears_on_delete`.
    pub(crate) fn with_row<R>(
        &self,
        vault: &VaultName,
        key: &SecretKey,
        act: impl FnOnce() -> Result<R, SecretsError>,
    ) -> Result<R, SecretsError> {
        platform::create_private_dir(&self.root)?;
        let path = self.path_for(vault);
        platform::with_exclusive_lock(&path, self.lock_timeout, || {
            if read_file(&path, vault)?.keys.contains_key(key.as_str()) {
                act()
            } else {
                Err(SecretsError::NotFound {
                    key: key.to_string(),
                    searched: vault.to_string(),
                })
            }
        })
    }

    /// Run `act` under the index lock with every key name `vault` indexes.
    ///
    /// Why: #10386 — the deny migration must see the same names a
    /// concurrent `set` or `delete` would change, so it runs under their lock.
    /// What: takes the lock and re-reads the file (a corrupt file or a lock
    /// timeout fails here), then `act(names)`. Publishes nothing.
    /// Test: `migration_keep_closed_denies_unflagged_and_opens_flagged`.
    pub(crate) fn with_names<R>(
        &self,
        vault: &VaultName,
        act: impl FnOnce(Vec<SecretKey>) -> Result<R, SecretsError>,
    ) -> Result<R, SecretsError> {
        platform::create_private_dir(&self.root)?;
        let path = self.path_for(vault);
        platform::with_exclusive_lock(&path, self.lock_timeout, || {
            let file = read_file(&path, vault)?;
            let names = file
                .keys
                .keys()
                .map(|name| {
                    SecretKey::new(name).map_err(|_| corrupt(&path, "holds an invalid key name"))
                })
                .collect::<Result<Vec<_>, _>>()?;
            act(names)
        })
    }

    /// Read-modify-write `vault`'s file under the exclusive lock.
    ///
    /// Why: separate processes write the same file; the re-read happens under
    /// the lock so no writer publishes over a row it never saw.
    /// What: ensures the 0700 root, locks, re-reads (a corrupt file aborts
    /// here, before any write), applies `mutate`, and publishes atomically
    /// only if `mutate` succeeded.
    /// Test: `index_concurrent_writers_never_lose_a_name`,
    /// `index_corrupt_file_fails_closed_and_is_never_reset`.
    fn update<R: Copy>(
        &self,
        vault: &VaultName,
        mutate: impl FnOnce(&mut IndexFile) -> Result<R, SecretsError>,
    ) -> Result<R, SecretsError> {
        self.update_or(vault, |_, err| err, mutate)
    }

    /// [`NamesIndex::update`], mapping a publish failure through
    /// `on_publish_error` while the lock is still held.
    ///
    /// Why: #9064 — a caller that wrote outside the index inside `mutate`
    /// must undo that write before another writer can take the lock.
    /// What: `on_publish_error` runs only when `mutate` succeeded and the
    /// serialise-or-publish step then failed; it receives `mutate`'s result
    /// and the publish error and returns the error to report.
    /// Test: `store_set_compensates_a_new_key_when_the_index_publish_fails`,
    /// `store_set_reports_an_orphan_when_compensation_fails`.
    fn update_or<R: Copy>(
        &self,
        vault: &VaultName,
        on_publish_error: impl FnOnce(R, SecretsError) -> SecretsError,
        mutate: impl FnOnce(&mut IndexFile) -> Result<R, SecretsError>,
    ) -> Result<R, SecretsError> {
        platform::create_private_dir(&self.root)?;
        let path = self.path_for(vault);
        platform::with_exclusive_lock(&path, self.lock_timeout, || {
            let mut file = read_file(&path, vault)?;
            let result = mutate(&mut file)?;
            let published = serde_json::to_vec_pretty(&file)
                .map_err(|e| SecretsError::Io {
                    path: path.clone(),
                    source: std::io::Error::other(e.to_string()),
                })
                .and_then(|json| platform::write_private_atomic(&path, &json));
            match published {
                Ok(()) => Ok(result),
                Err(err) => Err(on_publish_error(result, err)),
            }
        })
    }
}

fn corrupt(path: &Path, reason: impl Into<String>) -> SecretsError {
    SecretsError::IndexCorrupt {
        path: path.to_path_buf(),
        reason: reason.into(),
    }
}

/// Parse one index file, failing closed on anything unexpected.
///
/// What: a missing file is an empty index. A parse error is reported by line
/// and column only, never by content. A version or vault mismatch, or a row
/// whose name is not a valid key, is corrupt.
/// Test: `index_corrupt_file_fails_closed_and_is_never_reset`.
fn read_file(path: &Path, vault: &VaultName) -> Result<IndexFile, SecretsError> {
    let raw = match std::fs::read(path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(IndexFile::empty(vault));
        }
        Err(source) => {
            return Err(SecretsError::Io {
                path: path.to_path_buf(),
                source,
            });
        }
    };
    let file: IndexFile = serde_json::from_slice(&raw).map_err(|e| {
        corrupt(
            path,
            format!("does not parse at line {} column {}", e.line(), e.column()),
        )
    })?;
    if file.version != INDEX_VERSION {
        return Err(corrupt(
            path,
            format!("unsupported version {}", file.version),
        ));
    }
    if file.vault != vault.as_str() {
        return Err(corrupt(path, "names a different vault"));
    }
    if file.keys.keys().any(|name| SecretKey::new(name).is_err()) {
        return Err(corrupt(path, "holds an invalid key name"));
    }
    Ok(file)
}

/// A row as [`KeyMeta`]. The flag is always OFF here: only the backend can
/// report it ON ([`super::SecretStore::list`]).
fn to_meta(path: &Path, name: &str, row: &IndexRow) -> Result<KeyMeta, SecretsError> {
    let name = SecretKey::new(name).map_err(|_| corrupt(path, "holds an invalid key name"))?;
    Ok(KeyMeta {
        name,
        length: row.length,
        updated_at: row.updated_at,
        // #9070: a hand-edited `"agents_may_use": true` is never reported.
        agents_may_use: false,
        // #10998: likewise only the backend reports the push-only mark.
        agents_push_only: false,
    })
}
