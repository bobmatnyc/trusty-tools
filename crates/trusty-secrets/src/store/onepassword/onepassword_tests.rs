//! Tests for [`super::OnePasswordBackend`] (#7519 P2) against [`OpShim`],
//! a fake `op` run by absolute path. No test runs the real `op`, reads the
//! Keychain, or changes `PATH` or any other process-global environment.
//!
//! Test: itself.

use std::ffi::OsString;
use std::path::PathBuf;

use tempfile::TempDir;

use super::shim::{OpShim, install_op};
use super::{
    OnePasswordBackend, OnePasswordSettings, SERVICE_ACCOUNT_TOKEN_ENV, inherited_op_vars, item,
    markers, open_in, token_from,
};
use crate::api::{BackendId, SecretKey, SecretValue, SecretsError, VaultName};
use crate::store::config::{CliSettings, MachineSecretsConfig, load_machine_at};
use crate::store::{Capabilities, NamesIndex, SecretBackend, SecretStore};

const VALUE: &str = "sk-op-canary-7519-0123456789abcdef";
const TOKEN: &str = "ops_token_canary_7519_fedcba9876543210";
const SIGNED_OUT: &str = "[ERROR] 2026/10/07 You are not currently signed in.";

fn vault() -> VaultName {
    VaultName::new("trusty/acme/web").unwrap()
}

fn key(name: &str) -> SecretKey {
    SecretKey::new(name).unwrap()
}

fn value() -> SecretValue {
    SecretValue::new(VALUE)
}

/// A shim, a temp dir for templates, and a backend over both.
struct Fx {
    shim: OpShim,
    tmp: TempDir,
    backend: OnePasswordBackend,
}

impl Fx {
    fn templates(&self) -> PathBuf {
        self.tmp.path().join("tmp")
    }

    /// Template guard directories left under the template root.
    fn leftover_templates(&self) -> usize {
        std::fs::read_dir(self.templates())
            .map(|dir| dir.filter_map(Result::ok).count())
            .unwrap_or(0)
    }
}

fn fx_with(edit: impl FnOnce(&mut OnePasswordSettings)) -> Fx {
    let shim = OpShim::new();
    let tmp = TempDir::new().unwrap();
    let mut settings = shim.settings(&tmp.path().join("tmp"));
    edit(&mut settings);
    let backend = OnePasswordBackend::new(settings);
    Fx { shim, tmp, backend }
}

fn new_fx() -> Fx {
    fx_with(|_| {})
}

/// `err` rendered every way a caller could log it.
fn shown(err: &SecretsError) -> String {
    format!("{err} {err:?}")
}

/// Why: A1 and owner ruling 2026-10-07 — a new key is `op item create -`
/// with the value only inside the stdin template; argv and env never hold
/// it, and the key never reaches argv at all.
/// Test: itself.
#[test]
fn onepassword_set_creates_with_the_value_on_stdin_only() {
    let fx = new_fx();
    fx.backend.set(&vault(), &key("API_KEY"), &value()).unwrap();
    let calls = fx.shim.calls();
    assert_eq!(
        calls.lines().collect::<Vec<_>>(),
        [
            "item list --vault trusty/acme/web --format json",
            "item create --vault trusty/acme/web -",
        ]
    );
    let stdin = fx.shim.stdin_log();
    assert!(stdin.contains(VALUE) && stdin.contains(r#""title":"API_KEY""#));
    assert!(!calls.contains(VALUE) && !fx.shim.env_log().contains(VALUE));

    let read = fx.backend.get(&vault(), &key("API_KEY")).unwrap().unwrap();
    assert_eq!(read.expose(), VALUE);
    let calls = fx.shim.calls();
    assert!(
        calls
            .lines()
            .last()
            .unwrap()
            .starts_with("read --no-newline op://vault7519/new"),
        "{calls}"
    );
    assert!(!calls.contains("API_KEY"), "the key reached argv: {calls}");
}

/// Why: A1 and owner ruling 2026-10-07 — an existing key is `op item edit
/// <id> --template <file>`: the value is only in the template file, which
/// is gone afterwards. Never delete-then-create. #14103: the template is
/// the item `op item get` fetched first (B2).
/// Test: itself.
#[test]
fn onepassword_set_edits_through_a_template_file_that_is_removed() {
    let fx = new_fx();
    fx.shim.seed("item1", "API_KEY", "old-value", "PASSWORD");
    fx.backend.set(&vault(), &key("API_KEY"), &value()).unwrap();
    let calls = fx.shim.calls();
    let lines: Vec<&str> = calls.lines().collect();
    assert_eq!(
        lines[1], "item get item1 --vault trusty/acme/web --format json",
        "{calls}"
    );
    assert!(
        lines[2].starts_with("item edit item1 --vault trusty/acme/web --template /"),
        "{calls}"
    );
    assert_eq!(lines.len(), 3, "no create and no delete: {calls}");
    assert!(fx.shim.template_log().contains(VALUE));
    assert!(fx.shim.stdin_log().is_empty());
    assert!(!calls.contains(VALUE) && !fx.shim.env_log().contains(VALUE));
    assert_eq!(fx.leftover_templates(), 0, "the template file was left");
    let items = fx.shim.items();
    let expected = (
        "item1".to_string(),
        "API_KEY".to_string(),
        VALUE.to_string(),
    );
    assert_eq!(items, [expected]);
}

/// Why: A2 — no value appears in an error or `Debug`, even when `op`
/// echoes its stdin or template to stderr, or prints a value and then
/// fails. A failed edit still removes its template file.
/// Test: itself.
#[test]
fn onepassword_errors_never_carry_the_value() {
    let fx = new_fx();
    fx.shim.fail("create", "[ERROR] could not create item");
    let err = fx.backend.set(&vault(), &key("A"), &value()).unwrap_err();
    assert!(matches!(err, SecretsError::Backend { .. }), "{err:?}");
    assert!(!shown(&err).contains(VALUE), "{}", shown(&err));

    let fx = new_fx();
    fx.shim.seed("item1", "A", "old-value", "PASSWORD");
    fx.shim.fail("edit", "[ERROR] could not edit item");
    let err = fx.backend.set(&vault(), &key("A"), &value()).unwrap_err();
    assert!(!shown(&err).contains(VALUE), "{}", shown(&err));
    assert_eq!(fx.leftover_templates(), 0, "a failed edit left its file");

    let fx = new_fx();
    fx.shim.seed("item1", "A", VALUE, "PASSWORD");
    fx.shim.fail("read", "[ERROR] network unreachable");
    let err = fx.backend.get(&vault(), &key("A")).unwrap_err();
    assert!(matches!(err, SecretsError::Backend { .. }), "{err:?}");
    assert!(!shown(&err).contains(VALUE), "{}", shown(&err));
    assert!(!format!("{:?}", fx.backend).contains(VALUE));
}

/// Why: #14103 — `op item list` that exits 0 with blank or malformed output
/// said nothing about the vault; read as empty, `set` made a duplicate item
/// that every later read refuses as ambiguous. Only `[]` is an empty vault.
/// Test: itself.
#[test]
fn onepassword_blank_or_malformed_item_list_is_an_error_never_empty() {
    let (v, k) = (vault(), key("API_KEY"));
    for output in ["", "  \n", "not json", "{}", "null"] {
        let fx = new_fx();
        fx.shim.seed("item1", "API_KEY", "old-14103", "PASSWORD");
        fx.shim.answer("list", output);
        let errors = [
            fx.backend.get(&v, &k).map(drop).unwrap_err(),
            fx.backend.set(&v, &k, &value()).unwrap_err(),
            fx.backend.delete(&v, &k).map(drop).unwrap_err(),
        ];
        for err in errors {
            assert!(
                matches!(err, SecretsError::Backend { .. }),
                "{output:?}: {err:?}"
            );
        }
        assert_eq!(fx.shim.items().len(), 1, "{output:?}: a duplicate item");
        assert!(!fx.shim.calls().contains("item create"), "{output:?}");
    }
    let fx = new_fx();
    fx.shim.answer("list", "[]\n");
    assert!(fx.backend.get(&v, &k).unwrap().is_none());
    fx.backend.set(&v, &k, &value()).unwrap();
    assert_eq!(fx.shim.items().len(), 1);
}

/// Why: A3 — a missing item is a miss; a locked, signed-out or unknown
/// failure is an error and never a miss. `op` says "isn't a vault" for one
/// this identity cannot see too, so that is an error on `delete` (#7524
/// P2-M3) and on `get` (#14103).
/// Test: itself.
#[test]
fn onepassword_missing_is_none_and_failures_are_errors() {
    let (v, k) = (vault(), key("API_KEY"));
    let fx = new_fx();
    assert!(fx.backend.get(&v, &k).unwrap().is_none(), "empty vault");
    assert!(!fx.backend.delete(&v, &k).unwrap());

    let fx = new_fx();
    fx.shim.fail(
        "list",
        "[ERROR] \"trusty/acme/web\" isn't a vault in this account.",
    );
    let read = fx.backend.get(&v, &k);
    assert!(
        matches!(read, Err(SecretsError::Backend { .. })),
        "the vault may only be hidden: {read:?}"
    );
    // #7524 P2-M3: on delete, "isn't a vault" is an error, never a miss.
    let err = fx.backend.delete(&v, &k).unwrap_err();
    assert!(
        matches!(err, SecretsError::VaultNotVisible { .. }),
        "{err:?}"
    );
    let err = fx.backend.set(&v, &k, &value()).unwrap_err();
    assert!(matches!(err, SecretsError::Backend { .. }), "{err:?}");

    let fx = new_fx();
    fx.shim.seed("item1", "API_KEY", VALUE, "PASSWORD");
    fx.shim.fail("read", "[ERROR] \"item1\" isn't an item.");
    assert!(fx.backend.get(&v, &k).unwrap().is_none(), "gone mid-read");

    for (stderr, locked) in [
        (SIGNED_OUT, true),
        ("[ERROR] session expired, sign in again", true),
        ("[ERROR] authorization prompt dismissed", true),
        (
            "[ERROR] dial tcp: lookup my.1password.com: no such host",
            false,
        ),
        ("[ERROR] something new", false),
    ] {
        let fx = new_fx();
        fx.shim.seed("item1", "API_KEY", VALUE, "PASSWORD");
        fx.shim.fail("list", stderr);
        let errors = [
            fx.backend.get(&v, &k).map(drop).unwrap_err(),
            fx.backend.set(&v, &k, &value()).unwrap_err(),
            fx.backend.delete(&v, &k).map(drop).unwrap_err(),
        ];
        for err in errors {
            let is_locked = matches!(err, SecretsError::BackendLocked { .. });
            let is_backend = matches!(err, SecretsError::Backend { .. });
            assert!(
                if locked { is_locked } else { is_backend },
                "{stderr}: {err:?}"
            );
        }
        assert_eq!(fx.shim.items().len(), 1, "{stderr}: the item was touched");
    }

    let fx = new_fx();
    fx.shim.seed("item1", "API_KEY", VALUE, "PASSWORD");
    fx.shim.fail("delete", "[ERROR] session expired");
    let err = fx.backend.delete(&v, &k).unwrap_err();
    assert!(matches!(err, SecretsError::BackendLocked { .. }), "{err:?}");
}

/// Why: #7524 P2-M3, Fail-Open Check — `op` says "isn't a vault" both for
/// a missing vault and for one this identity cannot see. A delete sweep
/// that read it as a miss dropped the index row while the item stayed in
/// 1Password. The delete is an error, the row stays, and the configured
/// backend is still cleared. Red when `delete` maps no vault to `Ok(false)`.
/// Test: itself.
#[test]
fn onepassword_delete_keeps_the_index_row_when_op_shows_no_vault() {
    let (v, k) = (vault(), key("API_KEY"));
    let configured = std::sync::Arc::new(crate::store::MemoryBackend::new());
    let index_dir = TempDir::new().unwrap();
    let store = SecretStore::new(
        std::sync::Arc::clone(&configured) as std::sync::Arc<dyn SecretBackend>,
        NamesIndex::at(index_dir.path().join("index")),
    );
    store.set(&v, &k, &value()).unwrap();
    let fx = new_fx();
    fx.shim.seed("item1", "API_KEY", VALUE, "PASSWORD");
    fx.shim.fail(
        "list",
        "[ERROR] \"trusty/acme/web\" isn't a vault in this account.",
    );
    let others = [std::sync::Arc::new(fx.backend) as std::sync::Arc<dyn SecretBackend>];

    let err = store.delete_across(&v, &k, &others).unwrap_err();
    assert!(
        matches!(&err, SecretsError::VaultNotVisible { backend, .. } if backend == "onepassword"),
        "{err:?}"
    );
    assert!(!shown(&err).contains(VALUE), "{}", shown(&err));
    let rows = store.list(&v).unwrap();
    assert_eq!(
        rows.len(),
        1,
        "the row was dropped while 1Password may hold the key"
    );
    assert!(
        configured.is_empty(),
        "the configured backend was not cleared"
    );
    assert_eq!(fx.shim.items().len(), 1);
}

/// Why: #7519 A3 — an item that vanished between the listing and the
/// delete is nothing to clear, so `delete` is `Ok(false)`; a delete failure
/// whose stderr matches no marker is an error and leaves the item in place.
/// Test: itself.
#[test]
fn onepassword_delete_of_a_vanished_item_is_false_and_unknown_failure_errs() {
    let (v, k) = (vault(), key("API_KEY"));
    let fx = new_fx();
    fx.shim.seed("item1", "API_KEY", VALUE, "PASSWORD");
    fx.shim.fail("delete", "[ERROR] \"item1\" isn't an item");
    assert!(!fx.backend.delete(&v, &k).unwrap(), "vanished mid-delete");
    assert!(fx.shim.calls().contains("item delete item1"));

    let fx = new_fx();
    fx.shim.seed("item1", "API_KEY", VALUE, "PASSWORD");
    fx.shim
        .fail("delete", "[ERROR] 2026/10/07 an unexpected failure");
    let err = fx.backend.delete(&v, &k).unwrap_err();
    assert!(matches!(err, SecretsError::Backend { .. }), "{err:?}");
    assert!(!shown(&err).contains(VALUE), "{}", shown(&err));
    let items = fx.shim.items();
    assert_eq!(items.len(), 1, "{items:?}");
    assert_eq!(items[0].0, "item1");
}

/// Why: A4 — a missing `op` is a typed error naming the program and the fix.
/// Test: itself.
#[test]
fn onepassword_missing_cli_is_cli_not_installed() {
    let fx = fx_with(|s| {
        s.program = "/nonexistent/op-7519".into();
        s.leading_args.clear();
    });
    let err = fx.backend.get(&vault(), &key("A")).unwrap_err();
    match err {
        SecretsError::CliNotInstalled { program, hint } => {
            assert_eq!(program, "/nonexistent/op-7519");
            assert!(hint.contains("1Password CLI"), "{hint}");
        }
        other => panic!("expected CliNotInstalled, got {other:?}"),
    }
}

/// Why: A4/A10 — headless with no token, `op` fails and the backend reports
/// it locked: no prompt, no fallback. With a token, it reaches the child
/// only through the environment overlay, never argv, stdin, an error or
/// `Debug`.
/// Test: itself.
#[test]
fn onepassword_headless_without_a_token_fails_closed() {
    let fx = new_fx();
    fx.shim.headless(TOKEN);
    let err = fx.backend.get(&vault(), &key("A")).unwrap_err();
    assert!(matches!(err, SecretsError::BackendLocked { .. }), "{err:?}");
    assert!(!fx.shim.env_log().contains(TOKEN));

    let fx = fx_with(|s| s.token = Some(SecretValue::new(TOKEN)));
    fx.shim.headless(TOKEN);
    fx.backend.set(&vault(), &key("A"), &value()).unwrap();
    let read = fx.backend.get(&vault(), &key("A")).unwrap().unwrap();
    assert_eq!(read.expose(), VALUE);
    let overlay = format!("{SERVICE_ACCOUNT_TOKEN_ENV}={TOKEN}");
    assert!(fx.shim.env_log().contains(&overlay));
    assert!(!fx.shim.calls().contains(TOKEN) && !fx.shim.stdin_log().contains(TOKEN));
    assert!(!format!("{:?}", fx.backend).contains(TOKEN));
    fx.shim.fail("delete", "[ERROR] could not delete");
    let err = fx.backend.delete(&vault(), &key("A")).unwrap_err();
    assert!(!shown(&err).contains(TOKEN), "{}", shown(&err));
}

/// Why: A6 — capabilities are declared honestly, and an operation refused
/// before the backend spawns no process.
/// Test: itself.
#[test]
fn onepassword_capabilities_are_read_write_and_list_names_spawns_nothing() {
    let fx = new_fx();
    let caps = fx.backend.capabilities();
    assert_eq!(caps, Capabilities::READ | Capabilities::WRITE);
    assert_eq!(fx.backend.id(), BackendId::onepassword());
    let err = fx.backend.list_names(&vault()).unwrap_err();
    assert!(matches!(err, SecretsError::Unsupported { .. }), "{err:?}");

    let index = NamesIndex::at(fx.tmp.path().join("index"));
    let store = SecretStore::new(std::sync::Arc::new(fx.shim.backend(&fx.templates())), index);
    let err = store
        .set(&vault(), &key("A"), &SecretValue::new(""))
        .unwrap_err();
    assert!(matches!(err, SecretsError::InvalidValue { .. }), "{err:?}");
    assert!(!fx.shim.spawned(), "a refused operation spawned `op`");
}

/// Why: A7 — only validated names reach argv or a reference. The reference
/// builder refuses `/`, `..`, `op://`, a newline and a leading `-` in any
/// segment, and the same strings cannot become a key.
/// Test: itself.
#[test]
fn onepassword_item_path_builder_refuses_hostile_segments() {
    let long = "x".repeat(65);
    let hostile = [
        "",
        ".",
        "..",
        "/",
        "a/b",
        "../vault",
        "op://vault/item/password",
        "op:",
        "a\nb",
        "a\rb",
        "-rf",
        "--vault",
        "a b",
        "a\"b",
        long.as_str(),
    ];
    for raw in hostile {
        assert!(item::checked_id(raw).is_err(), "{raw:?}");
        assert!(item::op_reference(raw, "item1").is_err(), "vault {raw:?}");
        assert!(item::op_reference("vault1", raw).is_err(), "item {raw:?}");
    }
    assert_eq!(
        item::op_reference("vault7519", "abc-123_x.y").unwrap(),
        "op://vault7519/abc-123_x.y/password"
    );
    for raw in [
        "/etc",
        "a/b",
        "..",
        "op://v/i/f",
        "a\nb",
        "-rf",
        "--account",
    ] {
        assert!(SecretKey::new(raw).is_err(), "key {raw:?}");
    }
    // A key that is valid but odd never reaches argv; it is only the title.
    let fx = new_fx();
    fx.backend.set(&vault(), &key("a..b"), &value()).unwrap();
    assert!(!fx.shim.calls().contains("a..b"), "{}", fx.shim.calls());
}

/// Why: A7 — an id `op item list` returned is checked before it reaches
/// argv: a hostile one stops every operation after the listing.
/// Test: itself.
#[test]
fn onepassword_hostile_list_ids_never_reach_argv() {
    let fx = new_fx();
    fx.shim.seed("-rf", "API_KEY", VALUE, "PASSWORD");
    let (v, k) = (vault(), key("API_KEY"));
    assert!(fx.backend.get(&v, &k).is_err());
    assert!(fx.backend.set(&v, &k, &value()).is_err());
    assert!(fx.backend.delete(&v, &k).is_err());
    let calls = fx.shim.calls();
    assert!(
        calls.lines().all(|l| l.starts_with("item list ")),
        "{calls}"
    );
}

/// Why: a key must map to one Password item. Two items with its title are
/// refused for read and write, and a delete clears both; an item of
/// another category is never read, edited or deleted.
/// Test: itself.
#[test]
fn onepassword_duplicates_and_foreign_items_are_refused() {
    let (v, k) = (vault(), key("API_KEY"));
    let fx = new_fx();
    fx.shim.seed("a1", "API_KEY", "one", "PASSWORD");
    fx.shim.seed("a2", "API_KEY", "two", "PASSWORD");
    assert!(fx.backend.get(&v, &k).is_err());
    assert!(fx.backend.set(&v, &k, &value()).is_err());
    assert_eq!(fx.shim.items().len(), 2);
    assert!(fx.backend.delete(&v, &k).unwrap());
    assert!(fx.shim.items().is_empty());

    let fx = new_fx();
    fx.shim.seed("l1", "API_KEY", "login-password", "LOGIN");
    assert!(fx.backend.get(&v, &k).is_err());
    assert!(fx.backend.set(&v, &k, &value()).is_err());
    assert!(fx.backend.delete(&v, &k).is_err());
    assert_eq!(fx.shim.items()[0].2, "login-password");
    let calls = fx.shim.calls();
    assert!(
        calls.lines().all(|l| l.starts_with("item list ")),
        "{calls}"
    );
}

/// Why: owner ruling 2026-10-07 — `account` and `config_path` come only
/// from the machine config, and as argv flags, never the env overlay. A
/// value that is not one safe argv word is refused, without echoing it.
/// Test: itself.
#[test]
fn onepassword_machine_settings_reach_argv() {
    let shim = OpShim::new();
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("machine.yaml");
    let machine = |account: &str, config: &str| MachineSecretsConfig {
        onepassword: Some(CliSettings {
            account: Some(account.to_string()),
            config_path: Some(PathBuf::from(config)),
            ..CliSettings::default()
        }),
        ..MachineSecretsConfig::default()
    };
    let mut settings = OnePasswordSettings::from_machine(
        &machine("my.1password.com", "/opt/op-config"),
        &path,
        tmp.path().join("tmp"),
        Some(SecretValue::new("")),
    )
    .unwrap();
    assert!(settings.token.is_none(), "an empty token is no token");
    let shimmed = shim.settings(&tmp.path().join("tmp"));
    settings.program = shimmed.program;
    settings.leading_args = shimmed.leading_args;
    let backend = OnePasswordBackend::new(settings);
    assert!(backend.get(&vault(), &key("A")).unwrap().is_none());
    assert!(
        shim.calls()
            .starts_with("--account my.1password.com --config /opt/op-config item list "),
        "{}",
        shim.calls()
    );
    assert!(!shim.env_log().contains("my.1password.com"));

    for (account, config) in [
        ("--evil", "/opt/x"),
        ("a b", "/opt/x"),
        ("ok", "relative/dir"),
    ] {
        let err = OnePasswordSettings::from_machine(
            &machine(account, config),
            &path,
            tmp.path().join("tmp"),
            None,
        )
        .unwrap_err();
        assert!(matches!(err, SecretsError::Config { .. }), "{err:?}");
        assert!(!err.to_string().contains("--evil"), "{err}");
    }
}

/// Why: #7519 — the untracked machine config may pin `op` by absolute
/// path, and the pin runs as given, with no `PATH` search. A relative pin
/// is refused with fixed text that never echoes it; a pin that is not an
/// executable file is `CliNotInstalled`. Red when `program` is ignored or
/// a relative pin is accepted.
/// Test: itself.
#[test]
fn onepassword_machine_program_pin_is_used_and_must_be_absolute() {
    let shim = OpShim::new();
    let tmp = TempDir::new().unwrap();
    let pinned = shim.install_in(&tmp.path().join("pinned"));
    let path = tmp.path().join("machine.yaml");
    let settings_for = |program: &str| {
        let yaml = format!("secrets:\n  onepassword:\n    program: '{program}'\n");
        std::fs::write(&path, yaml).unwrap();
        let machine = load_machine_at(&path).unwrap().unwrap();
        OnePasswordSettings::from_machine(&machine, &path, tmp.path().join("tmp"), None)
    };

    let settings = settings_for(&pinned.display().to_string()).unwrap();
    assert_eq!(settings.program, pinned.clone().into_os_string());
    assert!(settings.leading_args.is_empty());
    let backend = OnePasswordBackend::new(settings);
    assert!(backend.get(&vault(), &key("A")).unwrap().is_none());
    assert!(
        shim.calls()
            .starts_with("item list --vault trusty/acme/web --format json"),
        "the pin did not run: {}",
        shim.calls()
    );

    let err = settings_for("bin/op-SENTINEL-7519").unwrap_err();
    match &err {
        SecretsError::Config { path: p, reason } => {
            assert_eq!(p, &path);
            assert_eq!(
                reason,
                "`secrets.onepassword.program` must be an absolute path"
            );
        }
        other => panic!("expected Config, got {other:?}"),
    }
    assert!(!shown(&err).contains("SENTINEL"), "{}", shown(&err));

    let not_executable = tmp.path().join("plain-op");
    std::fs::write(&not_executable, "#!/bin/sh\n").unwrap();
    for program in [tmp.path().join("missing").join("op"), not_executable] {
        let err = settings_for(&program.display().to_string()).unwrap_err();
        assert!(
            matches!(&err, SecretsError::CliNotInstalled { hint, .. }
                if hint.contains("secrets.onepassword.program")),
            "{err:?}"
        );
    }
}

/// Why: #7519 P1 carry-over (a) — 1Password opens only when the untracked
/// machine config enables it, so every value this server writes there is
/// one the delete sweep reaches. Opening spawns nothing; #7524 P2-M2: it
/// finds `op` in the directory list handed in, never a `PATH`.
/// Test: itself.
#[test]
fn onepassword_open_requires_machine_enablement() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("machine.yaml");
    let templates = tmp.path().join("tmp");
    let op_dir = tmp.path().join("op-bin");
    install_op(&op_dir, "exit 1");
    let open_with = |yaml: Option<&str>| {
        if let Some(yaml) = yaml {
            std::fs::write(&path, yaml).unwrap();
        }
        open_in(&path, &templates, None, std::slice::from_ref(&op_dir))
    };
    for yaml in [None, Some("secrets:\n  default_backend: keychain\n")] {
        let err = open_with(yaml).unwrap_err();
        assert!(
            matches!(&err, SecretsError::BackendNotEnabled { backend } if backend == "onepassword"),
            "{err:?}"
        );
    }
    for yaml in [
        "secrets:\n  onepassword: {}\n",
        "secrets:\n  default_backend: onepassword\n",
    ] {
        let backend = open_with(Some(yaml)).unwrap();
        assert_eq!(backend.id(), BackendId::onepassword());
    }
    let err = open_with(Some("secrets:\n  onepassword:\n    account: '-bad'\n")).unwrap_err();
    assert!(matches!(err, SecretsError::Config { .. }), "{err:?}");

    let enabled = MachineSecretsConfig {
        onepassword: Some(CliSettings::default()),
        ..MachineSecretsConfig::default()
    };
    assert!(enabled.enables(&BackendId::onepassword()));
    assert!(!enabled.enables(&BackendId::keychain()));
    assert!(!MachineSecretsConfig::default().enables(&BackendId::onepassword()));
}

/// Why: the server keeps its first spawner's environment; every `OP_*`
/// variable but an `op signin` session is removed, and the token is read
/// first so it can reach `op` through the overlay only.
/// Test: itself.
#[test]
fn onepassword_inherited_op_vars_keep_only_sessions() {
    let names = [
        "OP_SERVICE_ACCOUNT_TOKEN",
        "OP_CONNECT_HOST",
        "OP_CONNECT_TOKEN",
        "OP_ACCOUNT",
        "OP_CONFIG_DIR",
        "OP_SESSION_my",
        "PATH",
        "OPX",
        "op_lower",
    ];
    let removed: Vec<String> = inherited_op_vars(names.iter().map(|n| OsString::from(*n)))
        .into_iter()
        .map(|n| n.into_string().unwrap())
        .collect();
    assert_eq!(removed, &names[..5]);
    let token = token_from(|name| (name == SERVICE_ACCOUNT_TOKEN_ENV).then(|| TOKEN.to_string()));
    assert_eq!(token.unwrap().expose(), TOKEN);
    assert!(token_from(|_| Some(String::new())).is_none());
    assert!(token_from(|_| None).is_none());
}

/// Why: A3 — the marker table decides miss versus error. A phrase in both
/// lists, or a generic one, could read a failure as a miss.
/// Test: itself.
#[test]
fn onepassword_marker_table_is_narrow_and_disjoint() {
    for marker in markers::MISSING.iter().chain(markers::LOCKED) {
        assert!(marker.len() >= 10, "{marker:?} is too generic");
        assert_eq!(*marker, marker.to_ascii_lowercase());
        assert!(!marker.contains("not found"), "{marker:?}");
    }
    for missing in markers::MISSING {
        for locked in markers::LOCKED {
            assert!(!missing.contains(locked) && !locked.contains(missing));
        }
    }
}
