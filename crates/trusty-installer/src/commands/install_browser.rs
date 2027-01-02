//! The browser's part of one `tctl install` run (#14979).
//!
//! Why: `install.rs` is near the SLOC cap; what the run knows about the
//! browser, and what it does with that at its end, is one concern.
//! What: [`caller`] reads the typed names, [`preview`] is the `--dry-run` line,
//! and [`Chrome`] carries the installed browser to `browser_setup::finish`.
//! Test: `install_browser_tests.rs`.

use std::path::PathBuf;

use super::install_report::InstallReport;
use crate::commands::browser_service::{Caller, MEMBER};
use crate::commands::browser_setup::{self, Ending};
use crate::commands::content_step::ProcessRunner;
use crate::commands::deployment_record::Placement;
use crate::commands::stack::broker::is_broker_name;

/// Whether one of the names the person typed is the browser.
///
/// Test: `only_a_typed_name_asks_for_the_browser`.
pub(super) fn caller(typed: &[String]) -> Caller {
    if typed.iter().any(|name| is_broker_name(name)) {
        Caller::NamedInstall
    } else {
        Caller::BareInstall
    }
}

/// The `--dry-run` line of a named browser install.
pub(super) fn preview(caller: Caller, service_enabled: bool, json: bool) {
    let named = caller == Caller::NamedInstall && service_enabled && !json;
    if named && cfg!(target_os = "macos") {
        eprintln!(
            "tctl install: {MEMBER}: would start its broker, then open `{MEMBER} setup` in a \
             terminal (not run)"
        );
    }
}

/// The browser as this run leaves it; `None` when the run did not select it.
pub(super) struct Chrome(Option<Browser>);

struct Browser {
    exe: PathBuf,
    ready: bool,
    named: bool,
}

impl Chrome {
    /// Read the browser's row, and record the command for `--json`.
    ///
    /// What: nothing off macOS or without a browser row. `ready` needs an
    /// install and a broker step that did not fail. Only then does the report
    /// carry the command; `all_ok` is not touched, because a browser that is
    /// not connected is not a failed install.
    /// Test: `a_ready_browser_puts_the_command_in_the_report`,
    /// `a_failed_browser_is_not_ready`, `linux_has_no_browser_part`.
    pub(super) fn of(report: &mut InstallReport, placed: &[Placement], caller: Caller) -> Self {
        Self::on(cfg!(target_os = "macos"), report, placed, caller)
    }

    fn on(macos: bool, report: &mut InstallReport, placed: &[Placement], caller: Caller) -> Self {
        let Some(row) = report.members.iter().find(|m| macos && m.member == MEMBER) else {
            return Self(None);
        };
        let exe = placed.iter().find(|p| p.crate_name == MEMBER);
        let ready = row.ok && row.service_ok && exe.is_some();
        report.connect_browser = ready.then_some(browser_setup::ENTRY);
        Self(Some(Browser {
            exe: exe.map(|p| p.path.clone()).unwrap_or_default(),
            ready,
            named: caller == Caller::NamedInstall,
        }))
    }

    /// The last act of the run; returns its exit code.
    ///
    /// What: `browser_setup::finish` over the real programs. Under `--json` the
    /// lines stay out: the report holds the command, and its reader is a program.
    /// Test: `browser_setup_tests.rs`; a run without the browser keeps its code
    /// in `linux_has_no_browser_part`.
    pub(super) fn finish(self, yes: bool, json: bool, service_enabled: bool, code: i32) -> i32 {
        let Some(browser) = self.0 else {
            return code;
        };
        if json {
            return code;
        }
        let end = Ending {
            named: browser.named,
            attended: browser_setup::attended(yes, json),
            service_enabled,
            ready: browser.ready,
            code,
        };
        browser_setup::finish(
            &browser.exe,
            end,
            |exe| browser_setup::support(exe, &ProcessRunner::probe()),
            browser_setup::on_terminal,
            &mut |line| eprintln!("{line}"),
        )
    }
}

#[cfg(test)]
#[path = "install_browser_tests.rs"]
mod tests;
