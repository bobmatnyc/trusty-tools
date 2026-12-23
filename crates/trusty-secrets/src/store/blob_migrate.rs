//! `secrets.migrate`: move per-item Keychain items into the vault blob, and
//! back (#10524, owner ruling 2026-11-19).
//!
//! Why: the one-prompt unlock needs every trusty Keychain item inside the
//! one blob item; owners already hold per-item items, and none may be lost
//! on the way, or on the way back.
//! What: three steps, each under the blob's write lock, so no backend write
//! in this process interleaves with one.
//! - [`migrate`]: read every per-item item the index names; write a new
//!   backup item and verify it by read-back (same ids, same values, compared
//!   in memory); write the blob and verify it the same way. A failed blob
//!   step deletes the blob again, so reads stay on the per-item items. The
//!   old items are never deleted here. With a blob present it changes no
//!   value. #12479: run by a Developer ID binary with a blob present, it
//!   re-pins the blob by delete + add (`blob_repin`), so its ACL trusts the
//!   designated requirement and survives `tctl upgrade`; an existing backup
//!   is never re-pinned. An ad-hoc binary re-pins nothing and says why. With
//!   no blob and a newest backup holding items the new blob would lack (a
//!   blob lost mid re-pin), it refuses and changes nothing.
//! - [`finish`]: with a blob and a decodable backup present, delete the old
//!   per-item items. A failure stops it, names how many went, and leaves
//!   the rest; running it again continues. It never deletes a backup.
//! - [`rollback`]: with a decodable backup present, write every item of the
//!   current blob (or of the newest decodable backup, when the blob is
//!   corrupt) back to its own item, verify each by read-back, and only then
//!   delete the blob. Without one it changes nothing. With no blob it writes
//!   back only the newest backup's items missing per-item (#12479).
//!
//! Backups (#12479): migrate never replaces, overwrites or deletes an
//! existing backup. Backup slot 0 is the `v1` item older builds wrote; slot
//! `n` is account `v1.n` ([`ItemId::backup_at`]). [`Backups::scan`] reads
//! slots 0, 1, 2 ... up to the first absent one, and a new backup takes
//! that slot, so the slot number orders backups and no clock is involved.
//! Rollback uses the highest slot that decodes and skips any that do not.
//!
//! Every step has a dry run that writes nothing. Reports carry counts and
//! key names, never a value.
//!
//! #12590: each step's `_with` form reports its [`Step`] to a [`Progress`]
//! and runs under `migrate_bounds`: the write lock, the blob read, the
//! backup scan and every migrate read wait at most the bound and then fail
//! with a time-out, and no write starts after the request deadline. Migrate
//! reads every item before its first write, so a time-out there writes
//! nothing; a new backup whose blob cannot follow is removed again.
//! Test: `blob_migrate_tests.rs` beside this file.

use super::ControlItem;
use super::blob_keychain::{control_item_id, value_item};
use super::blob_repin;
use super::caller_signing::CallerSigning;
use super::migrate_bounds::{self as bounds, Progress, Step};
use super::vault_blob::{Blob, BlobStore, ItemId, item_error};
use crate::api::{SecretKey, SecretsError, VaultName};

/// The control items a key can carry.
const KEY_CONTROLS: [ControlItem; 3] = [
    ControlItem::AgentDeny,
    ControlItem::LegacyAgentsFlag,
    ControlItem::PushOnly,
];

/// What one step did, or would do on a dry run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct StepReport {
    /// Items moved (migrate, rollback) or old items deleted (finish).
    pub(crate) items: usize,
    /// The `vault/key` names of the value items among them, sorted.
    pub(crate) keys: Vec<String>,
    /// Nothing to do: already migrated (migrate) or already per-item
    /// (rollback).
    pub(crate) already: bool,
    /// Rollback's source: `blob`, or `backup` when the blob is corrupt.
    pub(crate) source: Option<&'static str>,
    /// Owned items now trusting the designated requirement (#12479).
    pub(crate) repinned: usize,
    /// Why no item was re-pinned: the binary is ad-hoc (#12479).
    pub(crate) repin_skipped: Option<&'static str>,
}

/// Every per-item item the index can name: per vault its deny-migration
/// marker; per key its value and its control items.
pub(crate) fn legacy_items(vaults: &[(VaultName, Vec<SecretKey>)]) -> Vec<ItemId> {
    let mut ids = Vec::new();
    for (vault, keys) in vaults {
        ids.push(control_item_id(ControlItem::DenyMigrated, vault, None));
        for key in keys {
            ids.push(value_item(vault, key));
            ids.extend(
                KEY_CONTROLS
                    .iter()
                    .map(|item| control_item_id(*item, vault, Some(key))),
            );
        }
    }
    ids
}

/// The report for `blob`: its size and its value items' names.
fn report_of(blob: &Blob) -> StepReport {
    let mut keys: Vec<String> = blob
        .items()
        .filter(|(id, _)| id.service.starts_with("trusty/"))
        .map(|(id, _)| format!("{}/{}", id.service, id.account))
        .collect();
    keys.sort();
    StepReport {
        items: blob.len(),
        keys,
        ..StepReport::default()
    }
}

/// Read item `id` back and require it to decode to exactly `expected`.
fn verify(store: &BlobStore, id: &ItemId, expected: &Blob) -> Result<(), SecretsError> {
    // #12590: a bounded read; past the deadline it fails, so the caller
    // removes what it wrote.
    let read = bounds::read(store, id)?
        .map(|text| Blob::decode(id, &text))
        .transpose()?;
    match read {
        Some(read) if read.same_as(expected) => Ok(()),
        Some(_) => Err(item_error(
            id,
            "the read-back does not match what was written",
        )),
        None => Err(item_error(id, "the item is missing on read-back")),
    }
}

/// Every migration backup slot present, oldest first (#12479).
///
/// Why: migrate keeps every backup, so rollback must find the newest good
/// one and migrate the next free slot.
/// What: [`Self::scan`] reads slot 0, 1, 2 ... until the first absent one;
/// a slot whose text does not decode is kept as `None`, never trusted.
/// Test: `rollback_picks_the_newest_backup_that_decodes`,
/// `migrate_with_an_existing_backup_adds_a_second_and_keeps_the_first`.
struct Backups(Vec<(ItemId, Option<Blob>)>);

impl Backups {
    /// Read every present slot; a read error stops it. #12590: bounded.
    fn scan(store: &BlobStore, progress: &Progress) -> Result<Self, SecretsError> {
        let mut slots = Vec::new();
        loop {
            progress.set(Step::Backup { slot: slots.len() });
            let id = ItemId::backup_at(slots.len());
            let Some(text) = bounds::read(store, &id)? else {
                return Ok(Self(slots));
            };
            let blob = Blob::decode(&id, &text).ok();
            slots.push((id, blob));
        }
    }

    /// The highest slot that decodes.
    fn newest(&self) -> Option<(&ItemId, &Blob)> {
        self.0
            .iter()
            .rev()
            .find_map(|(id, blob)| blob.as_ref().map(|blob| (id, blob)))
    }

    /// The highest slot's blob that decodes, owned.
    fn into_newest(self) -> Option<Blob> {
        self.0.into_iter().rev().find_map(|(_, blob)| blob)
    }

    /// The first absent slot, where the next backup goes.
    fn next_slot(&self) -> ItemId {
        ItemId::backup_at(self.0.len())
    }
}

/// The error for no decodable backup; nothing was changed.
fn no_backup() -> SecretsError {
    item_error(
        &ItemId::backup(),
        "no migration backup that decodes; nothing was changed",
    )
}

/// Write the new backup to `slot`, absent when the scan ran, and verify it.
///
/// What: on a failed write or read-back the slot is deleted again (it is
/// this run's own item, never an older backup), so rollback never meets a
/// short backup there. A delete that fails says to delete the item (#12479).
fn write_new_backup(
    store: &BlobStore,
    slot: &ItemId,
    blob: &Blob,
    text: &str,
) -> Result<(), SecretsError> {
    let landed = store
        .items()
        .write(slot, text)
        .and_then(|()| verify(store, slot, blob));
    let Err(err) = landed else {
        return Ok(());
    };
    match store.items().delete(slot) {
        Ok(_) => Err(err),
        Err(_) => Err(item_error(
            slot,
            "the new migration backup failed verification and could not be removed; \
             delete this Keychain item, then run `tm secrets migrate` again",
        )),
    }
}

/// How many items `backup` holds that `blob` lacks; 0 with no backup
/// (#12479).
fn backup_lacking(backup: Option<&Blob>, blob: &Blob) -> usize {
    backup.map_or(0, |backup| {
        backup
            .items()
            .filter(|(id, _)| blob.get(id).is_none())
            .count()
    })
}

/// Write back every backup item missing from the per-item layout, each
/// verified by read-back; `already` when none is missing (#12479).
///
/// Why: a blob lost after `finish` leaves the backup as the last copy.
/// What: never overwrites an item that exists, so a value changed since the
/// migration stays; a failed write stops it with an error. A read-back that
/// fails or differs deletes the item and checks the delete: removed, the
/// error says to run rollback again; not removed, it names the item and
/// says to delete it before migrate or rollback runs.
/// Test: `rollback_with_a_lost_blob_restores_from_the_backup`,
/// `rollback_with_a_garbled_restore_removes_it_and_keeps_the_backup`,
/// `double_fault_restore_then_rollback_and_migrate_keep_the_original_backup`.
fn restore_missing(
    store: &BlobStore,
    backup: &Blob,
    dry_run: bool,
    progress: &Progress,
) -> Result<StepReport, SecretsError> {
    let mut missing = Blob::default();
    for (id, value) in backup.items() {
        if store.items().read(id)?.is_none() {
            missing.insert(id.clone(), value);
        }
    }
    if missing.len() == 0 {
        return Ok(StepReport {
            already: true,
            ..StepReport::default()
        });
    }
    let report = StepReport {
        source: Some("backup"),
        ..report_of(&missing)
    };
    if dry_run {
        return Ok(report);
    }
    let of = missing.len();
    for (restored, (id, value)) in missing.items().enumerate() {
        // #12590: checked before EACH write, so none starts past the deadline.
        bounds::may_write(progress, Step::RollingBack { done: restored, of })?;
        store.items().write(id, value)?;
        // #12479: a read error after the write is a mismatch too.
        let matches = matches!(store.items().read(id), Ok(Some(back)) if back.as_str() == value);
        if matches {
            continue;
        }
        // #12479: a bad item left in place reads as present, so a re-run
        // would skip it and migrate would build the blob from it.
        // #12590: so this removal of its own write is not deadline-gated.
        let stopped = format!(
            "rollback stopped after restoring {restored} items: the item did not read \
             back as written"
        );
        return Err(match store.items().delete(id) {
            Ok(true) => item_error(
                id,
                format!("{stopped}, so it was removed; run `tm secrets migrate --rollback` again"),
            ),
            Ok(false) | Err(_) => item_error(
                id,
                format!(
                    "{stopped}, and removing it failed or found no item; delete this \
                     Keychain item if it exists before running `tm secrets migrate` or \
                     `tm secrets migrate --rollback`"
                ),
            ),
        });
    }
    Ok(report)
}

/// Move every present item in `legacy` into the blob, behind a verified
/// backup; on a dry run, only report what would move.
///
/// What: see the module docs. Any error leaves the old items in place and
/// no blob behind (a leftover blob that cannot be deleted is named in the
/// error, so `rollback` can clear it). A failed re-pin restores its item
/// and is returned as an error. Every existing backup is left byte-for-byte.
/// Test: `repin_by_a_signed_binary_pins_the_blob_to_the_designated_requirement`,
/// `repin_by_an_ad_hoc_binary_rewrites_nothing_and_says_why`,
/// `fresh_migrate_by_a_signed_binary_keeps_a_stale_backup_and_adds_one`,
/// `migrate_with_an_existing_backup_adds_a_second_and_keeps_the_first`,
/// `migrate_with_a_lost_blob_refuses_and_keeps_the_backup`.
#[cfg(test)]
pub(crate) fn migrate(
    store: &BlobStore,
    legacy: &[ItemId],
    dry_run: bool,
) -> Result<StepReport, SecretsError> {
    migrate_with(store, legacy, dry_run, &Progress::default())
}

/// The decoded vault blob through one bounded read (#12590): the probe,
/// the first Keychain call a step makes.
fn probe_blob(store: &BlobStore, progress: &Progress) -> Result<Option<Blob>, SecretsError> {
    progress.set(Step::Probe);
    let id = ItemId::blob();
    bounds::read(store, &id)?
        .map(|text| Blob::decode(&id, &text))
        .transpose()
}

/// [`migrate`], reporting each step to `progress` (#12590).
///
/// What: the write lock and every read are bounded (`migrate_bounds`); a
/// time-out on any of them comes before the first write, so it changes
/// nothing. No write starts past the request deadline.
/// Test: `migrate_with_a_legacy_read_that_never_answers_fails_before_the_deadline`,
/// `migrate_waiting_on_a_held_write_lock_fails_before_the_deadline`.
pub(crate) fn migrate_with(
    store: &BlobStore,
    legacy: &[ItemId],
    dry_run: bool,
    progress: &Progress,
) -> Result<StepReport, SecretsError> {
    let _writes = bounds::write_lock(store, progress)?;
    let signing = store.items().signing();
    let repin_skipped = match signing {
        CallerSigning::Designated => None,
        CallerSigning::AdHoc(reason) => Some(reason),
    };
    if let Some(blob) = probe_blob(store, progress)? {
        // #12479: an update keeps the old ACL; delete + add re-pins it.
        let repinned = match signing {
            CallerSigning::Designated if !dry_run => {
                bounds::may_write(progress, Step::Repin)?;
                blob_repin::owned(store.items())?
            }
            _ => 0,
        };
        return Ok(StepReport {
            already: true,
            repinned,
            repin_skipped,
            ..report_of(&blob)
        });
    }
    let mut blob = Blob::default();
    let of = legacy.len();
    for (n, id) in legacy.iter().enumerate() {
        // #12590: each read bounded, and named in a time-out's record.
        progress.set(Step::Legacy { n: n + 1, of });
        if let Some(value) = bounds::read(store, id)? {
            blob.insert(id.clone(), &value);
        }
    }
    // #12479: no blob beside a backup holding more means the blob was lost
    // (a re-pin cut short); a blob built now would drop those items.
    let backups = Backups::scan(store, progress)?;
    let newest = backups.newest();
    let lacking = backup_lacking(newest.map(|(_, b)| b), &blob);
    if let Some((newest_id, _)) = newest.filter(|_| lacking > 0) {
        return Err(item_error(
            newest_id,
            format!(
                "no vault blob, and the migration backup holds {lacking} items the \
                 Keychain no longer has; nothing was changed. Run `tm secrets migrate \
                 --rollback` to write them back from the backup, then migrate again"
            ),
        ));
    }
    let mut report = StepReport {
        repin_skipped,
        ..report_of(&blob)
    };
    if dry_run {
        return Ok(report);
    }
    let text = blob.encode()?;
    let slot = backups.next_slot();
    bounds::may_write(progress, Step::WritingBackup)?;
    // #12479: a new slot, never an existing backup; an add pins its ACL.
    write_new_backup(store, &slot, &blob, &text)?;
    if let Err(late) = bounds::may_write(progress, Step::WritingBlob) {
        // #12590: no blob may follow past the deadline, so this run's own
        // backup goes too; all or nothing.
        let _ = store.items().delete(&slot);
        return Err(late);
    }
    let landed = store
        .items()
        .write(&ItemId::blob(), &text)
        .and_then(|()| verify(store, &ItemId::blob(), &blob));
    if let Err(err) = landed {
        // #10524: no blob, so every read stays on the per-item items.
        return Err(match store.items().delete(&ItemId::blob()) {
            Ok(_) => err,
            Err(_) => item_error(
                &ItemId::blob(),
                "the blob failed verification and could not be removed; run \
                 `tm secrets migrate --rollback`",
            ),
        });
    }
    // #12479: the new backup and the blob were just created by this binary.
    if repin_skipped.is_none() {
        report.repinned = 2;
    }
    Ok(report)
}

/// Delete the old per-item items once the blob and its backup exist.
///
/// What: refuses, deleting nothing, without a blob or a decodable backup.
/// Counts only items that existed. Stops at the first failure, naming the
/// count so far. Never deletes a backup.
#[cfg(test)]
pub(crate) fn finish(
    store: &BlobStore,
    legacy: &[ItemId],
    dry_run: bool,
) -> Result<StepReport, SecretsError> {
    finish_with(store, legacy, dry_run, &Progress::default())
}

/// [`finish`], reporting each step to `progress`; the lock, the blob read
/// and the backup scan are bounded, and no delete starts past the deadline
/// (#12590).
/// Test: `finish_held_past_the_deadline_starts_no_later_delete`,
/// `finish_stuck_in_a_delete_answers_once_and_deletes_no_more`.
pub(crate) fn finish_with(
    store: &BlobStore,
    legacy: &[ItemId],
    dry_run: bool,
    progress: &Progress,
) -> Result<StepReport, SecretsError> {
    let _writes = bounds::write_lock(store, progress)?;
    let Some(blob) = probe_blob(store, progress)? else {
        return Err(item_error(&ItemId::blob(), "not migrated: no vault blob"));
    };
    if Backups::scan(store, progress)?.newest().is_none() {
        return Err(no_backup());
    }
    let mut report = report_of(&blob);
    if dry_run {
        report.items = legacy.len();
        return Ok(report);
    }
    let (mut deleted, of) = (0, legacy.len());
    for (done, id) in legacy.iter().enumerate() {
        // #12590: checked before EACH delete, so none starts past the deadline.
        bounds::may_write(progress, Step::Finishing { done, of })?;
        match store.items().delete(id) {
            Ok(existed) => deleted += usize::from(existed),
            Err(SecretsError::Backend { reason, .. }) => {
                return Err(item_error(
                    id,
                    format!("finish stopped after deleting {deleted} old items: {reason}"),
                ));
            }
            Err(err) => return Err(err),
        }
    }
    report.items = deleted;
    Ok(report)
}

/// Restore the per-item layout from the blob (or the newest backup).
///
/// What: see the module docs. No decodable backup, a failed write or a
/// read-back mismatch stops it with the blob still in place, so reads are
/// unchanged. A backup that does not decode is skipped for an older one.
/// With no blob it writes back only the newest backup's items missing
/// per-item ([`restore_missing`]).
/// Test: `rollback_restores_the_per_item_layout_with_later_writes`,
/// `rollback_with_a_lost_blob_restores_from_the_backup`,
/// `rollback_picks_the_newest_backup_that_decodes`.
#[cfg(test)]
pub(crate) fn rollback(store: &BlobStore, dry_run: bool) -> Result<StepReport, SecretsError> {
    rollback_with(store, dry_run, &Progress::default())
}

/// [`rollback`], reporting each step to `progress`; the lock, the backup
/// scan and the blob read are bounded, and no write or delete starts past
/// the deadline (#12590).
/// Test: `rollback_past_the_deadline_starts_no_later_write`.
pub(crate) fn rollback_with(
    store: &BlobStore,
    dry_run: bool,
    progress: &Progress,
) -> Result<StepReport, SecretsError> {
    let _writes = bounds::write_lock(store, progress)?;
    let Some(backup) = Backups::scan(store, progress)?.into_newest() else {
        return Err(no_backup());
    };
    progress.set(Step::Probe);
    let Some(raw) = bounds::read(store, &ItemId::blob())? else {
        if !dry_run {
            let of = backup.len();
            bounds::may_write(progress, Step::RollingBack { done: 0, of })?;
        }
        // #12479: a lost blob is recovered from the backup, gaps only.
        return restore_missing(store, &backup, dry_run, progress);
    };
    let (source, name) = match Blob::decode(&ItemId::blob(), &raw) {
        Ok(blob) => (blob, "blob"),
        // #10524: the blob is unreadable anyway; the backup is the recovery.
        Err(_) => (backup, "backup"),
    };
    let report = StepReport {
        source: Some(name),
        ..report_of(&source)
    };
    if dry_run {
        return Ok(report);
    }
    let of = source.len();
    for (done, (id, value)) in source.items().enumerate() {
        // #12590: checked before EACH write, so none starts past the deadline.
        bounds::may_write(progress, Step::RollingBack { done, of })?;
        store.items().write(id, value)?;
        let back = store.items().read(id)?;
        if back.as_deref().map(String::as_str) != Some(value) {
            return Err(item_error(
                id,
                "the read-back does not match what was written",
            ));
        }
    }
    // #12590: past the deadline the blob stays, so reads are unchanged.
    bounds::may_write(progress, Step::RollingBack { done: of, of })?;
    store.items().delete(&ItemId::blob())?;
    Ok(report)
}

#[cfg(test)]
#[path = "blob_migrate_tests.rs"]
mod tests;
