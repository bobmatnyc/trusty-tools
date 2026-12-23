//! Tests for the `[pm_guard.rules]` keys (#13183).

use super::super::{
    COMPUTED_COMMAND, DESTRUCTIVE_DELETE, KUZU_IMPORT_PYTHON, KUZU_STORE_READ, Role,
    SECRET_FILE_COPY, SECRET_FILE_READ, TRUST_ANCHOR_WRITE, policy,
};
use super::*;
use crate::core::config::MpmConfig;

/// A fixture entry with its own key, built like every table entry.
static FIXTURE_ENTRY: GuardPolicy = policy(
    "GP-900",
    "fixture-rule",
    "A fixture rule.",
    "#13183",
    &[Role::Pm],
    true,
    None,
)
.lifted_by("fixture-key", "its fixture check");

/// A `[pm_guard]` section parsed from `body`, as the loader parses it.
fn pm_guard(body: &str) -> PmGuardConfig {
    toml::from_str::<MpmConfig>(body)
        .expect("parse config")
        .pm_guard
}

/// #13183 AC4: the mapping lives on the entries — today one key, on GP-007
/// and GP-056 only.
#[test]
fn the_table_declares_each_key_on_its_entries_only_13183() {
    assert_eq!(rule_keys(), vec!["secrets"]);
    let keyed: Vec<&str> = POLICIES
        .iter()
        .filter(|p| p.rule_key.is_some())
        .map(|p| p.id)
        .collect();
    assert_eq!(keyed, vec!["GP-007", "GP-056"]);
    for p in [&SECRET_FILE_READ, &COMPUTED_COMMAND] {
        let k = p.rule_key.expect("keyed");
        assert!(
            !k.lifts.contains('|') && !k.lifts.contains('\n'),
            "{}",
            p.id
        );
    }
    // #13183 narrowing: the GP-007 row lifts only script-body arms and says
    // the credential-print, plist and Read-tool checks stay on.
    let lifts = SECRET_FILE_READ.rule_key.expect("keyed").lifts;
    assert!(
        lifts.contains("in a script the Bash command runs, only"),
        "{lifts}"
    );
    assert!(lifts.contains("Still on: credential print"), "{lifts}");
    assert!(lifts.contains("launchd plist"), "{lifts}");
    assert!(lifts.contains("Read-tool check"), "{lifts}");
    let lifts = COMPUTED_COMMAND.rule_key.expect("keyed").lifts;
    assert!(
        lifts.contains("credential-print and launchd-plist checks stay on"),
        "{lifts}"
    );
}

/// #13183 AC2/AC3: only an explicit `false` lifts; a missing table, a missing
/// key and `true` lift nothing, and the key lifts no other entry.
#[test]
fn only_an_explicit_false_lifts_an_entry_13183() {
    let keyed = [&SECRET_FILE_READ, &COMPUTED_COMMAND];
    for body in [
        "",
        "[pm_guard]\nenabled = true\n",
        "[pm_guard.rules]\n",
        "[pm_guard.rules]\nsecrets = true\n",
        "[pm_guard.rules]\nother = false\n",
    ] {
        let config = pm_guard(body);
        assert!(!all_lifted(&config, &keyed), "{body:?}");
        assert!(POLICIES.iter().all(|p| !is_lifted(&config, p)), "{body:?}");
    }
    let off = pm_guard("[pm_guard.rules]\nsecrets = false\n");
    assert!(all_lifted(&off, &keyed));
    for p in [
        &SECRET_FILE_COPY,
        &KUZU_STORE_READ,
        &KUZU_IMPORT_PYTHON,
        &TRUST_ANCHOR_WRITE,
        &DESTRUCTIVE_DELETE,
    ] {
        assert!(!is_lifted(&off, p), "{} must stay on", p.id);
    }
    assert!(!all_lifted(&off, &[]), "no entry is never lifted");
    assert!(!all_lifted(&off, &[&SECRET_FILE_READ, &KUZU_STORE_READ]));
}

/// #13183 AC3 (Fail-Open Check): a file the loader cannot parse, a key with
/// a non-boolean value included, loads as the default and lifts nothing.
#[test]
fn an_unparseable_config_lifts_nothing_13183() {
    for body in [
        "[pm_guard.rules\nsecrets = false\n",
        "[pm_guard.rules]\nsecrets = \"off\"\n",
        "[pm_guard.rules]\nsecrets = 0\n",
    ] {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("config.toml"), body).expect("write");
        let config = MpmConfig::load(dir.path()).pm_guard;
        assert!(config.rules.is_empty(), "{body:?}");
        assert!(!is_lifted(&config, &SECRET_FILE_READ), "{body:?}");
    }
}

/// #13183 AC4: a key declared only on a fixture entry reaches the doctor
/// text, the unknown-key check and the doc section; against the real table
/// the same key is unknown.
#[test]
fn a_fixture_key_reaches_the_doctor_and_the_unknown_key_check_13183() {
    let fixture: [&GuardPolicy; 2] = [&SECRET_FILE_READ, &FIXTURE_ENTRY];
    let config = pm_guard("[pm_guard.rules]\nfixture-key = false\nbogus = false\n");
    assert_eq!(rule_keys_in(&fixture), vec!["fixture-key", "secrets"]);
    assert_eq!(keys_off_in(&config, &fixture), vec!["fixture-key"]);
    assert_eq!(unknown_rule_keys_in(&config, &fixture), vec!["bogus"]);
    assert!(is_lifted(&config, &FIXTURE_ENTRY));
    let report = rule_key_report_in(&config, &fixture).expect("a key is off");
    assert!(
        report.contains("[pm_guard.rules] fixture-key = false switches off"),
        "{report}"
    );
    assert!(
        report.contains("GP-900 fixture-rule (its fixture check)"),
        "{report}"
    );
    assert!(report.contains("ignored: bogus"), "{report}");
    let doc = render_rule_keys_in(&fixture);
    assert!(
        doc.contains("| `fixture-key` | GP-900 `fixture-rule` | its fixture check |"),
        "{doc}"
    );
    // Against the real table the fixture key is unknown.
    assert_eq!(
        unknown_rule_keys_in(&config, POLICIES),
        vec!["bogus", "fixture-key"]
    );
    assert_eq!(rule_key_report_in(&pm_guard(""), POLICIES), None);
}

/// `config.rs` narrowed to the `PmGuardConfig` struct and its `Default`
/// impl, so an unrelated field elsewhere that shares a key's name is not read.
fn pm_guard_config_block(src: &'static str) -> &'static str {
    let start = src
        .find("pub struct PmGuardConfig")
        .expect("PmGuardConfig in config.rs");
    let rest = &src[start..];
    let default = rest
        .find("impl Default for PmGuardConfig")
        .expect("PmGuardConfig's Default impl");
    let end = rest[default..]
        .find("\n}\n")
        .map_or(rest.len(), |e| default + e);
    &rest[..end]
}

/// #13183 AC4: the doctor row, the unknown-key source and the doc generator
/// name no declared key themselves; each reads it from the table. In
/// `config.rs` only the `PmGuardConfig` block is read.
#[test]
fn no_consumer_names_a_rule_key_literally_13183() {
    let production = |src: &'static str| src.split("#[cfg(test)]").next().unwrap_or(src);
    let sources = [
        (
            "doctor_pm_guard.rs",
            production(include_str!("../daemon/doctor_pm_guard.rs")),
        ),
        (
            "guard_policy_rule_keys.rs",
            production(include_str!("guard_policy_rule_keys.rs")),
        ),
        (
            "guard_policy.rs",
            production(include_str!("guard_policy.rs")),
        ),
        (
            "config.rs PmGuardConfig",
            pm_guard_config_block(production(include_str!("config.rs"))),
        ),
    ];
    for key in rule_keys() {
        for (file, src) in sources {
            assert!(
                !src.contains(key),
                "{file} names the rule key `{key}`; read it from the table"
            );
        }
    }
}
