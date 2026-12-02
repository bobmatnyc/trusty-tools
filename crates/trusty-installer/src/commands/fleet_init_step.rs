//! `tctl install`: set up the Architect once trusty-mpm has landed (#12443).
//!
//! Why: owner ruling 2026-12-02 — the installer does all deterministic
//! installation, and the Architect handles configuration that needs judgment.
//! Before this step a fresh install never ran `tm install` or `tm fleet init`,
//! so the operator had to know both commands before `tm architect` worked.
//! What: after the content step, when trusty-mpm was placed, runs the placed
//! `tm install` and then `tm fleet init --no-launch` through a
//! [`CommandRunner`]. It never launches a session: the handoff is the
//! `tm architect` that `install.sh` prints. Each command gives one report line
//! naming what it wrote. A recorded Architect elsewhere is a WARN, not a
//! failure. A failure keeps the binaries and names the one command to retry.
//! The step follows the content step's gate: it runs only when this run placed
//! trusty-mpm, and `--dry-run` reports it ([`dry_run_command`]) instead.
//! Test: `fleet_init_step_tests.rs`, and the report folding in `install_tests.rs`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Serialize;

use super::content_step::{last_line, tm_beside, CommandRunner, ContentStepOutcome, MPM_CRATE};
use super::progress_ui::narrator;

/// The arguments of the first command: `tm install`.
pub const TM_INSTALL_ARGS: [&str; 1] = ["install"];

/// The arguments of the second command. `--no-launch` is fixed: the installer
/// never starts a session (#12443).
pub const FLEET_INIT_ARGS: [&str; 3] = ["fleet", "init", "--no-launch"];

/// The retry when `tm install` failed: both commands, in order.
pub const RETRY_FROM_INSTALL: &str = "tm install && tm fleet init --no-launch";

/// The retry when `tm fleet init --no-launch` failed.
pub const RETRY_FROM_FLEET: &str = "tm fleet init --no-launch";

/// The retry when the content step failed and this step did not run.
pub const RETRY_FROM_CONTENT: &str = "tm content update && tm install && tm fleet init --no-launch";

/// How long one setup command may run. `tm install` may `cargo install`
/// trusty-browser, which tm itself bounds at 10 minutes.
pub const SETUP_DEADLINE: Duration = Duration::from_secs(20 * 60);

/// The prefix of every report line this step prints.
pub const LINE_PREFIX: &str = "architect setup:";

/// What `tm fleet init` prints when an Architect is already recorded or running
/// elsewhere (`refuse_second_architect`, `resolve_dir`).
const EXISTING_ARCHITECT: [&str; 3] = [
    "an Architect is already set up at",
    "there is one Architect per user",
    "records more than one Architect",
];

/// What `tm fleet init` prints when a re-run found every step done.
const NOTHING_CHANGED: &str = "Nothing changed";

/// How one setup command ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SetupStatus {
    /// The command ran and wrote something.
    Done,
    /// The command ran and found everything already set up.
    Unchanged,
    /// An Architect is already recorded elsewhere; nothing changed.
    Warn,
    /// The command failed.
    Failed,
    /// The command did not run because an earlier step failed.
    NotRun,
}

/// One command's report line.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SetupLine {
    /// The command, by the placed `tm`'s path.
    pub command: String,
    /// How it ended.
    pub status: SetupStatus,
    /// The one line printed for it.
    pub line: String,
}

/// The step's result, in the `--json` report.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ArchitectSetupOutcome {
    /// Whether the install may exit 0 over this step. A WARN keeps it `true`.
    pub ok: bool,
    /// One line per command that ran, or one `NotRun` line.
    pub lines: Vec<SetupLine>,
    /// The one command to retry, when `ok` is `false`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry: Option<String>,
}

/// The commands `--dry-run` reports, or `None` without trusty-mpm.
///
/// Test: `dry_run_names_both_commands_and_runs_nothing`.
pub fn dry_run_command<'a>(
    mut selected: impl Iterator<Item = &'a str>,
    install_dir: &Path,
) -> Option<String> {
    selected.any(|name| name == MPM_CRATE).then(|| {
        let tm = install_dir.join("tm");
        format!(
            "{} && {}",
            command_line(&tm, &TM_INSTALL_ARGS),
            command_line(&tm, &FLEET_INIT_ARGS)
        )
    })
}

/// `program` and `args` as one shell-style line.
fn command_line(program: &Path, args: &[&str]) -> String {
    format!("{} {}", program.display(), args.join(" "))
}

/// Runs `tm install`, then `tm fleet init --no-launch`, when trusty-mpm is
/// among `placed`.
///
/// Why: see the module doc.
/// What: `None` when trusty-mpm was not placed. When `content` failed, runs
/// nothing and returns one `NotRun` line naming [`RETRY_FROM_CONTENT`].
/// Otherwise runs the placed `tm` (never a PATH lookup) through `runner`:
/// `tm install` first; its failure stops the step and names
/// [`RETRY_FROM_INSTALL`]. Then `tm fleet init --no-launch`: a recorded
/// Architect is a WARN and `ok`; another failure names [`RETRY_FROM_FLEET`].
/// Narrates each line. Never panics.
/// Test: `fleet_init_step_tests.rs`.
pub fn run_if_mpm_placed(
    placed: &[(String, PathBuf)],
    content: Option<&ContentStepOutcome>,
    runner: &dyn CommandRunner,
    json: bool,
) -> Option<ArchitectSetupOutcome> {
    let (_, placed_mpm) = placed.iter().find(|(name, _)| name == MPM_CRATE)?;
    let tm = tm_beside(placed_mpm);
    if content.is_some_and(|c| !c.ok) {
        let not_run = SetupLine {
            command: command_line(&tm, &TM_INSTALL_ARGS),
            status: SetupStatus::NotRun,
            line: format!(
                "{LINE_PREFIX} not run, because the content step failed; the binaries are \
                 installed — retry with `{RETRY_FROM_CONTENT}`"
            ),
        };
        return Some(finish(vec![not_run], Some(RETRY_FROM_CONTENT), json));
    }
    let install = run_tm_install(&tm, runner);
    if install.status == SetupStatus::Failed {
        return Some(finish(vec![install], Some(RETRY_FROM_INSTALL), json));
    }
    let init = run_fleet_init(&tm, runner);
    let retry = (init.status == SetupStatus::Failed).then_some(RETRY_FROM_FLEET);
    Some(finish(vec![install, init], retry, json))
}

/// Narrates each line at its level and builds the outcome; `ok` is "no retry".
fn finish(lines: Vec<SetupLine>, retry: Option<&str>, json: bool) -> ArchitectSetupOutcome {
    let narr = narrator(json);
    for l in &lines {
        let _ = match l.status {
            SetupStatus::Done | SetupStatus::Unchanged => narr.info(&l.line),
            SetupStatus::Warn => narr.warn(&l.line),
            SetupStatus::Failed | SetupStatus::NotRun => narr.error(&l.line),
        };
    }
    ArchitectSetupOutcome {
        ok: retry.is_none(),
        lines,
        retry: retry.map(str::to_owned),
    }
}

/// Runs `tm install`; `Done` names what it wrote, `Failed` names the retry.
fn run_tm_install(tm: &Path, runner: &dyn CommandRunner) -> SetupLine {
    let command = command_line(tm, &TM_INSTALL_ARGS);
    let (status, line) = match runner.run(tm, &TM_INSTALL_ARGS) {
        Ok(out) if out.success => (
            SetupStatus::Done,
            format!(
                "{LINE_PREFIX} `{command}` wrote tm's Claude Code hooks, MCP server entries, \
                 agents and skills"
            ),
        ),
        other => (
            SetupStatus::Failed,
            failed_line(&command, other, RETRY_FROM_INSTALL),
        ),
    };
    SetupLine {
        command,
        status,
        line,
    }
}

/// Runs `tm fleet init --no-launch`: `Done`, `Unchanged` on a re-run, `Warn`
/// for an Architect recorded elsewhere, else `Failed`.
fn run_fleet_init(tm: &Path, runner: &dyn CommandRunner) -> SetupLine {
    let command = command_line(tm, &FLEET_INIT_ARGS);
    let (status, line) = match runner.run(tm, &FLEET_INIT_ARGS) {
        Ok(out) if out.success => {
            let at = project_dir(&out.stdout)
                .map(|dir| format!(" at {dir}"))
                .unwrap_or_default();
            if out.stdout.contains(NOTHING_CHANGED) {
                (
                    SetupStatus::Unchanged,
                    format!(
                        "{LINE_PREFIX} `{command}` changed nothing; the Architect project{at} \
                         is already set up"
                    ),
                )
            } else {
                (
                    SetupStatus::Done,
                    format!(
                        "{LINE_PREFIX} `{command}` wrote the Architect project{at} (git repo, \
                         supervisor profile, fleet files); session not launched"
                    ),
                )
            }
        }
        Ok(out) => match existing_architect(&out.stderr)
            .or_else(|| existing_architect(&out.stdout))
            .map(str::to_owned)
        {
            Some(why) => (
                SetupStatus::Warn,
                format!("{LINE_PREFIX} WARN `{command}` changed nothing: {why}"),
            ),
            None => (
                SetupStatus::Failed,
                failed_line(&command, Ok(out), RETRY_FROM_FLEET),
            ),
        },
        Err(e) => (
            SetupStatus::Failed,
            failed_line(&command, Err(e), RETRY_FROM_FLEET),
        ),
    };
    SetupLine {
        command,
        status,
        line,
    }
}

/// The report line of a command that failed or could not start.
fn failed_line(
    command: &str,
    run: std::io::Result<super::content_step::RunOutput>,
    retry: &str,
) -> String {
    let why = match run {
        Ok(out) => {
            let code = out
                .code
                .map_or_else(|| "a signal".to_owned(), |c| format!("code {c}"));
            let last = last_line(&out.stderr)
                .or_else(|| last_line(&out.stdout))
                .unwrap_or("no output");
            format!("`{command}` exited with {code}: {last}")
        }
        Err(e) => format!("could not run `{command}`: {e}"),
    };
    format!("{LINE_PREFIX} {why}; the binaries are installed — retry with `{retry}`")
}

/// The line of `text` saying an Architect already exists, without `Error: `.
fn existing_architect(text: &str) -> Option<&str> {
    text.lines()
        .map(str::trim)
        .find(|l| EXISTING_ARCHITECT.iter().any(|m| l.contains(m)))
        .map(|l| l.strip_prefix("Error: ").unwrap_or(l))
}

/// The project directory `tm fleet init` reported on its first step line.
fn project_dir(stdout: &str) -> Option<&str> {
    stdout
        .lines()
        .find_map(|l| {
            l.split_once("project directory ")
                .map(|(_, dir)| dir.trim())
        })
        .filter(|dir| !dir.is_empty())
}

#[cfg(test)]
#[path = "fleet_init_step_tests.rs"]
mod tests;
