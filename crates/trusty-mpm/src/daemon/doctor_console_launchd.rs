//! `tm doctor` row and `--fix` repair for the trusty-console launchd job (#12849).
//!
//! Why: after a reboot the console did not start. Its LaunchAgent had been
//! disabled since two days earlier, launchd does not load a disabled label at
//! login, and `launchctl bootstrap` refuses one. No row reported the state and
//! nothing re-enabled the job.
//! What: [`probe_job`] reads the plist's presence, the label's disabled override
//! (`launchctl print-disabled`) and whether it is loaded (`launchctl print`),
//! all through the [`Launchctl`] seam. [`build_check`] folds the reading into
//! one row. [`repair_with`] enables the label, then installs a missing plist
//! through `trusty-console service install` or bootstraps the existing one. An
//! existing plist is never rewritten, so hand-set `ProgramArguments` survive.
//! Off macOS the row is not applicable and the repair does nothing.
//! Test: `doctor_console_launchd_tests.rs`.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use crate::core::bounded_proc::run_bounded;
use crate::core::doctor::{CheckStatus, DoctorCheck};
use crate::core::doctor_bounded::CHILD_BUDGET;
use crate::core::doctor_repair::{RepairMode, RepairStep, StepStatus};

/// The `tm doctor` row name, and the `--fix --only` id of its repair.
pub const CHECK_NAME: &str = "console_launchd";

/// The console binary whose `service install` writes the plist.
const CONSOLE_BINARY: &str = "trusty-console";

/// `service install` boots out legacy labels and bootstraps; allow it longer
/// than a single `launchctl` call.
const INSTALL_BUDGET: Duration = Duration::from_secs(60);

/// The command that applies this row's repair.
const FIX_HINT: &str = "tm doctor --fix --only console_launchd --yes";

/// One finished `launchctl` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchctlOutput {
    /// Whether `launchctl` exited 0.
    pub success: bool,
    /// Its stdout.
    pub stdout: String,
    /// Its stderr.
    pub stderr: String,
}

/// The seam between this module and the real `launchctl`.
///
/// Why: the repair enables and bootstraps a job in the user's GUI domain; a
/// test must prove the order and the failure handling without touching it.
/// Test: `doctor_console_launchd_tests.rs` drives every branch through a
/// scripted runner.
pub trait Launchctl {
    /// Run `launchctl <args>` once. `Err` when it could not be run to an exit.
    fn run(&self, args: &[String]) -> Result<LaunchctlOutput, String>;
}

/// The runner `tm doctor` uses: the real `launchctl`, bounded at
/// [`CHILD_BUDGET`].
pub struct LiveLaunchctl;

impl Launchctl for LiveLaunchctl {
    fn run(&self, args: &[String]) -> Result<LaunchctlOutput, String> {
        let mut cmd = Command::new("launchctl");
        cmd.args(args).stdin(Stdio::null());
        run_bounded(cmd, CHILD_BUDGET)
            .map(|out| LaunchctlOutput {
                success: out.status.success(),
                stdout: out.stdout,
                stderr: out.stderr,
            })
            .map_err(|e| format!("`launchctl {}` {e}", args.join(" ")))
    }
}

/// The console job this row inspects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsoleJob {
    /// The launchd label.
    pub label: String,
    /// The user whose GUI domain holds the job.
    pub uid: u32,
    /// `<LaunchAgents>/<label>.plist`.
    pub plist: PathBuf,
}

impl ConsoleJob {
    /// The console job for the current user, its plist under `agents_dir`.
    pub fn current(agents_dir: &Path) -> Self {
        let label = trusty_common::launchd_labels::CONSOLE.to_string();
        Self {
            plist: agents_dir.join(format!("{label}.plist")),
            label,
            uid: nix::unistd::getuid().as_raw(),
        }
    }

    /// `gui/<uid>`.
    fn domain(&self) -> String {
        format!("gui/{}", self.uid)
    }

    /// `gui/<uid>/<label>`.
    fn target(&self) -> String {
        format!("gui/{}/{}", self.uid, self.label)
    }
}

/// What launchd and the filesystem say about the console job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobProbe {
    /// The plist file exists.
    pub plist_present: bool,
    /// `launchctl print-disabled` lists the label as disabled.
    pub disabled: bool,
    /// `launchctl print` knows the label.
    pub loaded: bool,
    /// The job's pid, when it has a running process.
    pub pid: Option<u32>,
    /// `trusty-console` was found on `PATH` or in the cargo bin directory.
    pub binary_present: bool,
}

/// The one state the row reports, worst first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobState {
    /// trusty-console is not installed and has no plist: nothing to supervise.
    NotInstalled,
    /// No plist, so nothing starts the console at login.
    PlistMissing,
    /// The label is disabled: launchd will not load it and refuses a bootstrap.
    Disabled,
    /// The plist is present but launchd has not loaded it.
    NotLoaded,
    /// Loaded in the GUI domain.
    Loaded,
}

impl JobProbe {
    /// Fold the reading into the state the row reports.
    ///
    /// What: a missing plist outranks the disabled override, which outranks an
    /// unloaded job; the repair still acts on every flag.
    /// Test: `state_ranks_missing_then_disabled_then_unloaded`.
    pub fn state(&self) -> JobState {
        if !self.plist_present {
            if self.binary_present {
                JobState::PlistMissing
            } else {
                JobState::NotInstalled
            }
        } else if self.disabled {
            JobState::Disabled
        } else if !self.loaded {
            JobState::NotLoaded
        } else {
            JobState::Loaded
        }
    }
}

/// Whether `launchctl print-disabled` output lists `label` as disabled.
///
/// Why: the disabled override is what kept the console down after a reboot;
/// no other launchd read reports it.
/// What: reads the `disabled services = { … }` block. A `"<label>" =>
/// disabled` line (current macOS) or `=> true` (older releases) is disabled;
/// `enabled`, `false` or an absent label is not.
/// Test: `print_disabled_parses_both_vocabularies`,
/// `print_disabled_ignores_other_blocks_and_labels`.
pub fn label_is_disabled(print_disabled: &str, label: &str) -> bool {
    let quoted = format!("\"{label}\"");
    let mut in_block = false;
    for line in print_disabled.lines() {
        let line = line.trim();
        if line.starts_with("disabled services") {
            in_block = true;
            continue;
        }
        if in_block && line.starts_with('}') {
            return false;
        }
        if !in_block {
            continue;
        }
        let Some(rest) = line.strip_prefix(&quoted) else {
            continue;
        };
        let value = rest.trim_start().strip_prefix("=>").map(str::trim);
        return matches!(value, Some("disabled" | "true"));
    }
    false
}

/// The `pid = N` line of `launchctl print` output.
///
/// The output is never shown: it can carry the job's environment (#8236).
fn printed_pid(printed: &str) -> Option<u32> {
    printed
        .lines()
        .find_map(|l| l.trim().strip_prefix("pid = ")?.trim().parse().ok())
}

/// `launchctl <args>` as owned strings.
fn args(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|s| (*s).to_string()).collect()
}

/// Read the job's state through `lc`.
///
/// What: `print-disabled gui/<uid>` must succeed, or the reading is `Err`
/// (the row is then `Unknown`, never `Ok`). A non-zero `print gui/<uid>/<label>`
/// means "not loaded"; a `print` that could not run is `Err`.
/// Test: `probe_reads_disabled_and_loaded_through_the_seam`,
/// `a_failed_print_disabled_is_an_unknown_row`.
pub fn probe_job(
    lc: &dyn Launchctl,
    job: &ConsoleJob,
    binary_present: bool,
) -> Result<JobProbe, String> {
    let domain = job.domain();
    let listed = lc.run(&args(&["print-disabled", &domain]))?;
    if !listed.success {
        return Err(format!(
            "`launchctl print-disabled {domain}` failed: {}",
            listed.stderr.trim()
        ));
    }
    let printed = lc.run(&args(&["print", &job.target()]))?;
    Ok(JobProbe {
        plist_present: job.plist.is_file(),
        disabled: label_is_disabled(&listed.stdout, &job.label),
        loaded: printed.success,
        pid: printed
            .success
            .then(|| printed_pid(&printed.stdout))
            .flatten(),
        binary_present,
    })
}

/// Fold a probe into the `console_launchd` row.
///
/// What: `Loaded` and `NotInstalled` are `Ok`; `Disabled` is `Fail`, because
/// it is the state that keeps the console down across a reboot; a missing plist
/// or an unloaded job is `Warn`; a probe error is `Unknown`. Each non-`Ok`
/// message names the repair command.
/// Test: `disabled_job_is_a_fail_row_naming_the_fix`,
/// `each_state_gets_its_own_row`, `a_failed_print_disabled_is_an_unknown_row`.
pub fn build_check(job: &ConsoleJob, probe: &Result<JobProbe, String>) -> DoctorCheck {
    let p = match probe {
        Ok(p) => p,
        Err(e) => {
            return DoctorCheck::new(
                CHECK_NAME,
                CheckStatus::Unknown,
                format!("could not read the launchd state of {}: {e}", job.label),
            );
        }
    };
    let label = &job.label;
    let domain = job.domain();
    let plist = job.plist.display();
    let (status, message) = match p.state() {
        JobState::NotInstalled => (
            CheckStatus::Ok,
            format!(
                "{CONSOLE_BINARY} is not installed (not on PATH or in the cargo bin \
                 directory); no launchd job expected"
            ),
        ),
        JobState::PlistMissing => {
            let also = if p.disabled {
                " and the label is disabled"
            } else {
                ""
            };
            (
                CheckStatus::Warn,
                format!(
                    "no LaunchAgent plist at {plist}{also}; nothing starts the console at \
                     login — `{FIX_HINT}` installs it"
                ),
            )
        }
        JobState::Disabled => (
            CheckStatus::Fail,
            format!(
                "{label} is disabled in {domain} (`launchctl print-disabled`); launchd will \
                 not load it at login and refuses a bootstrap — `{FIX_HINT}` enables it"
            ),
        ),
        JobState::NotLoaded => (
            CheckStatus::Warn,
            format!(
                "{plist} is present but {label} is not loaded in {domain} — `{FIX_HINT}` \
                 bootstraps it"
            ),
        ),
        JobState::Loaded => (
            CheckStatus::Ok,
            match p.pid {
                Some(pid) => format!("{label} loaded in {domain}, running (pid {pid})"),
                None => format!(
                    "{label} loaded in {domain}; no process now (launchd relaunches it \
                     only after a failed exit)"
                ),
            },
        ),
    };
    DoctorCheck::new(CHECK_NAME, status, message)
}

/// One action the repair takes, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    /// `launchctl enable gui/<uid>/<label>`.
    Enable,
    /// `trusty-console service install` (writes and bootstraps the plist).
    Install,
    /// `launchctl bootstrap gui/<uid> <plist>`.
    Bootstrap,
}

/// The actions a probe calls for, in run order; empty when the job is healthy.
///
/// What: enable first whenever the label is disabled, because a bootstrap of a
/// disabled label fails. Then install a missing plist, or bootstrap a present
/// one that is not loaded. A present plist is never reinstalled.
/// Test: `restore_enables_before_it_bootstraps`,
/// `a_healthy_job_takes_no_action`.
fn plan(p: &JobProbe) -> Vec<Action> {
    if p.state() == JobState::NotInstalled {
        return Vec::new();
    }
    let mut actions = Vec::new();
    if p.disabled {
        actions.push(Action::Enable);
    }
    if !p.plist_present {
        actions.push(Action::Install);
    } else if !p.loaded {
        actions.push(Action::Bootstrap);
    }
    actions
}

/// One line describing `action`, the same for both modes.
fn describe(action: Action, job: &ConsoleJob) -> String {
    match action {
        Action::Enable => format!("enable {} (`launchctl enable`)", job.target()),
        Action::Install => {
            format!(
                "install {} with `{CONSOLE_BINARY} service install`",
                job.label
            )
        }
        Action::Bootstrap => format!(
            "load {} into {} (`launchctl bootstrap`; the plist is not rewritten)",
            job.label,
            job.domain()
        ),
    }
}

/// Run `action`; `Err` carries launchctl's or the installer's own words.
fn execute(
    action: Action,
    lc: &dyn Launchctl,
    job: &ConsoleJob,
    install: &dyn Fn() -> Result<(), String>,
) -> Result<(), String> {
    let launchctl = |parts: &[&str]| -> Result<(), String> {
        let out = lc.run(&args(parts))?;
        if out.success {
            Ok(())
        } else {
            Err(format!(
                "`launchctl {}` failed: {}",
                parts.join(" "),
                out.stderr.trim()
            ))
        }
    };
    match action {
        Action::Enable => launchctl(&["enable", &job.target()]),
        Action::Install => install(),
        Action::Bootstrap => {
            let plist = job.plist.to_string_lossy();
            launchctl(&["bootstrap", &job.domain(), &plist])
        }
    }
}

/// Restore the console job: the `console_launchd` repair.
///
/// Why: AC1 of #12849 — a missing or disabled job is reported and restored.
/// What: on a probe error, one `Failed` step. Otherwise the [`plan`]'s actions,
/// each one step: `Planned` in a dry run; in apply mode each runs in order, and
/// the first failure is `Failed` with launchctl's stderr while every later
/// action is `Refused` as not attempted. A load step counts as `Applied` only
/// when a fresh `launchctl print` then finds the label loaded — a zero exit
/// alone is not proof. A healthy job yields no steps.
/// Test: `restore_enables_before_it_bootstraps`,
/// `a_failed_bootstrap_is_not_reported_fixed`,
/// `restore_leaves_an_existing_plist_untouched`,
/// `a_missing_plist_is_installed_after_enable`, `a_healthy_job_takes_no_action`,
/// `a_dry_run_runs_no_mutating_launchctl_call`,
/// `a_zero_exit_bootstrap_that_did_not_load_is_failed`.
pub fn repair_with(
    lc: &dyn Launchctl,
    job: &ConsoleJob,
    probe: &Result<JobProbe, String>,
    install: &dyn Fn() -> Result<(), String>,
    mode: RepairMode,
) -> Vec<RepairStep> {
    let step = |what: String, status: StepStatus| RepairStep {
        check: CHECK_NAME,
        path: job.plist.clone(),
        what,
        status,
    };
    let p = match probe {
        Ok(p) => p,
        Err(e) => {
            return vec![step(
                format!("read the launchd state of {}", job.label),
                StepStatus::Failed(e.clone()),
            )];
        }
    };
    let actions = plan(p);
    if mode == RepairMode::DryRun {
        return actions
            .into_iter()
            .map(|a| step(describe(a, job), StepStatus::Planned))
            .collect();
    }
    let mut steps = Vec::new();
    let mut failed = false;
    for action in actions {
        let what = describe(action, job);
        if failed {
            steps.push(step(
                what,
                StepStatus::Refused("not attempted: an earlier step failed".to_string()),
            ));
            continue;
        }
        let outcome = execute(action, lc, job, install).and_then(|()| {
            if action == Action::Enable {
                return Ok(());
            }
            // #12849: a load counts only when launchd then has the label.
            match lc.run(&args(&["print", &job.target()])) {
                Ok(out) if out.success => Ok(()),
                Ok(_) => Err(format!(
                    "reported success, but {} is still not loaded in {}",
                    job.label,
                    job.domain()
                )),
                Err(e) => Err(format!("could not confirm the load: {e}")),
            }
        });
        match outcome {
            Ok(()) => steps.push(step(what, StepStatus::Applied { backup: None })),
            Err(why) => {
                failed = true;
                steps.push(step(what, StepStatus::Failed(why)));
            }
        }
    }
    steps
}

/// Run `<binary> service install`; `Err` carries its output.
fn live_install(binary: &Path) -> Result<(), String> {
    // #12849: run the binary the probe found, which may not be on `PATH`.
    let mut cmd = Command::new(binary);
    cmd.args(["service", "install"]).stdin(Stdio::null());
    let out = run_bounded(cmd, INSTALL_BUDGET)
        .map_err(|e| format!("`{CONSOLE_BINARY} service install` {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!(
            "`{CONSOLE_BINARY} service install` exited {}: {} {}",
            out.status,
            out.stderr.trim(),
            out.stdout.trim()
        ))
    }
}

/// Where `trusty-console` is installed, or `None` when it is in neither place.
///
/// Why: `cargo install` writes the binary to the cargo bin directory
/// (ADR-0043), which a launchd-started `tm` or a minimal shell does not have on
/// `PATH`. A `PATH`-only lookup then read an installed console as "not
/// installed", and the row hid a missing plist (#12849).
/// What: the first `trusty-console` on `path_var`, resolved as `which` does
/// (relative entries against `cwd`); else an executable `trusty-console` in
/// `cargo_bin`.
/// Test: `a_console_binary_only_in_the_cargo_bin_dir_is_found`,
/// `a_console_binary_in_neither_place_is_reported_not_installed`.
fn locate_console_binary(
    path_var: Option<&OsStr>,
    cwd: &Path,
    cargo_bin: Option<&Path>,
) -> Option<PathBuf> {
    // #12849: fall back to the cargo bin directory, which `PATH` often omits.
    which::which_in(CONSOLE_BINARY, path_var, cwd)
        .or_else(|_| which::which_in(CONSOLE_BINARY, cargo_bin, cwd))
        .ok()
}

/// The live job, its probe, and where `trusty-console` was found.
struct LiveJob {
    job: ConsoleJob,
    probe: Result<JobProbe, String>,
    console: Option<PathBuf>,
}

/// The job and probe for the current user, or `None` off macOS.
///
/// What: `None` off macOS and in this crate's own test build, so no unit test
/// reads the real GUI domain. The binary is found by
/// [`locate_console_binary`] over the live `PATH` and
/// [`trusty_common::bin_resolve::canonical_bin_dir`].
fn live_probe(home: &Path) -> Option<LiveJob> {
    if !cfg!(target_os = "macos") || cfg!(test) {
        return None;
    }
    let agents = super::doctor_launchd_process_type::launch_agents_dir(home);
    let job = ConsoleJob::current(&agents.path);
    let cwd = std::env::current_dir().unwrap_or_default();
    let console = locate_console_binary(
        std::env::var_os("PATH").as_deref(),
        &cwd,
        trusty_common::bin_resolve::canonical_bin_dir().as_deref(),
    );
    let probe = probe_job(&LiveLaunchctl, &job, console.is_some());
    Some(LiveJob {
        job,
        probe,
        console,
    })
}

/// The `console_launchd` row for the current user.
///
/// What: off macOS, `Ok` and "not applicable"; otherwise [`build_check`] over
/// the live probe.
/// Test: `the_live_row_never_reads_launchd_in_a_test_build`; the live probe is
/// [`probe_job`] over [`LiveLaunchctl`].
pub fn check_console_launchd(home: &Path) -> DoctorCheck {
    match live_probe(home) {
        Some(live) => build_check(&live.job, &live.probe),
        None => DoctorCheck::new(
            CHECK_NAME,
            CheckStatus::Ok,
            "not applicable on this platform (launchd is macOS-only)",
        ),
    }
}

/// The `console_launchd` repair for the current user.
///
/// What: off macOS, no steps; otherwise [`repair_with`] over the live runner
/// and `trusty-console service install`.
/// Test: `repair_with`'s tests; the live wiring is a thin adapter.
pub fn repair_console_launchd(home: &Path, mode: RepairMode) -> Vec<RepairStep> {
    match live_probe(home) {
        Some(live) => {
            // An install is planned only when the probe found the binary.
            let binary = live
                .console
                .unwrap_or_else(|| PathBuf::from(CONSOLE_BINARY));
            repair_with(
                &LiveLaunchctl,
                &live.job,
                &live.probe,
                &|| live_install(&binary),
                mode,
            )
        }
        None => Vec::new(),
    }
}

#[cfg(test)]
#[path = "doctor_console_launchd_tests.rs"]
mod tests;
