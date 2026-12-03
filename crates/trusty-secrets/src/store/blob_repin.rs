//! Re-pin a Keychain item's access control to this binary (#12479).
//!
//! Why: macOS keeps an item's ACL when the item is updated in place, so an
//! item an ad-hoc build wrote keeps trusting that build's cdhash after
//! `tctl install` signs the binary, and prompts after every upgrade. Only a
//! delete and a fresh add pins the ACL to the current binary's designated
//! requirement.
//! What: [`replace`] deletes an item and adds it again with new text, reads
//! it back, and on any failure after the delete writes the old text back, so
//! the item is never left missing; the failure is still returned. [`owned`]
//! re-pins the items a migration owns (the backup, then the blob) with their
//! own text. Callers hold the blob's write lock.
//! Test: `blob_repin_tests.rs` beside this file.

use super::vault_blob::{ItemId, ItemStore, item_error};
use crate::api::SecretsError;

/// The fixed reason inside `err`, without the item names around it.
fn reason_of(err: &SecretsError) -> String {
    match err {
        SecretsError::Backend { reason, .. } => reason.clone(),
        other => other.to_string(),
    }
}

/// Write `text` to `id` and require the read-back to match it.
fn add_verified(items: &dyn ItemStore, id: &ItemId, text: &str) -> Result<(), SecretsError> {
    items.write(id, text)?;
    match items.read(id)? {
        Some(back) if back.as_str() == text => Ok(()),
        Some(_) => Err(item_error(
            id,
            "the read-back does not match what was written",
        )),
        None => Err(item_error(id, "the item is missing on read-back")),
    }
}

/// Replace item `id`, currently `old`, with `text` by delete + add.
///
/// Why: see the module docs.
/// What: with no `old` this is an add. A failed delete changes nothing. A
/// failed add or read-back writes `old` back and returns an error naming
/// the failure and whether the restore landed; a restore that also fails
/// says the item is missing. Never a value in any text.
/// Test: `repin_add_failure_restores_the_value_and_reports_it`,
/// `repin_by_a_signed_binary_pins_the_blob_to_the_designated_requirement`.
pub(crate) fn replace(
    items: &dyn ItemStore,
    id: &ItemId,
    old: Option<&str>,
    text: &str,
) -> Result<(), SecretsError> {
    if old.is_some() {
        items.delete(id)?;
    }
    let Err(err) = add_verified(items, id, text) else {
        return Ok(());
    };
    let Some(old) = old else {
        return Err(err);
    };
    let reason = reason_of(&err);
    // #12479: never leave the item missing; the old ACL comes back with it.
    Err(match items.write(id, old) {
        Ok(()) => item_error(
            id,
            format!("the re-pin failed and the item was restored unchanged: {reason}"),
        ),
        Err(_) => item_error(
            id,
            format!(
                "the re-pin failed and the item could not be restored, so it is missing; \
                 {}: {reason}",
                recovery_of(id)
            ),
        ),
    })
}

/// What still holds the values once `id` is missing, and the recovery.
// #12479: `owned` re-pins the backup before the blob, and a fresh migrate
// keeps the per-item items, so each claim holds when `id` is the one lost.
fn recovery_of(id: &ItemId) -> &'static str {
    if *id == ItemId::backup() {
        "the vault blob, or before migration the per-item items, still holds every value"
    } else {
        "`tm secrets migrate --rollback` writes back every item the migration backup \
         holds that the Keychain lacks; the backup has the values from when migrate \
         wrote it, not later changes"
    }
}

/// Re-pin the backup, then the blob, each with its own text; how many
/// existed. Stops at the first failure.
///
/// Test: `repin_by_a_signed_binary_pins_the_blob_to_the_designated_requirement`,
/// `repin_add_failure_restores_the_value_and_reports_it`.
pub(crate) fn owned(items: &dyn ItemStore) -> Result<usize, SecretsError> {
    let mut pinned = 0;
    for id in [ItemId::backup(), ItemId::blob()] {
        if let Some(text) = items.read(&id)? {
            replace(items, &id, Some(&text), &text)?;
            pinned += 1;
        }
    }
    Ok(pinned)
}

#[cfg(test)]
#[path = "blob_repin_tests.rs"]
mod tests;
