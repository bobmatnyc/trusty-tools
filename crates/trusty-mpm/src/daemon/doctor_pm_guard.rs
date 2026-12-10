//! `tm doctor` pm-guard probe (#9018).
//!
//! Why: owner ruling 307 lets the operator turn the PM guard off with
//! `[pm_guard] enabled = false`. An unguarded fleet is a state the operator
//! must be able to see where they look, not infer from an absent hook entry.
//! What: [`check_pm_guard`] reads `~/.trusty-mpm/config.toml` through
//! [`MpmConfig::load`] — so a missing, unreadable or malformed file reads as
//! enabled, as every launch does — and reports `Ok` when the guard is on and
//! `Warn` when the key turns it off. #13183: it also warns for each
//! `[pm_guard.rules]` key that is off, naming the checks it switches off, and
//! names any key no policy entry declares; the keys come from the policy
//! table (`guard_policy::rule_key_report_in`), never from this file. Read-only.
//! Test: `an_absent_config_reports_the_guard_enabled`,
//! `a_rule_key_off_warns_naming_each_check_13183`,
//! `an_unknown_rule_key_is_named_13183`,
//! `an_explicit_true_reports_the_guard_enabled`,
//! `a_disabled_guard_warns_naming_the_key`,
//! `a_malformed_config_reports_the_guard_enabled`.

use std::path::Path;

use crate::core::config::MpmConfig;
use crate::core::doctor::{CheckStatus, DoctorCheck};
use crate::core::guard_policy;

/// The check's name.
const NAME: &str = "pm_guard";

/// Report whether launches write the `hook --pm-guard` entry.
///
/// Why: see the module doc.
/// What: `Warn` with "pm-guard disabled by [pm_guard] enabled = false" when
/// the key is off, else `Ok`. Both messages say a running session keeps the
/// hooks it loaded at startup, so a change applies at the next launch.
/// #13183: with the guard on, a rule key that is off or unknown turns the
/// row `Warn` and appends the rule-key text.
/// Test: `a_disabled_guard_warns_naming_the_key`,
/// `an_absent_config_reports_the_guard_enabled`,
/// `a_rule_key_off_warns_naming_each_check_13183`.
pub(super) fn check_pm_guard(home: &Path) -> DoctorCheck {
    // #11821 P3: under the configured config dir.
    let config = MpmConfig::load(&crate::core::config_base::framework_root_under(home));
    const ENABLED: &str =
        "pm-guard enabled — launches write the `hook --pm-guard` PreToolUse entry";
    if config.pm_guard.enabled {
        // #13183: per-key switches, read on every tool call.
        return match guard_policy::rule_key_report_in(&config.pm_guard, guard_policy::POLICIES) {
            None => DoctorCheck::new(NAME, CheckStatus::Ok, ENABLED),
            Some(rules) => DoctorCheck::new(
                NAME,
                CheckStatus::Warn,
                format!("{ENABLED}; {rules}; a key takes effect on the next tool call"),
            ),
        };
    }
    DoctorCheck::new(
        NAME,
        CheckStatus::Warn,
        // #11821: message text only; the bytes are unchanged.
        concat!(
            "pm-guard disabled by [pm_guard] enabled = false in ~/.trusty-mpm/config.toml — ", // path-literal: allow
            "launches omit the `hook --pm-guard` entry and strip an existing one. A running \
             Claude Code session keeps the hooks it loaded at startup; the change applies at \
             its next launch.",
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A scratch home whose `.trusty-mpm/config.toml` holds `body`.
    fn home_with(body: &str) -> tempfile::TempDir {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join(trusty_common::install_paths::MPM_DIR_NAME);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("config.toml"), body).unwrap();
        home
    }

    #[test]
    fn an_absent_config_reports_the_guard_enabled() {
        let home = tempfile::tempdir().unwrap();
        let check = check_pm_guard(home.path());
        assert_eq!(check.status, CheckStatus::Ok, "{}", check.message);
        assert!(
            check.message.contains("pm-guard enabled"),
            "{}",
            check.message
        );
    }

    #[test]
    fn an_explicit_true_reports_the_guard_enabled() {
        let home = home_with("[pm_guard]\nenabled = true\n");
        let check = check_pm_guard(home.path());
        assert_eq!(check.status, CheckStatus::Ok, "{}", check.message);
    }

    #[test]
    fn a_disabled_guard_warns_naming_the_key() {
        let home = home_with("[pm_guard]\nenabled = false\n");
        let check = check_pm_guard(home.path());
        assert_eq!(check.name, NAME);
        assert_eq!(check.status, CheckStatus::Warn, "{}", check.message);
        assert!(
            check
                .message
                .contains("pm-guard disabled by [pm_guard] enabled = false"),
            "{}",
            check.message
        );
        assert!(check.message.contains("next launch"), "{}", check.message);
    }

    /// #13183 AC3: each key that is off warns, naming every check it lifts.
    #[test]
    fn a_rule_key_off_warns_naming_each_check_13183() {
        for key in guard_policy::rule_keys() {
            let home = home_with(&format!("[pm_guard.rules]\n{key} = false\n"));
            let check = check_pm_guard(home.path());
            assert_eq!(check.status, CheckStatus::Warn, "{}", check.message);
            assert!(
                check.message.contains("pm-guard enabled"),
                "{}",
                check.message
            );
            assert!(
                check
                    .message
                    .contains(&format!("[pm_guard.rules] {key} = false")),
                "{}",
                check.message
            );
            for p in guard_policy::POLICIES {
                if p.rule_key.is_some_and(|k| k.key == key) {
                    assert!(check.message.contains(p.id), "{}", check.message);
                    assert!(check.message.contains(p.rule), "{}", check.message);
                }
            }
            let on = home_with(&format!("[pm_guard.rules]\n{key} = true\n"));
            assert_eq!(check_pm_guard(on.path()).status, CheckStatus::Ok);
        }
        // #13183 narrowing: the row says the credential print stays on.
        let key = guard_policy::rule_keys()[0];
        let home = home_with(&format!("[pm_guard.rules]\n{key} = false\n"));
        assert!(
            check_pm_guard(home.path())
                .message
                .contains("Still on: credential print")
        );
    }

    /// #13183 AC3: a key no entry declares is named, and the row warns.
    #[test]
    fn an_unknown_rule_key_is_named_13183() {
        let home = home_with("[pm_guard.rules]\nno_such_rule = false\n");
        let check = check_pm_guard(home.path());
        assert_eq!(check.status, CheckStatus::Warn, "{}", check.message);
        assert!(
            check.message.contains("ignored: no_such_rule"),
            "{}",
            check.message
        );
    }

    /// #13183 Fail-Open Check: a non-boolean key fails the parse, so the file
    /// loads as the default and the row reports the guard on.
    #[test]
    fn a_malformed_rule_key_reports_the_guard_enabled_13183() {
        let key = guard_policy::rule_keys()[0];
        let home = home_with(&format!("[pm_guard.rules]\n{key} = \"off\"\n"));
        assert_eq!(check_pm_guard(home.path()).status, CheckStatus::Ok);
    }

    /// #9018 Fail-Open Check: a config the loader cannot parse reads as
    /// guarded, so the row must not claim the guard is off.
    #[test]
    fn a_malformed_config_reports_the_guard_enabled() {
        let home = home_with("[pm_guard\nenabled = false\n");
        let check = check_pm_guard(home.path());
        assert_eq!(check.status, CheckStatus::Ok, "{}", check.message);
    }
}
