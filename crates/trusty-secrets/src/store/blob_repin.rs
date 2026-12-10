//! Re-pin a Keychain item's access control to this binary (#12479).
//!
//! Why: macOS keeps an item's ACL when the item is updated in place, so an
//! item an ad-hoc build wrote keeps trusting that build's cdhash after
//! `tctl install` signs the binary, and prompts after every upgrade. Only a
//! delete and a fresh add pins the ACL to the current binary's designated
//! requirement.
//! What: [`replace`] deletes an item and adds it again with new text, reads
//! it back, and on any failure after the delete writes the old text back;
//! the failure is still returned. A failed restore would lose the item, so
//! it refuses a migration backup outright: a backup is never re-pinned. [`owned`]
//! re-pins the vault blob with its own text. Callers hold the blob's write
//! lock.
//! Test: `blob_repin_tests.rs` beside this file.

use super::vault_blob::{BACKUP_SERVICE, ItemId, ItemStore, item_error};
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
/// What: a migration backup is refused untouched. With no `old` this is an
/// add. A failed delete changes nothing. A failed add or read-back writes
/// `old` back and returns an error naming the failure and whether the
/// restore landed; a restore that also fails says the item is missing.
/// Never a value in any text.
/// Test: `repin_add_failure_restores_the_value_and_reports_it`,
/// `repin_by_a_signed_binary_pins_the_blob_to_the_designated_requirement`,
/// `repin_refuses_a_backup_and_leaves_it_unchanged`.
pub(crate) fn replace(
    items: &dyn ItemStore,
    id: &ItemId,
    old: Option<&str>,
    text: &str,
) -> Result<(), SecretsError> {
    // #12479: a restore that fails after the delete would lose the backup.
    if id.service == BACKUP_SERVICE {
        return Err(item_error(
            id,
            "a migration backup is never re-pinned; nothing was changed",
        ));
    }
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
                 `tm secrets migrate --rollback` writes back every item the newest \
                 migration backup holds that the Keychain lacks; the backup has the \
                 values from when migrate wrote it, not later changes: {reason}"
            ),
        ),
    })
}

/// Re-pin the vault blob with its own text; 1 when it existed, else 0.
/// Backups are never re-pinned (#12479).
///
/// Test: `repin_by_a_signed_binary_pins_the_blob_to_the_designated_requirement`,
/// `repin_add_failure_restores_the_value_and_reports_it`.
pub(crate) fn owned(items: &dyn ItemStore) -> Result<usize, SecretsError> {
    let id = ItemId::blob();
    let Some(text) = items.read(&id)? else {
        return Ok(0);
    };
    replace(items, &id, Some(&text), &text)?;
    Ok(1)
}

#[cfg(test)]
#[path = "blob_repin_tests.rs"]
mod tests;
