//! The #14103 server paths: a mirrored `secrets.set`, the machine-only
//! flags, and `secrets.vault_preview` / `secrets.vault_apply` over the
//! factory's 1Password backend.
//!
//! A child of `server_tests`, so it shares that module's fixture: every path
//! is under a `TempDir`, `keychain` is an in-memory double, and
//! `onepassword` is a backend over the fake `op` shim. No test runs the real
//! `op`, reads the Keychain or holds a real secret.
//!
//! Test: itself.

use super::*;
use crate::store::onepassword::OnePasswordBackend;
use crate::store::onepassword::shim::OpShim;

/// Keychain projects, 1Password enabled, every set mirrored.
const MIRRORED: &str =
    "secrets:\n  default_backend: keychain\n  onepassword: {}\n  mirror_onepassword: true\n";

/// 1Password enabled, vault apply allowed.
const APPLY: &str =
    "secrets:\n  default_backend: keychain\n  onepassword: {}\n  vault_apply: true\n";

/// 1Password enabled, nothing else.
const ENABLED: &str = "secrets:\n  default_backend: keychain\n  onepassword: {}\n";

fn machine(fx: &Fixture, yaml: &str) {
    std::fs::write(&fx.settings.machine_config, yaml).unwrap();
}

/// A factory mapping `onepassword` to a backend over `shim`, pinned to an
/// account when `account` is set.
fn over_shim(fx: &Fixture, shim: &OpShim, account: Option<&str>) -> BackendFactory {
    let mut settings = shim.settings(&fx.settings.template_root);
    settings.account = account.map(str::to_string);
    let backend: Arc<dyn SecretBackend> = Arc::new(OnePasswordBackend::new(settings));
    let base = fx.backends();
    Arc::new(move |id: &BackendId| match id.as_str() {
        BackendId::ONEPASSWORD => Ok(Arc::clone(&backend)),
        _ => base(id),
    })
}

async fn set(fx: &Fixture, name: &str) -> RpcResponse {
    let params = json!({"project": fx.project(), "vault": "trusty/acme/web",
                        "key": name, "value": VALUE});
    call(&fx.settings.socket, method::SET, params).await
}

fn set_records(fx: &Fixture) -> Vec<AuditRecord> {
    let text = std::fs::read_to_string(&fx.settings.audit_log).unwrap_or_default();
    text.lines()
        .map(|line| serde_json::from_str::<AuditRecord>(line).unwrap())
        .filter(|r| r.method == AuditMethod::Set)
        .collect()
}

/// Why: AC1 and AC4 — with `mirror_onepassword` in the account's own file,
/// one `set` writes both stores, answers one outcome per store, and its one
/// audit record carries the codes and never the value; with the flag off
/// the response is the single-store shape.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn server_mirrored_set_reports_both_stores_and_audits_the_codes() {
    let fx = fixture();
    machine(&fx, MIRRORED);
    let shim = OpShim::new();
    let server = fx.start_with(over_shim(&fx, &shim, None)).await;

    let first = set(&fx, "A").await;
    assert!(!wire(&first).contains(VALUE), "{}", wire(&first));
    let first = ok(first);
    assert_eq!(
        first["backends"],
        json!([{"backend": "keychain", "outcome": "saved"},
               {"backend": "onepassword", "outcome": "saved"}])
    );
    assert!(first.get("reconciliation_needed").is_none());
    assert_eq!(shim.items()[0].2, VALUE);
    assert_eq!(
        fx.keychain
            .get(&vault("trusty/acme/web"), &key("A"))
            .unwrap()
            .unwrap()
            .expose(),
        VALUE
    );

    let again = ok(set(&fx, "A").await);
    assert_eq!(again["backends"][0]["outcome"], json!("exists_same"));
    assert_eq!(again["backends"][1]["outcome"], json!("exists_same"));

    let records = set_records(&fx);
    assert_eq!(records.len(), 2, "one record per call");
    let codes: Vec<&str> = records[0]
        .backends
        .iter()
        .map(|b| b.backend.as_str())
        .collect();
    assert_eq!(codes, ["keychain", "onepassword"]);
    let audit = std::fs::read_to_string(&fx.settings.audit_log).unwrap();
    for leak in [
        audit.as_str(),
        shim.calls().as_str(),
        shim.env_log().as_str(),
    ] {
        assert!(!leak.contains(VALUE), "{leak}");
    }

    machine(&fx, ENABLED);
    let single = ok(set(&fx, "B").await);
    assert!(single.get("backends").is_none(), "{single}");
    assert_eq!(shim.items().len(), 1, "an unmirrored set reached 1Password");
    server.stop().await;
}

/// Why: design §2.4, §2.5 — a mirrored `set` whose index write fails after
/// the Keychain write answers one outcome per store with
/// `reconciliation_needed`, and its audit record carries both; the user's
/// existing Keychain item survives with and without an index row.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn server_mirrored_set_index_failure_is_reported_and_audited() {
    const OLD: &str = "sk-old-server-14103-abcdef";
    for indexed in [true, false] {
        let fx = fixture();
        let _restore = RestoreMode(fx.settings.index_root.clone());
        machine(&fx, MIRRORED);
        let shim = OpShim::new();
        shim.seed("item1", "POISON", OLD, "PASSWORD");
        let web = vault("trusty/acme/web");
        let faulty = PublishFaultBackend::new(&fx, "POISON", false);
        let old = SecretValue::new(OLD);
        faulty.inner.set(&web, &key("POISON"), &old).unwrap();
        if indexed {
            NamesIndex::at(&fx.settings.index_root)
                .upsert(&web, &key("POISON"), OLD.len(), 1)
                .unwrap();
        }
        let base = over_shim(&fx, &shim, None);
        let keychain = Arc::clone(&faulty) as Arc<dyn SecretBackend>;
        let factory: BackendFactory = Arc::new(move |id: &BackendId| match id.as_str() {
            BackendId::KEYCHAIN => Ok(Arc::clone(&keychain)),
            _ => base(id),
        });
        let server = fx.start_with(factory).await;
        let response = set(&fx, "POISON").await;
        server.stop().await;

        assert!(!wire(&response).contains(VALUE), "{}", wire(&response));
        assert!(faulty.holds("POISON"), "the Keychain item was deleted");
        let answer = ok(response);
        assert_eq!(
            answer["backends"],
            json!([{"backend": "faulty", "outcome": "updated", "reason": "index_failed"},
                   {"backend": "onepassword", "outcome": "skipped"}]),
            "indexed={indexed}"
        );
        assert_eq!(answer["reconciliation_needed"], json!(true));
        let records = set_records(&fx);
        assert_eq!(records.len(), 1, "{records:?}");
        assert_eq!(
            serde_json::to_value(&records[0].backends).unwrap(),
            answer["backends"],
            "the audit record carries both stores"
        );
        assert_eq!(shim.items()[0].2, OLD, "1Password was written");
    }
}

/// A server over `shim` whose account config (`State::file_consent_config`)
/// is `account`, apart from the fixture's valid selecting machine config.
async fn start_with_account_file(fx: &Fixture, shim: &OpShim, account: &Path) -> Running {
    let mut state = fx.state(over_shim(fx, shim, None));
    state.file_consent_config = Some(account.to_path_buf());
    fx.start_state(state).await
}

/// Why: #14103 — an account config that is present but does not parse
/// must not read as "mirror off": the set stops before any write. A truly
/// absent file is still "mirror off", a single-store set.
/// Red while `mirror_for` read the parse error through `.ok().flatten()`.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn server_set_stops_when_the_account_config_does_not_parse() {
    let fx = fixture();
    let account = fx.tmp.path().join("account.yaml");
    std::fs::write(&account, "secrets: [unclosed\n").unwrap();
    assert!(crate::store::config::load_machine_at(&account).is_err());
    let shim = OpShim::new();
    let server = start_with_account_file(&fx, &shim, &account).await;
    let refused = set(&fx, "A").await;
    assert_eq!(fixed_error(&refused, method::SET), ErrorKind::ConfigInvalid);
    assert!(fx.keychain.is_empty(), "a refused set wrote the Keychain");
    assert!(!shim.spawned(), "a refused set ran `op`");

    std::fs::remove_file(&account).unwrap();
    let single = ok(set(&fx, "A").await);
    assert!(single.get("backends").is_none(), "{single}");
    assert!(!shim.spawned(), "an absent config mirrored the set");
    server.stop().await;
}

/// Why: #14103 — an account config that is present but cannot be read as
/// a file stops the set before any write, as a parse error does.
/// Red while `mirror_for` read the read error through `.ok().flatten()`.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn server_set_stops_when_the_account_config_is_unreadable() {
    let fx = fixture();
    // A directory where the file belongs: present, but not readable as one.
    let account = fx.tmp.path().join("account-dir");
    std::fs::create_dir(&account).unwrap();
    assert!(crate::store::config::load_machine_at(&account).is_err());
    let shim = OpShim::new();
    let server = start_with_account_file(&fx, &shim, &account).await;
    let refused = set(&fx, "A").await;
    assert_eq!(fixed_error(&refused, method::SET), ErrorKind::ConfigInvalid);
    assert!(fx.keychain.is_empty(), "a refused set wrote the Keychain");
    assert!(!shim.spawned(), "a refused set ran `op`");
    server.stop().await;
}

/// Why: AC4 — only the machine config may set `mirror_onepassword` or
/// `vault_apply`; a tracked project file naming either is refused before
/// any `op` runs.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn server_mirror_flag_in_a_project_file_is_refused() {
    for flag in ["mirror_onepassword", "vault_apply"] {
        let fx = fixture();
        machine(&fx, ENABLED);
        let shim = OpShim::new();
        let config = fx.repo.join(PROJECT_CONFIG_SUBPATH);
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();
        std::fs::write(&config, format!("secrets:\n  {flag}: true\n")).unwrap();
        let server = fx.start_with(over_shim(&fx, &shim, None)).await;
        let response = set(&fx, "A").await;
        assert_eq!(
            fixed_error(&response, method::SET),
            ErrorKind::TrackedCliSettingRefused,
            "{flag}"
        );
        assert!(fx.keychain.is_empty());
        assert!(!shim.spawned(), "{flag}: a refused request ran `op`");
        server.stop().await;
    }
}

/// Why: AC3 — the preview answers metadata and a `preview_id`; the apply
/// creates only the selected missing row of that preview, through the
/// factory's backend, with one audit record per call.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn server_vault_preview_and_apply_run_over_the_factory_backend() {
    let fx = fixture();
    machine(&fx, APPLY);
    let shim = OpShim::new();
    let server = fx
        .start_with(over_shim(&fx, &shim, Some("acct14103")))
        .await;
    let socket = &fx.settings.socket;

    let preview = ok(call(
        socket,
        method::VAULT_PREVIEW,
        json!({"project": fx.project()}),
    )
    .await);
    assert_eq!(
        preview["rows"],
        json!([{"vault": "trusty/acme/web", "status": "missing", "item_count": 0},
               {"vault": "trusty/acme", "status": "missing", "item_count": 0}])
    );
    let id = preview["preview_id"].as_str().unwrap().to_string();

    let applied = ok(call(
        socket,
        method::VAULT_APPLY,
        json!({"project": fx.project(), "preview_id": id,
               "vaults": ["trusty/acme/web"], "confirm": true}),
    )
    .await);
    assert_eq!(
        applied["rows"],
        json!([{"vault": "trusty/acme/web", "result": "created"}])
    );
    assert_eq!(shim.vault_names(), ["trusty/acme/web"]);
    let text = std::fs::read_to_string(&fx.settings.audit_log).unwrap();
    assert!(text.contains("secrets.vault_preview") && text.contains("secrets.vault_apply"));
    server.stop().await;
}

/// Why: design §2.9.1 — `vault-apply` stays disabled until the live check:
/// without `vault_apply` in the account's file, or without `confirm`, it is
/// refused before any `op` runs.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn server_vault_apply_is_refused_without_the_machine_flag() {
    let fx = fixture();
    machine(&fx, ENABLED);
    let shim = OpShim::new();
    let server = fx
        .start_with(over_shim(&fx, &shim, Some("acct14103")))
        .await;
    let socket = &fx.settings.socket;
    let params = json!({"project": fx.project(), "preview_id": "0",
                        "vaults": ["trusty/acme/web"], "confirm": true});
    let refused = call(socket, method::VAULT_APPLY, params.clone()).await;
    assert_eq!(
        fixed_error(&refused, method::VAULT_APPLY),
        ErrorKind::BackendNotEnabled
    );

    machine(&fx, APPLY);
    let mut unconfirmed = params;
    unconfirmed["confirm"] = json!(false);
    let refused = call(socket, method::VAULT_APPLY, unconfirmed).await;
    assert_eq!(
        fixed_error(&refused, method::VAULT_APPLY),
        ErrorKind::InvalidParams
    );
    assert!(!shim.spawned(), "a refused apply ran `op`");
    server.stop().await;
}
