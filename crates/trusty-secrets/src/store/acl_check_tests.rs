//! Tests for the stored-ACL check (#12479): the comparison and the read-only
//! error arm, through a fake [`AclSource`] with no Keychain.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::{AclCounts, AclEntry, AclOutcome, AclSource, AclVerdict, check, judge};
use crate::store::vault_blob::ItemId;

const BINARY: &str = "/opt/trusty/bin/trusty-secrets";

fn binary() -> Vec<PathBuf> {
    vec![PathBuf::from(BINARY)]
}

fn decrypt(apps: Option<&[&str]>) -> AclEntry {
    AclEntry {
        decrypt: true,
        apps: apps.map(|a| a.iter().map(PathBuf::from).collect()),
    }
}

fn other(apps: Option<&[&str]>) -> AclEntry {
    AclEntry {
        decrypt: false,
        ..decrypt(apps)
    }
}

/// A fake keychain: per-item ACLs or errors, and a log of every call.
#[derive(Default)]
struct Fake {
    list: Option<String>,
    items: BTreeMap<ItemId, Result<Vec<AclEntry>, String>>,
    calls: RefCell<Vec<String>>,
}

impl AclSource for Fake {
    fn items(&self) -> Result<Vec<ItemId>, String> {
        self.calls.borrow_mut().push("items".into());
        match &self.list {
            Some(reason) => Err(reason.clone()),
            None => Ok(self.items.keys().cloned().collect()),
        }
    }
    fn acls(&self, id: &ItemId) -> Result<Vec<AclEntry>, String> {
        self.calls.borrow_mut().push(format!("acls {}", id.service));
        self.items
            .get(id)
            .cloned()
            .unwrap_or_else(|| Err("missing".into()))
    }
}

#[test]
fn judge_names_binary_when_a_decrypt_entry_trusts_its_path() {
    let entries = [other(None), decrypt(Some(&["/usr/bin/security", BINARY]))];
    assert_eq!(judge(&entries, &binary()), AclVerdict::NamesBinary);
}

#[test]
fn judge_names_other_when_only_another_path_is_trusted() {
    // The binary in a non-decrypt entry (e.g. change-ACL) does not count.
    let entries = [
        other(Some(&[BINARY])),
        decrypt(Some(&["/old/build/trusty-secrets"])),
    ];
    assert_eq!(judge(&entries, &binary()), AclVerdict::NamesOther);
}

#[test]
fn judge_no_trusted_apps_when_the_list_is_empty() {
    assert_eq!(
        judge(&[decrypt(Some(&[]))], &binary()),
        AclVerdict::NoTrustedApps
    );
    // No entry authorizes decrypt at all: every read prompts too.
    assert_eq!(
        judge(&[other(Some(&[BINARY]))], &binary()),
        AclVerdict::NoTrustedApps
    );
}

#[test]
fn judge_any_application_when_the_list_is_absent() {
    let entries = [decrypt(Some(&["/elsewhere"])), decrypt(None)];
    assert_eq!(judge(&entries, &binary()), AclVerdict::AnyApplication);
    // An "any application" entry that does not authorize decrypt is not.
    assert_eq!(judge(&[other(None)], &binary()), AclVerdict::NoTrustedApps);
}

#[test]
fn check_counts_each_verdict_and_skips_other_services() {
    let mut fake = Fake::default();
    let mut put = |service: &str, acl: Result<Vec<AclEntry>, String>| {
        fake.items.insert(ItemId::new(service, "v1"), acl);
    };
    put(
        "trusty-secrets.vault-blob",
        Ok(vec![decrypt(Some(&[BINARY]))]),
    );
    put("trusty-secrets.vault-blob-backup", Ok(vec![decrypt(None)]));
    put("trusty/acme/app", Ok(vec![decrypt(Some(&["/old"]))]));
    put("trusty-secrets.agents-deny", Ok(vec![decrypt(Some(&[]))]));
    put("com.apple.other", Ok(vec![decrypt(Some(&["/old"]))]));
    let report = check(&fake, Path::new(BINARY));
    assert_eq!(report.outcome, AclOutcome::Checked);
    assert_eq!(
        report.counts,
        AclCounts {
            matching: 2,
            not_matching: 2,
            could_not_check: 0
        }
    );
    assert_eq!(report.items.len(), 4, "a non-trusty item is not a row");
    assert!(!fake.calls.borrow().iter().any(|c| c.contains("com.apple")));
    let json = serde_json::to_value(&report).expect("the report serializes");
    assert_eq!(json["outcome"], "checked");
    assert_eq!(json["counts"]["not_matching"], 2);
    assert!(json["items"].as_array().is_some_and(|rows| {
        rows.iter()
            .any(|r| r["service"] == "trusty/acme/app" && r["verdict"] == "names_other")
    }));
}

#[test]
fn check_reports_an_item_error_as_could_not_check_and_acts_on_nothing() {
    let mut fake = Fake::default();
    fake.items.insert(
        ItemId::new("trusty-secrets.vault-blob", "v1"),
        Err("SecKeychainItemCopyAccess failed (OSStatus -25293)".into()),
    );
    fake.items.insert(
        ItemId::new("trusty/acme/app", "KEY"),
        Ok(vec![decrypt(Some(&[BINARY]))]),
    );
    let report = check(&fake, Path::new(BINARY));
    assert_eq!(report.outcome, AclOutcome::Checked);
    let blob = report
        .items
        .iter()
        .find(|r| r.service == "trusty-secrets.vault-blob")
        .expect("the failed item still has a row");
    assert!(
        matches!(&blob.verdict, AclVerdict::CouldNotCheck(r) if r.contains("-25293")),
        "an ACL error must be could-not-check, got {:?}",
        blob.verdict
    );
    assert_eq!(
        report.counts,
        AclCounts {
            matching: 1,
            not_matching: 0,
            could_not_check: 1
        },
        "an error is never counted as a match or a mismatch"
    );
    // Read-only: the only calls are the list and one ACL read per item.
    assert_eq!(
        *fake.calls.borrow(),
        [
            "items",
            "acls trusty-secrets.vault-blob",
            "acls trusty/acme/app"
        ]
    );
}

#[test]
fn check_reports_a_list_error_as_could_not_check_overall() {
    let fake = Fake {
        list: Some("the keychain is locked".into()),
        ..Fake::default()
    };
    let report = check(&fake, Path::new(BINARY));
    assert_eq!(
        report.outcome,
        AclOutcome::CouldNotCheck("the keychain is locked".into())
    );
    assert_eq!(report.counts, AclCounts::default());
    assert!(report.items.is_empty());
    assert_eq!(*fake.calls.borrow(), ["items"]);
}

/// A keychain that does not open is CouldNotCheck overall, never an empty clean report.
// #12725: kills the `Unreadable::items` -> `Ok(vec![])` mutant (acl_check.rs:249).
#[cfg(target_os = "macos")]
#[test]
fn check_stored_acls_reports_a_missing_keychain_as_could_not_check() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let keychain = tmp.path().join("absent").join("none.keychain-db");
    let report = super::check_stored_acls(Path::new(BINARY), Some(&keychain));
    let AclOutcome::CouldNotCheck(reason) = &report.outcome else {
        panic!("outcome {:?}, want CouldNotCheck", report.outcome);
    };
    assert!(reason.ends_with("nothing was changed"), "reason: {reason}");
    assert_eq!(report.counts, AclCounts::default());
    assert!(report.items.is_empty());
    assert!(!keychain.exists(), "the check created the keychain");
}
