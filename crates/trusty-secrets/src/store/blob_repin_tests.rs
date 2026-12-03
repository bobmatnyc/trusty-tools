//! Tests for re-pinning the migration's own Keychain items (#12479). Every
//! store is the in-memory fake, whose ACL model stands in for macOS: a
//! create trusts the caller's requirement, an update keeps the old one.
//! None touches a real Keychain.
//!
//! Test: itself.

use std::sync::Arc;

use super::*;
use crate::api::{SecretKey, VaultName};
use crate::store::blob_keychain::value_item;
use crate::store::blob_migrate::{legacy_items, migrate};
use crate::store::caller_signing::AD_HOC_REASON;
use crate::store::mem_items::{FakeCaller, MemItems};
use crate::store::vault_blob::BlobStore;

const VALUE: &str = "sk-fake-repin-a1";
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
/// the signed binary must leave the blob and the backup trusting the
/// designated requirement, values unchanged, so an upgraded build with the
/// same requirement reads with no prompt. The pre-fix migrate changed
/// nothing with a blob present, so the blob still trusted the cdhash.
/// Test: itself.
#[test]
fn repin_by_a_signed_binary_pins_the_blob_to_the_designated_requirement() {
    let (items, store) = migrated_by_ad_hoc("aaaa");
    let blob_text = items.raw(&ItemId::blob()).unwrap();
    let backup_text = items.raw(&ItemId::backup()).unwrap();

    items.act_as(signed());
    let report = migrate(&store, &legacy(), false).unwrap();
    assert!(report.already);
    assert_eq!(report.repinned, 2);
    assert_eq!(report.repin_skipped, None);
    for id in [ItemId::blob(), ItemId::backup()] {
        let trusted = items.trusted_by(&id).unwrap();
        assert_eq!(trusted, DR, "{id:?}");
        assert!(!trusted.starts_with("cdhash"), "{id:?}");
    }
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
/// not reported as success. A re-run then finishes, keeping the backup
/// already re-pinned.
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
    assert_eq!(items.trusted_by(&ItemId::backup()).as_deref(), Some(DR));

    let rerun = migrate(&store, &legacy(), false).unwrap();
    assert_eq!(rerun.repinned, 2);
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
}

/// Why: #12479 — a backup left by an earlier migrate and rollback still
/// trusts the old cdhash; a fresh migrate by the signed binary writes it by
/// delete + add, so both owned items trust the designated requirement. The
/// pre-fix write updated it in place and kept the cdhash.
/// Test: itself.
#[test]
fn fresh_migrate_by_a_signed_binary_re_adds_a_stale_backup() {
    let items = Arc::new(MemItems::default());
    items.act_as(FakeCaller::AdHoc("aaaa".to_owned()));
    items.put_raw(&value_item(&vault(), &key()), VALUE);
    items.put_raw(&ItemId::backup(), "stale");
    let store = BlobStore::new(Arc::clone(&items) as Arc<dyn ItemStore>);

    items.act_as(signed());
    let report = migrate(&store, &legacy(), false).unwrap();
    assert!(!report.already);
    assert_eq!(report.repinned, 2);
    assert_eq!(items.trusted_by(&ItemId::backup()).as_deref(), Some(DR));
    assert_eq!(items.trusted_by(&ItemId::blob()).as_deref(), Some(DR));
    assert_ne!(items.raw(&ItemId::backup()).as_deref(), Some("stale"));
}
