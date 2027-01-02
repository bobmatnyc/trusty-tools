//! `tctl upgrade`: finish an upgrade that stopped before the broker restart
//! (#14979).
//!
//! Why: a run that stopped after it placed trusty-browser left the old broker
//! running. The next `tctl upgrade` has no candidate for it, so no member step
//! ran and the old broker stayed.
//! What: [`repair`] runs after the candidates. It signs and checks the
//! installed browser through the same gate as a real upgrade, with "nothing
//! placed", so `browser_service::restart_broker` restarts an old broker only.
//! Test: `upgrade_browser_tests.rs`.

use super::{Signer, UpgradeOutcome, UpgradeReport};
use crate::commands::browser_service::{self, Caller, Step, MEMBER};
use crate::commands::plist_label::plist_path_for;
use crate::commands::progress_ui::narrator;
use crate::commands::stable_set::StableMember;

/// Whether this run owes the unchanged browser a look at its broker.
///
/// What: only a run that applied something or had nothing to do; a declined,
/// unconfirmed or unchecked run changes nothing. The browser must be in scope
/// and must not have had its own row.
/// Test: `only_a_run_that_may_change_things_looks_at_the_broker`.
fn owed(report: &UpgradeReport, selected: &[StableMember]) -> bool {
    matches!(report.status, "applied" | "nothing_to_do")
        && selected.iter().any(|m| m.crate_name == MEMBER)
        && !report.members.iter().any(|m| m.member == MEMBER)
}

/// Put `step` into the report when it failed.
///
/// What: a failed step adds a failed browser row, which makes the run `applied`
/// and not clean, so it exits 2 and the summary prints the line; a good step
/// changes nothing.
/// Test: `a_broker_that_stays_old_makes_the_upgrade_fail`.
fn fold(mut report: UpgradeReport, step: Step) -> UpgradeReport {
    if step.ok {
        return report;
    }
    report.status = "applied";
    report.all_ok = false;
    report.members.push(UpgradeOutcome {
        member: MEMBER.to_owned(),
        ok: false,
        detail: step.line,
        shadow_ok: true,
        shadow_detail: String::new(),
        service_ok: true,
        service_detail: String::new(),
        installed: None,
        applied: None,
        size_bytes: 0,
    });
    report
}

/// Check the broker of a browser this run did not upgrade.
///
/// What: nothing off macOS, without the installed binary or without the
/// service. A failed sign restarts nothing and is the failed step.
/// Test: [`owed`] and [`fold`] are tested; the step itself reaches `codesign`
/// and the real browser, so no unit test calls this.
pub(super) fn repair(
    report: UpgradeReport,
    selected: &[StableMember],
    json: bool,
) -> UpgradeReport {
    let exe = crate::download::install_dir_or_fallback().join(MEMBER);
    let service = plist_path_for(MEMBER).is_some_and(|p| p.exists());
    if !cfg!(target_os = "macos") || !service || !exe.is_file() || !owed(&report, selected) {
        return report;
    }
    let binaries = trusty_common::bin_resolve::installed_binaries(MEMBER);
    let step = Signer::probe()
        .sign_then_start_attested(&exe, &binaries, |signing| {
            browser_service::restart_broker(&exe, false, signing, Caller::Upgrade)
        })
        .unwrap_or_else(|why| Step {
            ok: false,
            line: format!("{MEMBER}: {why}; its broker was not checked"),
        });
    // The summary prints a failed line.
    if step.ok && !step.line.is_empty() {
        let _ = narrator(json).info(&step.line);
    }
    fold(report, step)
}

#[cfg(test)]
#[path = "upgrade_browser_tests.rs"]
mod tests;
