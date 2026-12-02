//! `tctl install`: deploy tm's agents and skills once its content is fetched
//! (#12488).
//!
//! Why: the install tail ran only `tm content update`, so after a fresh
//! `tctl install` the tm-managed agent and skill tiers were empty and `tm
//! doctor` failed its agents, skills, skill_source and deployment rows, each
//! naming `tm install` as the fix.
//! What: runs the just-placed `tm install` (by its resolved path, never a PATH
//! lookup) through the content step's [`CommandRunner`] seam. That verb is tm's
//! own deploy path, so tctl copies no file itself. `tm install` reads the
//! content `tm content update` fetched, so a failed content step skips the run
//! and reports the step failed, naming [`REMEDY`]. A failure flips the exit
//! code and never rolls back a binary.
//! Test: `agent_skill_step_tests.rs`, and the report folding in
//! `install_tests.rs`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use super::content_step::{
    last_line, tm_beside, CommandRunner, ContentStepOutcome, ProcessRunner, MPM_CRATE,
};
use super::progress_ui::narrator;

/// The command an operator runs when the deploy step fails or was skipped.
pub const REMEDY: &str = "tm install";

/// The arguments the step passes to `tm`.
pub const DEPLOY_ARGS: [&str; 1] = ["install"];

/// The label every report line of this step carries.
pub const LABEL: &str = "agents and skills";

/// tm's own bound on one `cargo install` in `tm install`'s auto-setup
/// (`auto_setup::INSTALL_TIMEOUT` in trusty-mpm).
pub const TM_CARGO_INSTALL_BOUND: Duration = Duration::from_secs(600);

/// How many `cargo install` runs tm's auto-setup can make in one `tm install`
/// (its `SERVERS` list).
pub const TM_CARGO_INSTALLS: u32 = 2;

/// How long `tm install` may run before tctl kills it.
///
/// Why: #12488 review — under the 300 s fetch deadline tctl killed `tm` while
/// its auto-setup `cargo install` ran in its own process group, orphaning cargo
/// and reporting a failed deploy that had already landed.
/// What: every tm cargo-install bound back to back plus 300 s for the rest of
/// `tm install`, so tm's own bound fires and reaps cargo before this one.
/// Test: `the_deploy_deadline_outlasts_tms_own_cargo_bounds_12488`.
pub const DEPLOY_DEADLINE: Duration =
    Duration::from_secs(TM_CARGO_INSTALL_BOUND.as_secs() * TM_CARGO_INSTALLS as u64 + 300);

/// The production runner for `tm install`, bounded by [`DEPLOY_DEADLINE`].
pub const fn deploy_runner() -> ProcessRunner {
    ProcessRunner::with_deadline(DEPLOY_DEADLINE)
}

/// The command `--dry-run` reports for `selected` crates, or `None` when
/// trusty-mpm is not among them.
///
/// Test: `dry_run_reports_the_agent_skill_deploy_without_running_it_12488`.
pub fn dry_run_command<'a>(
    mut selected: impl Iterator<Item = &'a str>,
    install_dir: &Path,
) -> Option<String> {
    selected
        .any(|name| name == MPM_CRATE)
        .then(|| command_line(&install_dir.join("tm")))
}

/// Runs `tm install` when trusty-mpm is among `placed`, after the content step.
///
/// Why: see the module doc; the subprocess is the just-placed binary so a
/// stale `tm` earlier on PATH cannot answer for it.
/// What: `None` when trusty-mpm was not placed. When `content` failed, returns
/// a failed outcome without running anything: `tm install` would fail on the
/// same missing content, and the operator needs the next command. Otherwise
/// runs `tm install` through `runner` and narrates the result. Never panics; a
/// runner that cannot start the program is a failed outcome like any other.
/// Test: `install_deploys_agents_and_skills_after_tm_lands_12488`,
/// `a_failed_agent_skill_deploy_keeps_the_install_and_exits_non_zero_12488`,
/// `a_failed_content_step_skips_the_deploy_and_names_tm_install_12488`,
/// `a_deploy_past_its_deadline_names_tm_install_12488`.
pub fn run_after_content(
    placed: &[(String, PathBuf)],
    content: Option<&ContentStepOutcome>,
    runner: &dyn CommandRunner,
    json: bool,
) -> Option<ContentStepOutcome> {
    let (_, placed_mpm) = placed.iter().find(|(name, _)| name == MPM_CRATE)?;
    let tm = tm_beside(placed_mpm);
    let command = command_line(&tm);
    let failed = |why: String| ContentStepOutcome {
        ok: false,
        command: command.clone(),
        detail: format!(
            "{why}; the binaries are installed, but tm has no agents or skills \
             deployed — run `{REMEDY}`"
        ),
    };
    let narr = narrator(json);
    let outcome = if content.is_some_and(|c| !c.ok) {
        failed("not run, because a content step failed (see the content line)".to_owned())
    } else {
        let _ = narr.info(&format!("deploying tm's {LABEL}: {command}"));
        match runner.run(&tm, &DEPLOY_ARGS) {
            Ok(out) if out.success => ContentStepOutcome {
                ok: true,
                command: command.clone(),
                detail: last_line(&out.stdout).unwrap_or("deployed").to_owned(),
            },
            Ok(out) => {
                let code = out
                    .code
                    .map_or_else(|| "a signal".to_owned(), |c| format!("code {c}"));
                let why = last_line(&out.stderr)
                    .or_else(|| last_line(&out.stdout))
                    .unwrap_or("no output");
                failed(format!("`{command}` exited with {code}: {why}"))
            }
            // #12488: a deadline kill is not a failure to start.
            Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {
                failed(format!("`{command}` {e}"))
            }
            Err(e) => failed(format!("could not run `{command}`: {e}")),
        }
    };
    if outcome.ok {
        let _ = narr.info(&format!("{LABEL}: {}", outcome.detail));
    } else {
        let _ = narr.error(&format!("{LABEL}: {}", outcome.detail));
    }
    Some(outcome)
}

/// `<tm> install`, as reported.
fn command_line(tm: &Path) -> String {
    format!("{} {}", tm.display(), DEPLOY_ARGS.join(" "))
}

#[cfg(test)]
#[path = "agent_skill_step_tests.rs"]
mod tests;
