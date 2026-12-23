//! The undo of a new key's backend write after its index write failed
//! (#9064), apart from `secret_store.rs` for the file-size cap.
//!
//! Test: `store_tests.rs`.

use super::SecretBackend;
use crate::api::{SecretKey, SecretsError, VaultName};

/// Delete the entry this call created and return the error to report.
///
/// Why: #9064 — without the undo, the backend holds an entry no index row
/// lists; a failed undo must be reported, not dropped.
/// What: call it only for an entry the same call created (#14103): one that
/// was there before is the user's, and its old value was never read, so it
/// is left as written. On success the `publish` error is returned, on
/// failure [`SecretsError::OrphanedBackendEntry`] carrying both errors.
/// Test: `store_set_compensates_a_new_key_when_the_index_publish_fails`,
/// `store_set_reports_an_orphan_when_compensation_fails`,
/// `store_set_keeps_an_unindexed_item_when_the_index_publish_fails`.
pub(super) fn undo_new(
    backend: &dyn SecretBackend,
    vault: &VaultName,
    key: &SecretKey,
    publish: SecretsError,
) -> SecretsError {
    match backend.delete(vault, key) {
        Ok(_) => publish,
        Err(cleanup) => SecretsError::OrphanedBackendEntry {
            backend: backend.id().to_string(),
            vault: vault.to_string(),
            key: key.to_string(),
            source: Box::new(publish),
            cleanup: Box::new(cleanup),
        },
    }
}
