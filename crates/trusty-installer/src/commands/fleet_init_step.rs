//! `tctl install`: set up the Architect once trusty-mpm has landed (#12443).
//!
//! Why: the installer does every deterministic setup step; the Architect does
//! configuration that needs judgment (#12443, ADR 0078).
//! Before this step a fresh install never ran `tm install` or `tm fleet init`,
//! so the operator had to know both commands before `tm architect` worked.
//! What: after the content step, when trusty-mpm was placed, runs the placed
//! `tm install` and then `tm fleet init --no-launch` through a
//! [`CommandRunner`]. It never launches a session: the handoff is the
//! `tm architect` that `install.sh` prints. Each command gets one line as it
//! starts and one report line when it ends. An Architect that exists or runs
//! elsewhere is a WARN. A failed trusty-browser part does not stop fleet init,
//! but it fails the step and names its own retry unless fleet init rebuilt the
//! browser. Any other failure keeps the binaries and names the one command to
//! retry. `--no-service` skips the step and names the command.
//! The step follows the content step's gate: it runs only when this run placed
//! trusty-mpm, and `--dry-run` reports it ([`dry_run_command`]) instead.
//! Test: `fleet_init_step_tests.rs`, and the report folding in `install_tests.rs`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Serialize;

use super::content_step::{
    last_line, tm_beside, CommandRunner, ContentStepOutcome, RunOutput, MPM_CRATE,
};
use super::progress_ui::narrator;
use super::service_bootstrap::NO_SERVICE_ENV;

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

/// The retry when `tm install` could not build trusty-browser.
/// #13504: only the opt-in flag builds it.
pub const RETRY_BROWSER_BUILD: &str = "tm install --install-mcp-servers";

/// The retry after the person repaired a broken Claude Code config. #14991: no
/// opt-in flag, so it reads the file again and connects nothing.
pub const RETRY_AFTER_CONFIG: &str = "tm install";

/// The retry when `tm` built trusty-browser but could not sign it.
pub const RETRY_BROWSER_SIGN: &str = "tctl sign trusty-browser";

/// How long one setup command may run. An older `tm install` may `cargo
/// install` trusty-browser, which tm itself bounds at 10 minutes.
pub const SETUP_DEADLINE: Duration = Duration::from_secs(20 * 60);

/// The prefix of every report line this step prints.
pub const LINE_PREFIX: &str = "architect setup:";

/// What `tm fleet init` prints when an Architect already exists or runs
/// elsewhere (`refuse_second_architect`). #12443 critic MEDIUM: never
/// `resolve_dir`'s "records more than one Architect"; that is a broken config,
/// so a failure.
const EXISTING_ARCHITECT: [&str; 2] = [
    "an Architect is already set up at",
    "there is one Architect per user",
];

/// The prefix of tm's auto-setup row for trusty-browser
/// (`auto_setup::report_lines`). #12443: pinned by trusty-mpm's
/// `tctl_matches_the_browser_failure_text`.
const BROWSER_ROW: &str = "trusty-browser-mcp: ";

/// What a [`BROWSER_ROW`] says when the build or the registration failed.
const BROWSER_ROW_FAILED: [&str; 2] = ["skipped: ", "registration FAILED"];

/// What a skipped [`BROWSER_ROW`] says when the host has no cargo
/// (`auto_setup`'s `Install::Missing`). #12894: a skip, not a failure.
const BROWSER_ROW_NO_CARGO: [&str; 2] = ["no `cargo` on PATH", "no cargo on PATH"];

/// What a skipped [`BROWSER_ROW`] says when tm built nothing because nobody
/// asked (#13504: `tm install` without `--install-mcp-servers`, or
/// `tm fleet init --no-launch`). A skip, not a failure. Pinned by trusty-mpm's
/// `tm_install_runs_cargo_install_only_with_the_flag_13504`.
const BROWSER_ROW_OPT_IN: &str = "skipped: cargo install not run";

/// What a [`BROWSER_ROW`] says when this run built the browser
/// (`Install::Installed`); tm signs only such a browser.
const BROWSER_ROW_REBUILT: &str = "installed now";

/// The error tm returns when it built trusty-browser but could not sign it
/// (`auto_setup::run_with`). tm returns it last, after every other part of
/// the command succeeded.
const BROWSER_NOT_SIGNED: &str = "trusty-browser was installed but not signed";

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
    /// The step was skipped on purpose (`--no-service`); not a failure.
    Skipped,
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
/// What: `None` when trusty-mpm was not placed. With `service_enabled` false
/// (`--no-service` / `TCTL_NO_SERVICE_BOOTSTRAP`), runs nothing and returns one
/// `Skipped` line naming [`RETRY_FROM_INSTALL`]; that is `ok`. When `content`
/// failed, runs nothing and returns one `NotRun` line naming
/// [`RETRY_FROM_CONTENT`]. Otherwise runs the placed `tm` (never a PATH lookup)
/// through `runner`, announcing each command before it starts: `tm install`
/// first; its failure stops the step and names [`RETRY_FROM_INSTALL`]. Then
/// `tm fleet init --no-launch`: an Architect that exists or runs elsewhere is a
/// WARN and `ok`; another failure names [`RETRY_FROM_FLEET`]. A failed
/// trusty-browser part of either command is a `Failed` line naming its own
/// retry, and is not `ok`, unless fleet init's own row shows it rebuilt the
/// browser; fleet init's failure is named before `tm install`'s (#12443 ruling
/// 05:00Z). A browser part tm skipped for want of cargo is a `Skipped` info
/// line and stays `ok` (#12894), as is one tm skipped because the build was
/// not asked for (#13504). Never panics.
/// Test: `fleet_init_step_tests.rs`,
/// `no_cargo_skips_the_browser_as_info_and_keeps_the_step_ok_12894`,
/// `an_opt_in_browser_skip_keeps_the_step_ok_and_names_the_flag_13504`,
/// `browser_retries_name_the_opt_in_flag_and_a_build_failure_still_fails_13504`.
pub fn run_if_mpm_placed(
    placed: &[(String, PathBuf)],
    content: Option<&ContentStepOutcome>,
    runner: &dyn CommandRunner,
    service_enabled: bool,
    json: bool,
) -> Option<ArchitectSetupOutcome> {
    let narr = narrator(json);
    let mut emit = |level: Level, line: &str| {
        let _ = match level {
            Level::Info => narr.info(line),
            Level::Warn => narr.warn(line),
            Level::Error => narr.error(line),
        };
    };
    run_step(placed, content, runner, service_enabled, &mut emit)
}

/// How loud one narrated line is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Level {
    Info,
    Warn,
    Error,
}

/// [`run_if_mpm_placed`] with the narration sink as a seam, so a test can see
/// the order of the lines.
///
/// Test: `each_command_is_announced_before_it_runs`.
pub(crate) fn run_step(
    placed: &[(String, PathBuf)],
    content: Option<&ContentStepOutcome>,
    runner: &dyn CommandRunner,
    service_enabled: bool,
    emit: &mut dyn FnMut(Level, &str),
) -> Option<ArchitectSetupOutcome> {
    let (_, placed_mpm) = placed.iter().find(|(name, _)| name == MPM_CRATE)?;
    let tm = tm_beside(placed_mpm);
    let install_cmd = command_line(&tm, &TM_INSTALL_ARGS);
    // #12443 ruling 03:43Z: the service opt-out skips the step; not a failure.
    if !service_enabled {
        let skipped = SetupLine {
            command: install_cmd,
            status: SetupStatus::Skipped,
            line: format!(
                "{LINE_PREFIX} skipped (--no-service / {NO_SERVICE_ENV}); set the Architect up \
                 later with `{RETRY_FROM_INSTALL}`"
            ),
        };
        say(&skipped, emit);
        return Some(finish(vec![skipped], None));
    }
    if content.is_some_and(|c| !c.ok) {
        let not_run = SetupLine {
            command: install_cmd,
            status: SetupStatus::NotRun,
            line: format!(
                "{LINE_PREFIX} not run, because the content step failed; the binaries are \
                 installed — retry with `{RETRY_FROM_CONTENT}`"
            ),
        };
        say(&not_run, emit);
        return Some(finish(vec![not_run], Some(RETRY_FROM_CONTENT)));
    }
    let (install, install_browser) = run_tm_install(&tm, runner, emit);
    if install.status == SetupStatus::Failed {
        return Some(finish(vec![install], Some(RETRY_FROM_INSTALL)));
    }
    let (init, init_browser) = run_fleet_init(&tm, runner, emit);
    // #12443 ruling 05:00Z: a browser failure from either run stands unless
    // fleet init rebuilt the browser itself; fleet init's own failure wins.
    // #12894: a no-cargo skip ranks below every failure, so it never hides one.
    // #13504: an opt-in skip ranks with the no-cargo skip.
    let part = match (init_browser, install_browser) {
        (Browser::Failed(why, again), _) => Some((why, Some(again), &init.command)),
        (Browser::Rebuilt, _) => None,
        (_, Browser::Failed(why, again)) => Some((why, Some(again), &install.command)),
        (Browser::NoCargo(why) | Browser::OptIn(why), _) => Some((why, None, &init.command)),
        (_, Browser::NoCargo(why) | Browser::OptIn(why)) => Some((why, None, &install.command)),
        _ => None,
    };
    let browser = part.map(|(why, again, from)| browser_line(why, again, from));
    let retry = match (&init.status, &browser) {
        (SetupStatus::Failed, _) => Some(RETRY_FROM_FLEET),
        (_, Some((_, again))) => *again,
        _ => None,
    };
    let mut lines = vec![install, init];
    if let Some((line, _)) = browser {
        say(&line, emit);
        lines.push(line);
    }
    Some(finish(lines, retry))
}

/// The report line for the browser part, and its retry when it failed.
///
/// What: with a retry, a `Failed` line naming it, and for a broken config the
/// file to repair (#14991); without one (#12894, no
/// cargo on PATH), a `Skipped` line, which [`say`] prints as info and
/// [`finish`] does not count against `ok`.
fn browser_line(
    why: String,
    again: Option<&'static str>,
    from: &str,
) -> (SetupLine, Option<&'static str>) {
    let (status, line) = match again {
        Some(RETRY_AFTER_CONFIG) => (
            SetupStatus::Failed,
            format!(
                "{LINE_PREFIX} the browser entry could not be read: {why}; nothing was changed \
                 and the Architect is set up — {} must be repaired; repair it, then run \
                 `{RETRY_AFTER_CONFIG}`, which does not connect the browser",
                broken_config(&why).unwrap_or("the file named here")
            ),
        ),
        Some(again) => (
            SetupStatus::Failed,
            format!(
                "{LINE_PREFIX} the trusty-browser part did not finish: {why}; the Architect is \
                 set up — retry the browser with `{again}`"
            ),
        ),
        // #12894: no cargo is not an error; name what adds the browser later.
        // #13504: an opt-in skip has cargo, so it needs no Rust advice.
        None => {
            let rust = if why.contains(BROWSER_ROW_OPT_IN) {
                ""
            } else {
                "install Rust, then "
            };
            (
                SetupStatus::Skipped,
                format!(
                    "{LINE_PREFIX} trusty-browser skipped (optional: {why}); the Architect is \
                     set up — {rust}run `{RETRY_BROWSER_BUILD}` to add the browser"
                ),
            )
        }
    };
    let line = SetupLine {
        command: from.to_owned(),
        status,
        line,
    };
    (line, again)
}

/// The config file a `registration FAILED` row names (#14991).
///
/// What: the path between the words tm puts around it
/// (`auto_setup::read_root_readonly`, `read_entry_strict`); `None` when the row
/// names no `.claude.json`.
/// Test: `the_broken_config_is_named_in_each_wording_14991`.
fn broken_config(row: &str) -> Option<&str> {
    const FILE: &str = ".claude.json";
    let (_, why) = row.split_once("registration FAILED: ")?;
    let path = &why[..why.find(FILE)? + FILE.len()];
    let path = path.strip_prefix("cannot read ").unwrap_or(path);
    Some(path.strip_prefix("`mcpServers` in ").unwrap_or(path))
}

/// Narrates `line` at the level of its status.
fn say(line: &SetupLine, emit: &mut dyn FnMut(Level, &str)) {
    let level = match line.status {
        SetupStatus::Done | SetupStatus::Unchanged | SetupStatus::Skipped => Level::Info,
        SetupStatus::Warn => Level::Warn,
        SetupStatus::Failed | SetupStatus::NotRun => Level::Error,
    };
    emit(level, &line.line);
}

/// Builds the outcome; `ok` is "no retry". Every line was narrated already.
fn finish(lines: Vec<SetupLine>, retry: Option<&str>) -> ArchitectSetupOutcome {
    ArchitectSetupOutcome {
        ok: retry.is_none(),
        lines,
        retry: retry.map(str::to_owned),
    }
}

/// Runs `tm install`. `Done` says what it set up (or confirmed); a failure
/// other than the browser sign is `Failed`, naming the retry.
fn run_tm_install(
    tm: &Path,
    runner: &dyn CommandRunner,
    emit: &mut dyn FnMut(Level, &str),
) -> (SetupLine, Browser) {
    let command = command_line(tm, &TM_INSTALL_ARGS);
    // #12443 ruling 03:43Z: announce it. #14847: it builds no browser (#13504).
    emit(Level::Info, &format!("{LINE_PREFIX} starting `{command}`"));
    let run = runner.run(tm, &TM_INSTALL_ARGS);
    let browser = run.as_ref().map_or(Browser::Silent, browser_part);
    let (status, line) = match run {
        Ok(out) if out.success || only_browser_unsigned(&out) => (
            SetupStatus::Done,
            format!(
                // #14847: it registers no browser MCP server, so it names none.
                "{LINE_PREFIX} `{command}` set up (or confirmed) tm's Claude Code hooks, \
                 agents and skills"
            ),
        ),
        other => (
            SetupStatus::Failed,
            failed_line(&command, other, RETRY_FROM_INSTALL),
        ),
    };
    let line = SetupLine {
        command,
        status,
        line,
    };
    say(&line, emit);
    (line, browser)
}

/// Runs `tm fleet init --no-launch`: `Done`, `Unchanged` on a re-run, `Warn`
/// for an Architect that exists or runs elsewhere, else `Failed`.
fn run_fleet_init(
    tm: &Path,
    runner: &dyn CommandRunner,
    emit: &mut dyn FnMut(Level, &str),
) -> (SetupLine, Browser) {
    let command = command_line(tm, &FLEET_INIT_ARGS);
    emit(Level::Info, &format!("{LINE_PREFIX} starting `{command}`"));
    let run = runner.run(tm, &FLEET_INIT_ARGS);
    let browser = run.as_ref().map_or(Browser::Silent, browser_part);
    let (status, line) = match run {
        Ok(out) if out.success || only_browser_unsigned(&out) => {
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
    let line = SetupLine {
        command,
        status,
        line,
    };
    say(&line, emit);
    (line, browser)
}

/// What one `tm` run's output says about its trusty-browser part.
#[derive(Debug, PartialEq, Eq)]
enum Browser {
    /// The run printed no trusty-browser row (auto-setup did not run).
    Silent,
    /// The run found trusty-browser already in place; it did not sign it.
    Present,
    /// The run built trusty-browser now and signed it (no sign error).
    Rebuilt,
    /// The browser part failed: tm's own line, and the command that retries it.
    Failed(String, &'static str),
    /// #12894: the host has no cargo, so tm skipped the optional build; tm's
    /// own line.
    NoCargo(String),
    /// #13504: tm built nothing because the build was not asked for; tm's
    /// own line.
    OptIn(String),
}

/// Reads the trusty-browser part out of one `tm` run (#12443 ruling 03:43Z).
///
/// What: the sign error on stderr is `Failed` with [`RETRY_BROWSER_SIGN`]; a
/// [`BROWSER_ROW`] on stdout naming a failed build or registration is `Failed`
/// with [`RETRY_BROWSER_BUILD`], unless it names [`BROWSER_ROW_NO_CARGO`],
/// which is `NoCargo` (#12894), or [`BROWSER_ROW_OPT_IN`], which is `OptIn`
/// (#13504); a failed registration is `Failed` with [`RETRY_AFTER_CONFIG`]
/// beside either (#14847, #14991); a row
/// saying [`BROWSER_ROW_REBUILT`] is `Rebuilt`; other rows are `Present`; no row is `Silent`.
/// Test: `a_browser_build_failure_fails_the_step_and_the_architect_is_still_set_up`,
/// `a_browser_sign_failure_still_sets_up_the_architect`,
/// `no_browser_warn_when_the_browser_ended_up_set_up`,
/// `an_unsigned_browser_that_fleet_init_found_present_fails_the_install`,
/// `an_opt_in_browser_skip_keeps_the_step_ok_and_names_the_flag_13504`,
/// `a_failed_registration_is_never_read_as_a_skipped_build_14847`.
fn browser_part(out: &RunOutput) -> Browser {
    if let Some(l) = out
        .stderr
        .lines()
        .map(str::trim)
        .find(|l| l.contains(BROWSER_NOT_SIGNED))
    {
        return Browser::Failed(l.to_owned(), RETRY_BROWSER_SIGN);
    }
    let rows: Vec<&str> = out
        .stdout
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with(BROWSER_ROW))
        .collect();
    match rows
        .iter()
        .find(|l| BROWSER_ROW_FAILED.iter().any(|m| l.contains(m)))
    {
        // #14847: a malformed config fails the step also when the build was skipped.
        // #14991: tctl never asks for the connection, so its retry does not either.
        Some(l) if l.contains(BROWSER_ROW_FAILED[1]) => {
            Browser::Failed((*l).to_owned(), RETRY_AFTER_CONFIG)
        }
        // #12894: no cargo is an optional skip, like trusty-summarizer's.
        Some(l) if BROWSER_ROW_NO_CARGO.iter().any(|m| l.contains(m)) => {
            Browser::NoCargo((*l).to_owned())
        }
        // #13504: exact marker only; a failed build after an opt-in stays `Failed`.
        Some(l) if l.contains(BROWSER_ROW_OPT_IN) => Browser::OptIn((*l).to_owned()),
        Some(l) => Browser::Failed((*l).to_owned(), RETRY_BROWSER_BUILD),
        None if rows.is_empty() => Browser::Silent,
        None if rows.iter().any(|l| l.contains(BROWSER_ROW_REBUILT)) => Browser::Rebuilt,
        None => Browser::Present,
    }
}

/// Whether a non-zero `tm` exit was only the browser sign. tm checks it last,
/// so every other part of the command had already succeeded.
fn only_browser_unsigned(out: &RunOutput) -> bool {
    !out.success && out.stderr.contains(BROWSER_NOT_SIGNED)
}

/// The report line of a command that failed or could not start.
fn failed_line(command: &str, run: std::io::Result<RunOutput>, retry: &str) -> String {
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
