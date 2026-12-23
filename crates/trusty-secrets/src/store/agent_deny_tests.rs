//! Tests for the agent deny and its vault migration (#10386).
//!
//! Every test runs against [`MemoryBackend`] and a temp-dir index. A
//! "pre-#10386 vault" is seeded through the index and the backend directly,
//! so no migration has run on it yet.
//!
//! Test: itself.

use std::sync::Arc;

use tempfile::TempDir;

use super::*;
use crate::store::{MemoryBackend, SecretStore};

fn vault() -> VaultName {
    VaultName::new("trusty/acme/web").unwrap()
}

fn key(name: &str) -> SecretKey {
    SecretKey::new(name).unwrap()
}

/// A pre-#10386 vault: `OFF_KEY` unflagged, `ON_KEY` with the legacy flag.
fn legacy_vault() -> (TempDir, Arc<MemoryBackend>, NamesIndex) {
    let tmp = TempDir::new().unwrap();
    let index = NamesIndex::at(tmp.path().join("index"));
    let backend = Arc::new(MemoryBackend::new());
    for name in ["OFF_KEY", "ON_KEY"] {
        index.upsert(&vault(), &key(name), 10, 1).unwrap();
    }
    backend
        .set_control_item(
            ControlItem::LegacyAgentsFlag,
            &vault(),
            Some(&key("ON_KEY")),
            true,
        )
        .unwrap();
    (tmp, backend, index)
}

fn item(backend: &MemoryBackend, item: ControlItem, name: Option<&str>) -> bool {
    let key = name.map(key);
    backend.control_item(item, &vault(), key.as_ref()).unwrap()
}

/// Why: Bob D6a (2026-10-28) — the `.env.local` model: an in-scope key is
/// usable by agents. Red when the default switch is flipped back.
/// Test: itself.
#[test]
fn default_migration_is_open_all() {
    assert_eq!(DEFAULT_AGENT_DENY_MIGRATION, AgentDenyMigration::OpenAll);
    let tmp = TempDir::new().unwrap();
    let store = SecretStore::new(
        Arc::new(MemoryBackend::new()),
        NamesIndex::at(tmp.path().join("index")),
    );
    assert!(store.agents_may_use(&vault(), &key("ANY")).unwrap());
}

/// Why: Q1 open-all — no deny is written from an old OFF flag, and the
/// legacy items go. Red when open-all writes a deny or leaves a legacy flag.
/// Test: itself.
#[test]
fn migration_open_all_writes_no_deny_and_clears_legacy() {
    let (_tmp, backend, index) = legacy_vault();
    migrate_vault(
        backend.as_ref(),
        &index,
        &vault(),
        AgentDenyMigration::OpenAll,
        None,
    )
    .unwrap();
    for name in ["OFF_KEY", "ON_KEY"] {
        assert!(
            !item(&backend, ControlItem::AgentDeny, Some(name)),
            "{name} denied"
        );
        assert!(!item(&backend, ControlItem::LegacyAgentsFlag, Some(name)));
    }
    assert!(item(&backend, ControlItem::DenyMigrated, None));
}

/// Why: Q1 keep-closed, the alternate mode — existing keys keep their
/// pre-#10386 behaviour. Red when an old OFF key stays open or an old ON key
/// is denied.
/// Test: itself.
#[test]
fn migration_keep_closed_denies_unflagged_and_opens_flagged() {
    let (_tmp, backend, index) = legacy_vault();
    migrate_vault(
        backend.as_ref(),
        &index,
        &vault(),
        AgentDenyMigration::KeepClosed,
        None,
    )
    .unwrap();
    assert!(item(&backend, ControlItem::AgentDeny, Some("OFF_KEY")));
    assert!(!item(&backend, ControlItem::AgentDeny, Some("ON_KEY")));
    assert!(!item(
        &backend,
        ControlItem::LegacyAgentsFlag,
        Some("ON_KEY")
    ));
    assert!(item(&backend, ControlItem::DenyMigrated, None));
    // Through the store: the same verdicts the agent gates read.
    let store = SecretStore::new(backend.clone(), index)
        .with_agent_deny_migration(AgentDenyMigration::KeepClosed);
    assert!(!store.agents_may_use(&vault(), &key("OFF_KEY")).unwrap());
    assert!(store.agents_may_use(&vault(), &key("ON_KEY")).unwrap());
}

/// Why: the migration is recorded per vault and runs once. A rerun must not
/// re-deny a key an operator opened since. Red when the marker is ignored.
/// Test: itself.
#[test]
fn migration_rerun_is_a_no_op() {
    let (_tmp, backend, index) = legacy_vault();
    migrate_vault(
        backend.as_ref(),
        &index,
        &vault(),
        AgentDenyMigration::KeepClosed,
        None,
    )
    .unwrap();
    // The operator opens OFF_KEY after the migration.
    backend
        .set_control_item(
            ControlItem::AgentDeny,
            &vault(),
            Some(&key("OFF_KEY")),
            false,
        )
        .unwrap();
    migrate_vault(
        backend.as_ref(),
        &index,
        &vault(),
        AgentDenyMigration::KeepClosed,
        None,
    )
    .unwrap();
    assert!(!item(&backend, ControlItem::AgentDeny, Some("OFF_KEY")));
    assert!(!item(&backend, ControlItem::AgentDeny, Some("ON_KEY")));
}

/// Why: Fail-Open Check — a marker that cannot be read must not let a
/// lookup through as "not denied". Red when the error is swallowed.
/// Test: itself.
#[test]
fn migration_unreadable_marker_refuses() {
    let (_tmp, backend, index) = legacy_vault();
    backend.fail_controls(true);
    let err = migrate_vault(
        backend.as_ref(),
        &index,
        &vault(),
        AgentDenyMigration::OpenAll,
        None,
    );
    assert!(matches!(err, Err(SecretsError::Backend { .. })), "{err:?}");
    let denied = agent_denied(
        backend.as_ref(),
        &index,
        &vault(),
        &key("ON_KEY"),
        AgentDenyMigration::OpenAll,
        None,
    );
    assert!(
        denied.is_err(),
        "an unreadable marker is never 'not denied'"
    );
}

/// Why: Fail-Open Check — a deny lookup that fails is an error, never "may
/// use". Red when `agents_may_use` maps an error to `true`.
/// Test: itself.
#[test]
fn agent_denied_fails_closed_when_the_lookup_fails() {
    let (_tmp, backend, index) = legacy_vault();
    let store = SecretStore::new(backend.clone(), index);
    assert!(store.agents_may_use(&vault(), &key("OFF_KEY")).unwrap());
    backend.fail_controls(true);
    assert!(store.agents_may_use(&vault(), &key("OFF_KEY")).is_err());
}

/// Why: a backend that cannot store a deny (1Password, Keeper) follows the
/// mode: open under open-all, denied under keep-closed, and a deny written
/// to it is refused rather than dropped. Red when either mode reads the
/// other's default, or a deny is accepted and lost.
/// Test: itself.
#[test]
fn agent_denied_without_controls_follows_the_mode() {
    let tmp = TempDir::new().unwrap();
    let index = NamesIndex::at(tmp.path().join("index"));
    index.upsert(&vault(), &key("K"), 10, 1).unwrap();
    let backend = MemoryBackend::without_agent_controls();
    for (mode, denied) in [
        (AgentDenyMigration::OpenAll, false),
        (AgentDenyMigration::KeepClosed, true),
    ] {
        assert_eq!(
            agent_denied(&backend, &index, &vault(), &key("K"), mode, None).unwrap(),
            denied,
            "{mode:?}"
        );
    }
    let store = SecretStore::new(Arc::new(backend), index);
    let deny = store.set_agents_may_use(&vault(), &key("K"), false);
    assert!(
        matches!(deny, Err(SecretsError::Unsupported { .. })),
        "{deny:?}"
    );
}

/// Why: Architect acceptance criterion, code-critic finding 3 — the
/// keep-closed migration's denies each get a write-ahead record, and a record
/// that cannot be written stops the migration before that deny is written.
/// Red when the migration writes a deny without the hook.
/// Test: itself.
#[test]
fn migration_keep_closed_records_each_deny_before_writing_it() {
    for refuse in [false, true] {
        let (_tmp, backend, index) = legacy_vault();
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        let hook: DenyAudit = Arc::new(move |_v: &VaultName, key: &SecretKey, denied: bool| {
            log.lock().unwrap().push((key.to_string(), denied));
            if refuse {
                Err(SecretsError::AuditUnavailable)
            } else {
                Ok(())
            }
        });
        let result = migrate_vault(
            backend.as_ref(),
            &index,
            &vault(),
            AgentDenyMigration::KeepClosed,
            Some(&hook),
        );
        assert_eq!(*seen.lock().unwrap(), [("OFF_KEY".to_string(), true)]);
        assert_eq!(
            item(&backend, ControlItem::AgentDeny, Some("OFF_KEY")),
            !refuse
        );
        assert_eq!(item(&backend, ControlItem::DenyMigrated, None), !refuse);
        assert_eq!(result.is_err(), refuse, "refuse={refuse}");
    }
}

/// A [`MemoryBackend`] whose push-only-mark lookups fail; every other call
/// goes through.
#[derive(Debug)]
struct UnreadableMark(MemoryBackend);

impl SecretBackend for UnreadableMark {
    fn id(&self) -> crate::api::BackendId {
        self.0.id()
    }
    fn capabilities(&self) -> crate::store::Capabilities {
        self.0.capabilities()
    }
    fn get(
        &self,
        vault: &VaultName,
        key: &SecretKey,
    ) -> Result<Option<crate::api::SecretValue>, SecretsError> {
        self.0.get(vault, key)
    }
    fn set(
        &self,
        vault: &VaultName,
        key: &SecretKey,
        value: &crate::api::SecretValue,
    ) -> Result<(), SecretsError> {
        self.0.set(vault, key, value)
    }
    fn delete(&self, vault: &VaultName, key: &SecretKey) -> Result<bool, SecretsError> {
        self.0.delete(vault, key)
    }
    fn holds_agent_controls(&self) -> bool {
        true
    }
    fn control_item(
        &self,
        item: ControlItem,
        vault: &VaultName,
        key: Option<&SecretKey>,
    ) -> Result<bool, SecretsError> {
        if item == ControlItem::PushOnly {
            self.0.fail_controls(true);
        }
        let read = self.0.control_item(item, vault, key);
        self.0.fail_controls(false);
        read
    }
    fn set_control_item(
        &self,
        item: ControlItem,
        vault: &VaultName,
        key: Option<&SecretKey>,
        present: bool,
    ) -> Result<(), SecretsError> {
        self.0.set_control_item(item, vault, key, present)
    }
}

/// Why: #10999 — an agent may push a push-only key but not a denied one,
/// and a push-only mark that cannot be read refuses the push even when the
/// deny reads clean (Fail-Open Check). Red when the deny lookup reads the
/// mark as a deny, when the mark wins over a deny, or when a failed mark
/// lookup is mapped to "admitted".
/// Test: itself.
#[test]
fn agent_push_denied_admits_the_mark_refuses_a_deny_and_fails_closed() {
    let (_tmp, backend, index) = legacy_vault();
    let push = |backend: &dyn SecretBackend, name: &str| {
        let mode = AgentDenyMigration::OpenAll;
        agent_push_denied(backend, &index, &vault(), &key(name), mode, None)
    };
    let set = |item: ControlItem, name: &str| {
        let set = backend.set_control_item(item, &vault(), Some(&key(name)), true);
        set.unwrap();
    };
    let migrated = backend.set_control_item(ControlItem::DenyMigrated, &vault(), None, true);
    migrated.unwrap();
    set(ControlItem::PushOnly, "OFF_KEY");
    set(ControlItem::PushOnly, "ON_KEY");
    set(ControlItem::AgentDeny, "ON_KEY");
    assert!(matches!(push(backend.as_ref(), "OFF_KEY"), Ok(false)));
    assert!(matches!(push(backend.as_ref(), "ON_KEY"), Ok(true)));

    let wrapped = UnreadableMark(MemoryBackend::new());
    let open = key("OPEN_KEY");
    wrapped
        .0
        .set_control_item(ControlItem::DenyMigrated, &vault(), None, true)
        .unwrap();
    assert!(matches!(
        wrapped.control_item(ControlItem::AgentDeny, &vault(), Some(&open)),
        Ok(false)
    ));
    let refused = push(&wrapped, "OPEN_KEY");
    assert!(
        refused.is_err(),
        "an unreadable mark is never 'admitted': {refused:?}"
    );
}

/// Why: #12577 skips the read migration only for a vault that indexes no
/// key. Red when a read of a non-empty, unmigrated vault stops migrating,
/// which would leave `KeepClosed` unable to deny an unflagged legacy key.
/// What: three fresh legacy vaults under `KeepClosed`, no explicit
/// `migrate_vault`; one read path each (`agents_may_use`, `list`,
/// `agents_may_push`) must deny `OFF_KEY`, keep `ON_KEY` open, and leave the
/// marker set.
/// Test: itself.
#[test]
fn a_read_of_a_non_empty_legacy_vault_migrates_it() {
    // #12577: each read path gets its own vault; the first read migrates.
    for path in ["agents_may_use", "list", "agents_may_push"] {
        let (_tmp, backend, index) = legacy_vault();
        let store = SecretStore::new(backend.clone(), index)
            .with_agent_deny_migration(AgentDenyMigration::KeepClosed);
        assert!(!item(&backend, ControlItem::DenyMigrated, None));
        match path {
            "agents_may_use" => {
                assert!(!store.agents_may_use(&vault(), &key("OFF_KEY")).unwrap());
            }
            "list" => {
                let keys = store.list(&vault()).unwrap();
                let off = keys.iter().find(|k| k.name == key("OFF_KEY")).unwrap();
                let on = keys.iter().find(|k| k.name == key("ON_KEY")).unwrap();
                assert!(!off.agents_may_use, "list shows OFF_KEY usable");
                assert!(on.agents_may_use, "list shows ON_KEY denied");
            }
            _ => {
                assert!(!store.agents_may_push(&vault(), &key("OFF_KEY")).unwrap());
                assert!(store.agents_may_push(&vault(), &key("ON_KEY")).unwrap());
            }
        }
        assert!(
            item(&backend, ControlItem::DenyMigrated, None),
            "{path}: no marker after the read"
        );
        assert!(item(&backend, ControlItem::AgentDeny, Some("OFF_KEY")));
        assert!(!item(&backend, ControlItem::AgentDeny, Some("ON_KEY")));
    }
}
