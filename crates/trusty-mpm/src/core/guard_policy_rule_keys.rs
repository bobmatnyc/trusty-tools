//! The `[pm_guard.rules]` keys: per-rule switches of `tm hook --pm-guard` (#13183).
//!
//! Why: `[pm_guard] enabled = false` was the only switch, and it removes every
//! rule. A key switches off the checks of the entries that declare it and
//! nothing else. Each key is declared once, as [`GuardPolicy::rule_key`] on
//! its entries; the unknown-key check, the `tm doctor` row and
//! `guard-policies.md` derive from that declaration and name no key here.
//! What: [`rule_keys_in`] lists the declared keys; [`is_lifted`] and
//! [`all_lifted`] answer whether the operator config switches an entry off
//! (only an explicit `false` does, so a missing table or key, or a config
//! that does not parse and loads as the default, leaves every check on);
//! [`unknown_rule_keys_in`] and [`rule_key_report_in`] feed `tm doctor`;
//! [`render_rule_keys_in`] is the `guard-policies.md` section.
//! Test: `guard_policy_rule_keys_tests.rs`.

use super::{GuardPolicy, POLICIES};
use crate::core::config::PmGuardConfig;

// #13183 (1.16.3 backport): the prose of what GP-007's and GP-056's key lifts,
// held here so `guard_policy_entries.rs` stays under the line cap. The key
// itself is still declared only on the entries.
pub(super) const GP007_SCRIPT_BODY_LIFTS: &str = "in a script the Bash command runs, only: a secret-file name in its body, a body the guard cannot read or parse, a script path computed at run time. Still on: credential print, nested read and env dump, launchd plist (inline and in a script body), a secret file the command itself names, and the Read-tool check";
pub(super) const GP056_COMPUTED_COMMAND_LIFTS: &str = "the whole check: a computed command word in an sh -c, bash -c or eval string. GP-007's credential-print and launchd-plist checks stay on";

/// A `[pm_guard.rules]` key an entry is switched off by, and what it lifts.
///
/// Test: `the_table_declares_each_key_on_its_entries_only_13183`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RuleKey {
    /// The key under `[pm_guard.rules]`.
    pub key: &'static str,
    /// The checks of this entry the key switches off, in prose.
    pub lifts: &'static str,
}

/// Every key the entries in `policies` declare, sorted, each once.
///
/// Test: `a_fixture_key_reaches_the_doctor_and_the_unknown_key_check_13183`.
pub fn rule_keys_in(policies: &[&GuardPolicy]) -> Vec<&'static str> {
    let mut keys: Vec<&'static str> = policies
        .iter()
        .filter_map(|p| p.rule_key.map(|k| k.key))
        .collect();
    keys.sort_unstable();
    keys.dedup();
    keys
}

/// Every key the policy table declares.
pub fn rule_keys() -> Vec<&'static str> {
    rule_keys_in(POLICIES)
}

/// Whether `config` switches `policy` off: its key is set to exactly `false`.
///
/// Test: `only_an_explicit_false_lifts_an_entry_13183`.
pub fn is_lifted(config: &PmGuardConfig, policy: &GuardPolicy) -> bool {
    policy
        .rule_key
        .is_some_and(|k| config.rules.get(k.key) == Some(&false))
}

/// Whether `config` switches off every entry in `policies`; `false` for none.
///
/// Why: one check site can record more than one entry's label (the script-body
/// check records GP-007 or GP-056), so it runs no code only when all are off.
/// Test: `only_an_explicit_false_lifts_an_entry_13183`.
pub fn all_lifted(config: &PmGuardConfig, policies: &[&GuardPolicy]) -> bool {
    !policies.is_empty() && policies.iter().all(|p| is_lifted(config, p))
}

/// The declared keys in `policies` that `config` sets to `false`.
pub fn keys_off_in(config: &PmGuardConfig, policies: &[&GuardPolicy]) -> Vec<&'static str> {
    rule_keys_in(policies)
        .into_iter()
        .filter(|k| config.rules.get(*k) == Some(&false))
        .collect()
}

/// The keys under `[pm_guard.rules]` that no entry in `policies` declares.
///
/// Test: `a_fixture_key_reaches_the_doctor_and_the_unknown_key_check_13183`.
pub fn unknown_rule_keys_in<'c>(
    config: &'c PmGuardConfig,
    policies: &[&GuardPolicy],
) -> Vec<&'c str> {
    let known = rule_keys_in(policies);
    config
        .rules
        .keys()
        .map(String::as_str)
        .filter(|k| !known.iter().any(|known| known == k))
        .collect()
}

/// The `tm doctor` text for `config`'s rule keys, or `None` when every key is
/// on and none is unknown.
///
/// What: one sentence per key that is off, naming each entry it lifts and the
/// checks it switches off, then one naming the unknown keys.
/// Test: `a_fixture_key_reaches_the_doctor_and_the_unknown_key_check_13183`.
pub fn rule_key_report_in(config: &PmGuardConfig, policies: &[&GuardPolicy]) -> Option<String> {
    let mut parts = Vec::new();
    for key in keys_off_in(config, policies) {
        let lifted: Vec<String> = policies
            .iter()
            .filter_map(|p| {
                let k = p.rule_key.filter(|k| k.key == key)?;
                Some(format!("{} {} ({})", p.id, p.rule, k.lifts))
            })
            .collect();
        parts.push(format!(
            "[pm_guard.rules] {key} = false switches off {}",
            lifted.join("; ")
        ));
    }
    let unknown = unknown_rule_keys_in(config, policies);
    if !unknown.is_empty() {
        parts.push(format!(
            "unknown key(s) under [pm_guard.rules], ignored: {} (known: {})",
            unknown.join(", "),
            rule_keys_in(policies).join(", ")
        ));
    }
    (!parts.is_empty()).then(|| parts.join(". "))
}

/// The rule-key section of `guard-policies.md`, one row per entry with a key.
///
/// Test: `policy_doc_matches_table`,
/// `a_fixture_key_reaches_the_doctor_and_the_unknown_key_check_13183`.
pub fn render_rule_keys_in(policies: &[&GuardPolicy]) -> String {
    let mut out = String::from(concat!(
        "\n## Rule keys\n\n",
        "`[pm_guard.rules] <key> = false` in the operator config ",
        "`~/.trusty-mpm/config.toml` ", // path-literal: allow
        "switches off the checks the table below names, on the guarded path and under the \
         bypass variables, from the next tool call (#13183). Project config layers are never \
         read for it. A missing table, a missing key, or a file that does not parse leaves \
         every check on. A switched-off check runs no code and writes no record. `tm doctor` \
         warns for each key that is off and names any key no entry declares. A key is declared \
         only on its entries in `guard_policy_entries.rs`.\n\n",
        "| Key | Policy | Checks switched off |\n|---|---|---|\n",
    ));
    for p in policies {
        if let Some(k) = p.rule_key {
            out.push_str(&format!(
                "| `{}` | {} `{}` | {} |\n",
                k.key, p.id, p.rule, k.lifts
            ));
        }
    }
    out
}

#[cfg(test)]
#[path = "guard_policy_rule_keys_tests.rs"]
mod tests;
