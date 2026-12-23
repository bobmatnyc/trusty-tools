//! The one test that touches the real OS keychain.
//!
//! Why: every other test runs against a double; this proves the Keychain
//! backend and the index compose against the real login Keychain. Ignored by
//! default because it writes to the user's Keychain. Run it explicitly:
//! `cargo test -p trusty-secrets --test keychain_roundtrip -- --ignored`.
//! What: store → list → read → remove in a throwaway vault unique to this
//! run (owner `trusty-secrets-test-<pid>-<nanos>`), with a temp-dir index.
//! A drop guard deletes every Keychain item the run can create — the value,
//! its control items and the vault's deny-migration marker — even when an
//! assertion fails. #12577: the run then asserts its marker is gone.
//! Test: itself.

use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use trusty_secrets::store::{
    ControlItem, KeychainBackend, NamesIndex, ScopeSet, SecretBackend, SecretStore,
};
use trusty_secrets::{SecretKey, SecretRef, SecretValue, VaultName};

/// The owner prefix of every vault this test creates; nothing else is touched.
const TEST_OWNER_PREFIX: &str = "trusty-secrets-test-";

/// Deletes the run's Keychain items on drop, so a failed assertion leaves
/// nothing.
struct Cleanup {
    vault: VaultName,
    key: SecretKey,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        let keychain = KeychainBackend::new();
        let _ = keychain.delete(&self.vault, &self.key);
        for item in [
            ControlItem::AgentDeny,
            ControlItem::LegacyAgentsFlag,
            ControlItem::PushOnly,
        ] {
            let _ = keychain.set_control_item(item, &self.vault, Some(&self.key), false);
        }
        // #12577: the marker `set` writes when it migrates the vault.
        let _ = keychain.set_control_item(ControlItem::DenyMigrated, &self.vault, None, false);
    }
}

/// Whether the real Keychain holds `vault`'s deny-migration marker.
fn marker_present(vault: &VaultName) -> bool {
    KeychainBackend::new()
        .control_item(ControlItem::DenyMigrated, vault, None)
        .expect("marker lookup")
}

/// Store, list, read and remove one key; the last key's removal must take
/// the vault's marker with it (#12577).
fn roundtrip(vault: &VaultName, key: &SecretKey) {
    let tmp = tempfile::TempDir::new().expect("temp dir");
    let store = SecretStore::new(
        Arc::new(KeychainBackend::new()),
        NamesIndex::at(tmp.path().join("index")),
    );
    let value = SecretValue::new("roundtrip-value-not-a-secret");

    store.set(vault, key, &value).expect("store");
    assert!(marker_present(vault), "set migrates the vault");
    let names: Vec<String> = store
        .list(vault)
        .expect("list")
        .into_iter()
        .map(|m| m.name.to_string())
        .collect();
    assert_eq!(names, [key.to_string()]);

    let scopes = ScopeSet::new(vault.clone(), None);
    let reference = SecretRef::parse(&format!("secret://{key}")).expect("reference");
    assert_eq!(
        store.read(&reference, &scopes).expect("read").expose(),
        value.expose()
    );

    assert!(store.delete(vault, key).expect("remove").removed);
    assert!(
        !marker_present(vault),
        "removing the last key removes the marker"
    );
    assert!(store.list(vault).expect("list").is_empty());
    assert!(
        !marker_present(vault),
        "listing the emptied vault does not write the marker back"
    );
    assert!(
        KeychainBackend::new()
            .get(vault, key)
            .expect("get after remove")
            .is_none()
    );
}

/// Why: see the module docs.
/// Test: itself.
#[test]
#[ignore = "touches the real OS keychain; run explicitly with --ignored"]
fn keychain_real_roundtrip_store_list_remove() {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .expect("clock after 1970");
    let owner = format!("{TEST_OWNER_PREFIX}{}-{nanos}", std::process::id());
    let vault = VaultName::new(&format!("trusty/{owner}/roundtrip")).expect("valid vault");
    let key = SecretKey::new("TRUSTY_SECRETS_ROUNDTRIP").expect("valid key");
    assert!(vault.as_str().starts_with("trusty/trusty-secrets-test-"));

    let outcome = {
        let _cleanup = Cleanup {
            vault: vault.clone(),
            key: key.clone(),
        };
        catch_unwind(AssertUnwindSafe(|| roundtrip(&vault, &key)))
    };
    // #12577: checked after the guard ran, whether or not the body passed.
    assert!(
        !marker_present(&vault),
        "a `{TEST_OWNER_PREFIX}*` marker remains after the run"
    );
    if let Err(panic) = outcome {
        resume_unwind(panic);
    }
}
