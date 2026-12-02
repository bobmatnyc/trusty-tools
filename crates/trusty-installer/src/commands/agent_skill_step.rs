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
//! code and never rolls back a binary. The child runs with [`DEPLOY_ENV`], so
//! tm skips its browser/computer MCP auto-setup (a `cargo install` source
//! build); the tail prints [`browser_opt_in_line`] instead.
//! Test: `agent_skill_step_tests.rs`, and the report folding in
//! `install_tests.rs`.

use std::path::{Path, PathBuf};

use super::content_step::{last_line, tm_beside, CommandRunner, ContentStepOutcome, MPM_CRATE};
use super::progress_ui::narrator;

/// The command an operator runs when the deploy step fails or was skipped.
pub const REMEDY: &str = "tm install";

/// The arguments the step passes to `tm`.
pub const DEPLOY_ARGS: [&str; 1] = ["install"];

/// The label every report line of this step carries.
pub const LABEL: &str = "agents and skills";

/// The variable that makes `tm install` skip its MCP auto-setup (tm's
/// `auto_setup::run_and_print`; documented in
/// `docs/reference/environment-variables.md`).
pub const SKIP_MCP_AUTO_SETUP_ENV: &str = "TM_SKIP_MCP_AUTO_SETUP";

/// The child environment the deploy runs with (#12488): a prebuilt install
/// never carries tm's `cargo install trusty-browser` source build.
pub const DEPLOY_ENV: [(&str, &str); 1] = [(SKIP_MCP_AUTO_SETUP_ENV, "1")];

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
        // #12488: the skip variable reaches this child only.
        match runner.run_env(&tm, &DEPLOY_ARGS, &DEPLOY_ENV) {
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
        let _ = narr.info(&browser_opt_in_line(&tm));
    } else {
        let _ = narr.error(&format!("{LABEL}: {}", outcome.detail));
    }
    Some(outcome)
}

/// `TM_SKIP_MCP_AUTO_SETUP=1 <tm> install`, as reported.
fn command_line(tm: &Path) -> String {
    let env: Vec<String> = DEPLOY_ENV.iter().map(|(k, v)| format!("{k}={v}")).collect();
    format!(
        "{} {} {}",
        env.join(" "),
        tm.display(),
        DEPLOY_ARGS.join(" ")
    )
}

/// The one tail line naming the browser MCP as a separate opt-in (#12488).
///
/// Why: the deploy skips tm's MCP auto-setup, so the operator needs the
/// command that runs it.
/// What: names `<tm> install` with the skip variable unset — the only tm
/// entry point that runs `auto_setup::run_and_print` outside `tm fleet init`.
/// Test: `the_browser_opt_in_line_names_tm_install_12488`.
pub fn browser_opt_in_line(tm: &Path) -> String {
    format!(
        "browser MCP: not set up (a separate opt-in that builds trusty-browser from source); \
         to set it up, run `{} {}`",
        tm.display(),
        DEPLOY_ARGS.join(" ")
    )
}

#[cfg(test)]
#[path = "agent_skill_step_tests.rs"]
mod tests;
