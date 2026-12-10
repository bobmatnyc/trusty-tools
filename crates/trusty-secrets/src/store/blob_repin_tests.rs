//! Tests for re-pinning the migration's own Keychain items (#12479). Every
//! store is the in-memory fake, whose ACL model stands in for macOS: a
//! create trusts the caller's requirement, an update keeps the old one.
//! None touches a real Keychain.
//!
//! Test: itself.

use std::sync::Arc;
use std::time::{Duration, Instant};

use super::*;
use crate::api::{SecretKey, VaultName};
use crate::store::blob_keychain::value_item;
use crate::store::blob_migrate::{finish, legacy_items, migrate, rollback};
use crate::store::caller_signing::AD_HOC_REASON;
use crate::store::mem_items::{FakeCaller, MemItems};
use crate::store::vault_blob::{BACKUP_SERVICE, Blob, BlobStore};

const VALUE: &str = "sk-fake-repin-a1";
/// A value set through the blob after the migration.
const ROTATED: &str = "sk-fake-repin-rotated-b2";
/// A Developer ID designated requirement, as `codesign -d -r-` prints one.
const DR: &str = "identifier \"com.trusty.trusty-secrets\" and anchor apple generic and \
     certificate leaf[subject.OU] = ABCDE12345";

fn key() -> SecretKey {
    SecretKey::new("A_KEY").unwrap()
}

fn vault() -> VaultName {
    VaultName::new("trusty/acme/web").unwrap()
}

fn legacy() -> Vec<ItemId> {
    legacy_items(&[(vault(), vec![key()])])
}

fn signed() -> FakeCaller {
    FakeCaller::Signed(DR.to_owned())
}

/// One per-item value written by ad-hoc build `old`, migrated by it too, so
/// the blob and the backup trust `cdhash <old>`.
fn migrated_by_ad_hoc(old: &str) -> (Arc<MemItems>, BlobStore) {
    let items = Arc::new(MemItems::default());
    items.act_as(FakeCaller::AdHoc(old.to_owned()));
    items.put_raw(&value_item(&vault(), &key()), VALUE);
    let store = BlobStore::new(Arc::clone(&items) as Arc<dyn ItemStore>);
    migrate(&store, &legacy(), false).unwrap();
    let cdhash = format!("cdhash {old}");
    assert_eq!(items.trusted_by(&ItemId::blob()), Some(cdhash.clone()));
    assert_eq!(items.trusted_by(&ItemId::backup()), Some(cdhash));
    (items, store)
}

/// Whether reading `id` as the fake's current caller would prompt.
fn prompts(items: &MemItems, id: &ItemId) -> bool {
    items.trusted_by(id) != Some(items.caller.lock().unwrap().requirement())
}

/// Why: #12479 AC1 — an item an ad-hoc build wrote keeps trusting its
/// cdhash, so it prompted after every `tctl upgrade`. Migrate run again by
/// the signed binary must leave the blob trusting the designated
/// requirement, values unchanged, so an upgraded build with the same
/// requirement reads with no prompt. The backup is never re-pinned: it
/// keeps its text and its ACL. The pre-fix migrate changed nothing with a
/// blob present, so the blob still trusted the cdhash.
/// Test: itself.
#[test]
fn repin_by_a_signed_binary_pins_the_blob_to_the_designated_requirement() {
    let (items, store) = migrated_by_ad_hoc("aaaa");
    let blob_text = items.raw(&ItemId::blob()).unwrap();
    let backup_text = items.raw(&ItemId::backup()).unwrap();

    items.act_as(signed());
    let report = migrate(&store, &legacy(), false).unwrap();
    assert!(report.already);
    assert_eq!(report.repinned, 1);
    assert_eq!(report.repin_skipped, None);
    assert_eq!(items.trusted_by(&ItemId::blob()).as_deref(), Some(DR));
    assert_eq!(
        items.trusted_by(&ItemId::backup()).as_deref(),
        Some("cdhash aaaa")
    );
    assert_eq!(items.raw(&ItemId::blob()).unwrap(), blob_text);
    assert_eq!(items.raw(&ItemId::backup()).unwrap(), backup_text);

    // `tctl upgrade`: a new build, the same designated requirement.
    items.act_as(signed());
    assert!(!prompts(&items, &ItemId::blob()), "unlock would prompt");
    let value = store.get(&value_item(&vault(), &key())).unwrap().unwrap();
    assert_eq!(value.as_str(), VALUE);
}

/// Why: #12479 — a re-pin by an ad-hoc binary only pins the items to
/// another cdhash, so it must rewrite nothing and say why.
/// Test: itself.
#[test]
fn repin_by_an_ad_hoc_binary_rewrites_nothing_and_says_why() {
    let (items, store) = migrated_by_ad_hoc("aaaa");
    items.act_as(FakeCaller::AdHoc("bbbb".to_owned()));
    items.calls.lock().unwrap().clear();

    let report = migrate(&store, &legacy(), false).unwrap();
    assert!(report.already);
    assert_eq!(report.repinned, 0);
    assert_eq!(report.repin_skipped, Some(AD_HOC_REASON));
    let calls = items.calls.lock().unwrap().clone();
    assert!(
        calls.iter().all(|(op, _)| *op == "read"),
        "an ad-hoc migrate wrote or deleted: {calls:?}"
    );
    assert_eq!(
        items.trusted_by(&ItemId::blob()).as_deref(),
        Some("cdhash aaaa")
    );
}

/// Why: #12479, Architect requirement — a re-pin deletes before it adds, so
/// a failed add must not leave the item missing. The add of the blob fails
/// once: the blob comes back with its value and the failure is returned,
/// not reported as success. A re-run then finishes; the backup is never
/// touched.
/// Test: itself.
#[test]
fn repin_add_failure_restores_the_value_and_reports_it() {
    let (items, store) = migrated_by_ad_hoc("aaaa");
    let blob_text = items.raw(&ItemId::blob()).unwrap();
    items.act_as(signed());
    items.fail_write_once.lock().unwrap().insert(ItemId::blob());

    let err = migrate(&store, &legacy(), false).unwrap_err().to_string();
    assert!(err.contains("restored unchanged"), "{err}");
    assert!(err.contains("injected write failure"), "{err}");
    assert!(!err.contains(VALUE), "{err}");
    assert_eq!(items.raw(&ItemId::blob()).unwrap(), blob_text);
    let value = store.get(&value_item(&vault(), &key())).unwrap().unwrap();
    assert_eq!(value.as_str(), VALUE);
    assert_eq!(
        items.trusted_by(&ItemId::backup()).as_deref(),
        Some("cdhash aaaa")
    );

    let rerun = migrate(&store, &legacy(), false).unwrap();
    assert_eq!(rerun.repinned, 1);
    assert_eq!(items.trusted_by(&ItemId::blob()).as_deref(), Some(DR));
    assert_eq!(items.raw(&ItemId::blob()).unwrap(), blob_text);
}

/// Why: #12479 — when the restore fails too, the error must say the item is
/// missing rather than claim it was restored.
/// Test: itself.
#[test]
fn repin_restore_failure_says_the_item_is_missing() {
    let items = MemItems::default();
    let id = ItemId::blob();
    items.put_raw(&id, "text");
    items.fail_write.lock().unwrap().insert(id.clone());

    let err = replace(&items, &id, Some("text"), "text")
        .unwrap_err()
        .to_string();
    assert!(err.contains("it is missing"), "{err}");
    assert!(!err.contains("restored unchanged"), "{err}");
    // #12479: the recovery the text names is one that works for the blob.
    assert!(err.contains("--rollback"), "{err}");
}

/// Why: #12479 — a re-pin deletes before it adds, and a failed restore
/// would lose a backup, the last copy after `finish`. `replace` must refuse
/// a backup with its text and ACL unchanged. The pre-fix `replace` deleted
/// and re-added it, pinning it to the caller.
/// Test: itself.
#[test]
fn repin_refuses_a_backup_and_leaves_it_unchanged() {
    let items = MemItems::default();
    let backup = ItemId::backup();
    items.put_raw(&backup, "text");
    items.act_as(signed());
    let err = replace(&items, &backup, Some("text"), "text")
        .unwrap_err()
        .to_string();
    assert!(err.contains("never re-pinned"), "{err}");
    assert_eq!(items.raw(&backup).as_deref(), Some("text"));
    assert_eq!(items.trusted_by(&backup).as_deref(), Some("cdhash 0000"));
}

/// Backup slot 1, spelled out so the test does not lean on the code under
/// test.
fn backup_slot_1() -> ItemId {
    ItemId::new(BACKUP_SERVICE, "v1.1")
}

/// Why: #12479 — a backup left by an earlier migrate and rollback still
/// trusts the old cdhash. A fresh migrate by the signed binary must leave
/// it byte-for-byte with its ACL, and add the new backup in the next slot,
/// pinned to the designated requirement. The pre-fix migrate deleted and
/// re-added the old backup with the new text.
/// Test: itself.
#[test]
fn fresh_migrate_by_a_signed_binary_keeps_a_stale_backup_and_adds_one() {
    let items = Arc::new(MemItems::default());
    items.act_as(FakeCaller::AdHoc("aaaa".to_owned()));
    items.put_raw(&value_item(&vault(), &key()), VALUE);
    items.put_raw(&ItemId::backup(), "stale");
    let store = BlobStore::new(Arc::clone(&items) as Arc<dyn ItemStore>);

    items.act_as(signed());
    let report = migrate(&store, &legacy(), false).unwrap();
    assert!(!report.already);
    assert_eq!(report.repinned, 2);
    assert_eq!(items.raw(&ItemId::backup()).as_deref(), Some("stale"));
    assert_eq!(
        items.trusted_by(&ItemId::backup()).as_deref(),
        Some("cdhash aaaa")
    );
    assert_eq!(items.trusted_by(&backup_slot_1()).as_deref(), Some(DR));
    assert_eq!(items.trusted_by(&ItemId::blob()).as_deref(), Some(DR));
    let new = items.raw(&backup_slot_1()).expect("no new backup slot");
    let new = Blob::decode(&backup_slot_1(), &new).unwrap();
    assert_eq!(new.get(&value_item(&vault(), &key())), Some(VALUE));
}

/// Block until a re-pin has deleted the blob and not yet added it back.
fn wait_for_blob_gone(items: &MemItems) {
    let start = Instant::now();
    while items.raw(&ItemId::blob()).is_some() {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "no re-pin window"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Why: #12479 HIGH 1 — `get` took no lock, so between a re-pin's delete
/// and its add it saw no blob and served the per-item item, which still
/// holds the value from before a later rotation (#11786). The add is slowed
/// (`write_delay`) and `get` runs inside the window: it must return the
/// blob's value. The pre-fix `get` returned the stale per-item value.
/// Test: itself.
#[test]
fn get_during_a_repin_window_returns_the_blob_value() {
    let (items, store) = migrated_by_ad_hoc("aaaa");
    let id = value_item(&vault(), &key());
    store.put(&id, Some(ROTATED)).unwrap();
    assert_eq!(items.raw(&id).as_deref(), Some(VALUE), "per-item is stale");
    items.act_as(signed());
    *items.write_delay.lock().unwrap() = Some(Duration::from_millis(400));

    std::thread::scope(|s| {
        let repin = s.spawn(|| migrate(&store, &legacy(), false));
        wait_for_blob_gone(&items);
        let read = store.get(&id).unwrap();
        assert_eq!(read.as_deref().map(String::as_str), Some(ROTATED));
        assert_eq!(repin.join().unwrap().unwrap().repinned, 1);
    });
}

/// The state a re-pin cut short after `finish` leaves: per-item items gone,
/// blob gone, backup present. Returns the backup text.
fn lost_blob() -> (Arc<MemItems>, BlobStore, String) {
    let (items, store) = migrated_by_ad_hoc("aaaa");
    finish(&store, &legacy(), false).unwrap();
    items.delete(&ItemId::blob()).unwrap();
    let backup = items.raw(&ItemId::backup()).unwrap();
    (items, store, backup)
}

/// Why: #12479 HIGH 2 — with the blob lost, a re-run of migrate built an
/// empty blob from the deleted per-item items and replaced the backup with
/// it, deleting the last copy of every secret. Migrate (dry run or not)
/// must refuse, name the recovery, and leave the backup byte-for-byte and
/// its ACL unchanged. The pre-fix migrate succeeded and overwrote it.
/// Test: itself.
#[test]
fn migrate_with_a_lost_blob_refuses_and_keeps_the_backup() {
    let (items, store, backup) = lost_blob();
    items.act_as(signed());
    for dry_run in [true, false] {
        let err = migrate(&store, &legacy(), dry_run).unwrap_err().to_string();
        assert!(err.contains("--rollback"), "{err}");
        assert!(err.contains("nothing was changed"), "{err}");
        assert!(!err.contains(VALUE), "{err}");
    }
    assert_eq!(
        items.raw(&ItemId::backup()).as_deref(),
        Some(backup.as_str())
    );
    assert_eq!(
        items.trusted_by(&ItemId::backup()).as_deref(),
        Some("cdhash aaaa")
    );
    assert!(items.raw(&ItemId::blob()).is_none());
}

/// Why: #12479 HIGH 2 — a lost blob must be recoverable from the backup.
/// Rollback writes back the backup's items the Keychain lacks (a dry run
/// writes nothing), then migrate rebuilds the blob holding the backup's
/// values. The pre-fix rollback answered `already` and restored nothing.
/// Test: itself.
#[test]
fn rollback_with_a_lost_blob_restores_from_the_backup() {
    let (items, store, _) = lost_blob();
    let id = value_item(&vault(), &key());

    let dry = rollback(&store, true).unwrap();
    assert_eq!((dry.already, dry.source), (false, Some("backup")));
    assert!(items.raw(&id).is_none(), "a dry run wrote");

    let report = rollback(&store, false).unwrap();
    assert_eq!((report.already, report.source), (false, Some("backup")));
    assert_eq!(report.keys, [format!("{}/{}", vault(), key())]);
    assert_eq!(store.get(&id).unwrap().unwrap().as_str(), VALUE);

    items.act_as(signed());
    migrate(&store, &legacy(), false).unwrap();
    let blob = store.read_blob().unwrap().unwrap();
    assert_eq!(blob.get(&id), Some(VALUE));
    assert!(rollback(&store, true).unwrap().source == Some("blob"));
}

/// Why: #12479 — a lost-blob rollback whose write reads back wrong left the
/// bad item in place: a re-run skipped it as present, migrate saw nothing
/// lacking and overwrote the backup (the last good copy) with the bad
/// value. The mismatched item must be removed, the error must name the
/// count restored, migrate must refuse with the backup byte-for-byte
/// unchanged, and a clean re-run of rollback must restore the item.
/// Test: itself.
#[test]
fn rollback_with_a_garbled_restore_removes_it_and_keeps_the_backup() {
    let (items, store, backup) = lost_blob();
    let id = value_item(&vault(), &key());
    items.garble_write.lock().unwrap().insert(id.clone());

    let err = rollback(&store, false).unwrap_err().to_string();
    assert!(err.contains("after restoring 0 items"), "{err}");
    assert!(!err.contains(VALUE), "{err}");
    assert!(
        items.raw(&id).is_none(),
        "the garbled item was left in place"
    );

    items.act_as(signed());
    let err = migrate(&store, &legacy(), false).unwrap_err().to_string();
    assert!(err.contains("--rollback"), "{err}");
    assert_eq!(
        items.raw(&ItemId::backup()).as_deref(),
        Some(backup.as_str())
    );

    items.garble_write.lock().unwrap().clear();
    let report = rollback(&store, false).unwrap();
    assert_eq!((report.already, report.source), (false, Some("backup")));
    assert_eq!(store.get(&id).unwrap().unwrap().as_str(), VALUE);
}

/// Why: #12479 — the double fault: a lost-blob rollback's restore reads
/// back wrong and its delete fails too. The error must name the item and
/// tell the user to delete it, not claim it was removed; a rollback and a
/// migrate after that must leave the original backup byte-for-byte with
/// its ACL. The pre-fix rollback ignored the delete result and claimed the
/// item was removed, and its migrate replaced the backup.
/// Test: itself.
#[test]
fn double_fault_restore_then_rollback_and_migrate_keep_the_original_backup() {
    let (items, store, backup) = lost_blob();
    let id = value_item(&vault(), &key());
    items.garble_write.lock().unwrap().insert(id.clone());
    *items.delete_budget.lock().unwrap() = Some(0);

    let err = rollback(&store, false).unwrap_err().to_string();
    assert!(err.contains("removing it failed"), "{err}");
    assert!(err.contains("delete this Keychain item"), "{err}");
    assert!(!err.contains("was removed"), "{err}");
    assert!(err.contains("A_KEY"), "the item is not named: {err}");
    assert!(!err.contains(VALUE), "{err}");

    items.garble_write.lock().unwrap().clear();
    rollback(&store, false).unwrap();
    items.act_as(signed());
    migrate(&store, &legacy(), false).unwrap();
    assert_eq!(
        items.raw(&ItemId::backup()).as_deref(),
        Some(backup.as_str())
    );
    assert_eq!(
        items.trusted_by(&ItemId::backup()).as_deref(),
        Some("cdhash aaaa")
    );
    assert!(items.raw(&backup_slot_1()).is_some(), "no new backup slot");
}

/// Why: a dry run must not re-pin an already-migrated blob; only real runs do.
/// Test: itself.
// #12725: kills the `!dry_run` guard mutant in `migrate_with`.
#[test]
fn dry_run_migrate_of_a_migrated_blob_by_a_signed_binary_rewrites_nothing() {
    let (items, store) = migrated_by_ad_hoc("aaaa");
    items.act_as(signed());
    items.calls.lock().unwrap().clear();

    let report = migrate(&store, &legacy(), true).unwrap();
    assert!(report.already);
    assert_eq!(report.repinned, 0, "a dry run re-pinned");
    assert_eq!(report.repin_skipped, None);
    let calls = items.calls.lock().unwrap().clone();
    assert!(
        calls.iter().all(|(op, _)| *op == "read"),
        "a dry-run migrate wrote or deleted: {calls:?}"
    );
    assert_eq!(
        items.trusted_by(&ItemId::blob()).as_deref(),
        Some("cdhash aaaa")
    );
}

/// Why: a fresh migrate must report why an ad-hoc build pinned nothing.
/// Test: itself.
// #12725: kills the mutant that drops `repin_skipped` from the fresh report.
#[test]
fn fresh_migrate_reports_the_ad_hoc_skip_and_the_signed_repin_count() {
    for (caller, skipped, repinned) in [
        (FakeCaller::AdHoc("aaaa".to_owned()), Some(AD_HOC_REASON), 0),
        (signed(), None, 2),
    ] {
        let items = Arc::new(MemItems::default());
        items.act_as(caller);
        items.put_raw(&value_item(&vault(), &key()), VALUE);
        let store = BlobStore::new(Arc::clone(&items) as Arc<dyn ItemStore>);

        let report = migrate(&store, &legacy(), false).unwrap();
        assert!(!report.already);
        assert_eq!(report.repin_skipped, skipped);
        assert_eq!(report.repinned, repinned);
    }
}
