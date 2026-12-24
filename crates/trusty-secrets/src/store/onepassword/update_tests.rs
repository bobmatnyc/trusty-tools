//! The field-preserving 1Password update (#14103, design §2.6 "B2"),
//! against the fake `op` shim. No test runs the real `op` or holds a real
//! secret.
//!
//! Test: itself.

use serde_json::Value;
use tempfile::TempDir;

use super::shim::OpShim;
use crate::api::{SecretKey, SecretValue, SecretsError, VaultName};
use crate::store::SecretBackend;

const NEW: &str = "sk-op-canary-14103-NEW-0123456789abcdef";
const OLD: &str = "old-canary-14103-fedcba";

/// An item as `op item get --format json` prints it, with an extra field
/// in a section, notes, a URL and tags beside the password.
const FULL: &str = r#"{"id":"item1","title":"API_KEY","version":3,"vault":{"id":"vault7519","name":"trusty/acme/web"},"category":"PASSWORD","last_edited_by":"fake-user-14103","created_at":"2026-01-01T00:00:00Z","updated_at":"2026-02-02T00:00:00Z","additional_information":"ainfo","sections":[{"id":"sec1","label":"Extra Section"}],"tags":["prod","team/web"],"urls":[{"label":"website","primary":true,"href":"https://example.invalid/login"}],"fields":[{"id":"password","type":"CONCEALED","purpose":"PASSWORD","label":"password","value":"old-canary-14103-fedcba","reference":"op://vault7519/item1/password","entropy":71.5},{"id":"notesPlain","type":"STRING","purpose":"NOTES","label":"notesPlain","value":"keep these notes, ünïcode too","reference":"op://vault7519/item1/notesPlain"},{"id":"extra1","section":{"id":"sec1","label":"Extra Section"},"type":"STRING","label":"extra field","value":"extra-value-14103","reference":"op://vault7519/item1/sec1/extra1"}]}"#;

fn vault() -> VaultName {
    VaultName::new("trusty/acme/web").unwrap()
}

fn key() -> SecretKey {
    SecretKey::new("API_KEY").unwrap()
}

/// Why: AC2 — an update replaces only the password value: every other
/// field, section, URL, note and tag reaches `op item edit` unchanged, the
/// value never reaches argv, and the template file is removed.
/// Test: itself.
#[test]
fn onepassword_update_preserves_every_other_field_byte_for_byte() {
    let shim = OpShim::new();
    let tmp = TempDir::new().unwrap();
    let backend = shim.backend(&tmp.path().join("tmp"));
    shim.seed("item1", "API_KEY", OLD, "PASSWORD");
    shim.seed_full("item1", FULL);

    backend
        .set(&vault(), &key(), &SecretValue::new(NEW))
        .unwrap();

    let calls = shim.calls();
    let lines: Vec<&str> = calls.lines().collect();
    assert_eq!(lines.len(), 3, "{calls}");
    assert_eq!(lines[0], "item list --vault trusty/acme/web --format json");
    assert_eq!(
        lines[1],
        "item get item1 --vault trusty/acme/web --format json"
    );
    assert!(
        lines[2].starts_with("item edit item1 --vault trusty/acme/web --template /"),
        "{calls}"
    );
    for value in [NEW, OLD] {
        assert!(!calls.contains(value), "a value reached argv: {calls}");
        assert!(!shim.env_log().contains(value), "a value reached the env");
    }

    let before: Value = serde_json::from_str(FULL).unwrap();
    let sent: Value = serde_json::from_str(&shim.full("item1")).unwrap();
    let (before, sent) = (before.as_object().unwrap(), sent.as_object().unwrap());
    assert_eq!(
        before.len(),
        sent.len(),
        "a top-level key was added or dropped"
    );
    for (name, was) in before {
        if name != "fields" {
            assert_eq!(sent.get(name), Some(was), "`{name}` changed");
        }
    }
    let (was, now) = (
        before["fields"].as_array().unwrap(),
        sent["fields"].as_array().unwrap(),
    );
    assert_eq!(was.len(), now.len());
    for (was, now) in was.iter().zip(now) {
        if was["id"] == "password" {
            let (was, now) = (was.as_object().unwrap(), now.as_object().unwrap());
            assert_eq!(now["value"], NEW);
            assert_eq!(was.len(), now.len());
            for (name, old) in was.iter().filter(|(name, _)| name.as_str() != "value") {
                assert_eq!(now.get(name), Some(old), "password `{name}` changed");
            }
        } else {
            let (was, now) = (was.to_string(), now.to_string());
            assert_eq!(was, now, "a non-password field changed");
        }
    }
    assert!(
        !shim.full("item1").contains(OLD),
        "the old value was sent back"
    );
    assert_eq!(shim.items()[0].2, NEW);
    let left = std::fs::read_dir(tmp.path().join("tmp")).map_or(0, |d| d.count());
    assert_eq!(left, 0, "the template file was left");
}

/// Why: B2 — an item with no password field, or two, is never edited: the
/// merge refuses with a fixed reason that carries no value.
/// Test: itself.
#[test]
fn onepassword_merged_template_refuses_an_item_without_one_password_field() {
    let none = r#"{"id":"item1","title":"API_KEY","category":"PASSWORD","fields":[{"id":"notesPlain","value":"old-canary-14103-fedcba"}]}"#;
    let two = r#"{"id":"item1","title":"API_KEY","category":"PASSWORD","fields":[{"id":"password","value":"a"},{"id":"password","value":"b"}]}"#;
    for full in [none, two, "not json"] {
        let shim = OpShim::new();
        let tmp = TempDir::new().unwrap();
        let backend = shim.backend(&tmp.path().join("tmp"));
        shim.seed("item1", "API_KEY", OLD, "PASSWORD");
        shim.seed_full("item1", full);
        let err = backend
            .set(&vault(), &key(), &SecretValue::new(NEW))
            .unwrap_err();
        assert!(matches!(err, SecretsError::Backend { .. }), "{err:?}");
        let shown = format!("{err} {err:?}");
        assert!(!shown.contains(NEW) && !shown.contains(OLD), "{shown}");
        assert!(!shim.calls().contains("item edit"), "{}", shim.calls());
        assert_eq!(shim.items()[0].2, OLD);
    }
}
