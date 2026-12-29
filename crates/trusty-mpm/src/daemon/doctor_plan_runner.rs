//! `tm doctor` row for the assistants' plan runner launchd job (#13141).
//!
//! Why: `ta plan run`, kept alive by a per-user LaunchAgent, is the only thing
//! that starts a due plan. With the job missing or stopped every plan stalls,
//! and nothing said so.
//! What: [`set_up`] decides from files whether this user has assistants; with
//! none the row is `Ok` and asks launchd nothing. [`read_job`] and
//! [`read_disabled`] read the job through the console row's [`Launchctl`] seam
//! with `print` and `print-disabled` only. [`build_check`] folds both into one
//! row. The Assistant Runner (`ta runner run`) serves asks and has no scheduler
//! (#12951), so its job does not stand in for this one and is not read.
//! Test: `doctor_plan_runner_tests.rs`.

use std::ffi::OsString;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use trusty_common::launchd_labels::{canonical_label, sub_label};

use super::doctor_console_launchd::{Launchctl, LiveLaunchctl, label_is_disabled};
use crate::core::doctor::{CheckStatus, DoctorCheck};

/// The `tm doctor` row name.
pub(crate) const CHECK_NAME: &str = "plan_runner";

/// Writes the plist and loads the job when launchd does not have it.
const LOAD: &str = "ta plan install-agent --load";

/// Also restarts a loaded job; without `--restart` an unchanged one is left.
const RESTART: &str = "ta plan install-agent --load --restart";

/// The assistants root variables, in the order `ta` reads them
/// (`trusty-assistants/src/assistants/home.rs`, which tm does not depend on).
const ROOT_ENVS: [&str; 2] = ["TA_ASSISTANTS_DIR", "TAGENT_ASSISTANTS_DIR"];

/// The default assistants root under the user's home (same source).
const ROOT_DIR_NAME: &str = "trusty-agents";

/// The file that makes a directory under the root an assistant's home.
const INSTRUCTIONS_FILE: &str = "instructions.md";

/// The label every trusty-assistants LaunchAgent extends.
fn assistants_label() -> String {
    canonical_label("trusty-assistants")
}

/// The plan runner's job and where its files are.
#[derive(Debug, Clone)]
pub(crate) struct PlanJob {
    /// The launchd label.
    pub label: String,
    /// The user whose GUI domain holds the job.
    pub uid: u32,
    /// The LaunchAgents directory.
    pub agents_dir: PathBuf,
    /// The directory with one home per assistant.
    pub assistants_root: PathBuf,
}

impl PlanJob {
    /// The current user's job; the label is `ta`'s own, from the registry.
    /// Test: `the_label_is_the_plan_sub_unit_of_trusty_assistants`.
    pub(crate) fn current(agents_dir: PathBuf, assistants_root: PathBuf) -> Self {
        Self {
            label: sub_label(&assistants_label(), "plan"),
            uid: nix::unistd::getuid().as_raw(),
            agents_dir,
            assistants_root,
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

    /// `<LaunchAgents>/<label>.plist`.
    fn plist(&self) -> PathBuf {
        self.agents_dir.join(format!("{}.plist", self.label))
    }
}

/// What launchd says about the job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum JobReading {
    /// launchd does not have the label.
    NotLoaded,
    /// Loaded, with no running process.
    Stopped {
        /// launchd's own word for the state.
        state: String,
        /// The last exit code or signal, when launchd reports one.
        last_exit: Option<String>,
    },
    /// Loaded and running.
    Running {
        /// Its process.
        pid: u32,
    },
}

/// The assistants root: the first non-empty variable of [`ROOT_ENVS`], else
/// `<home>/trusty-agents`.
/// Test: `the_assistants_root_is_the_one_ta_uses`.
fn assistants_root(home: &Path, env: impl Fn(&str) -> Option<OsString>) -> PathBuf {
    ROOT_ENVS
        .iter()
        .find_map(|&key| env(key).filter(|dir| !dir.is_empty()))
        .map_or_else(|| home.join(ROOT_DIR_NAME), PathBuf::from)
}

/// Whether any entry of `dir` satisfies `wanted`; a missing `dir` has none.
fn any_entry(dir: &Path, wanted: impl Fn(&Path) -> bool) -> Result<bool, String> {
    let failed = |e: std::io::Error| format!("cannot read {}: {e}", dir.display());
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(failed(e)),
    };
    for entry in entries {
        if wanted(&entry.map_err(failed)?.path()) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether this user has assistants.
///
/// Why: the row must stay `Ok` for people who do not use them.
/// What: true when the LaunchAgents directory holds a trusty-assistants plist
/// (an ask agent, the Assistant Runner or the plan runner itself), or the
/// assistants root holds a directory with an `instructions.md`, which is what
/// `ta` counts as an assistant. A directory that cannot be read is `Err`.
/// Test: `an_ask_agent_or_an_assistant_home_counts_as_set_up`,
/// `no_assistants_is_a_neutral_row_that_asks_launchd_nothing`.
fn set_up(job: &PlanJob) -> Result<bool, String> {
    let prefix = format!("{}.", assistants_label());
    let agent = any_entry(&job.agents_dir, |path| {
        path.file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with(&prefix) && name.ends_with(".plist"))
    })?;
    Ok(agent
        || any_entry(&job.assistants_root, |path| {
            path.join(INSTRUCTIONS_FILE).is_file()
        })?)
}

/// The value of the job's own `<key> = <value>` line in `launchctl print`.
///
/// What: only lines at the job's own brace depth count, so nothing in a nested
/// block (the job's environment among them) can pass for the job's state.
/// Test: `a_nested_block_does_not_pass_for_the_jobs_state`.
fn job_value<'a>(printed: &'a str, key: &str) -> Option<&'a str> {
    let mut depth = 0_i32;
    for line in printed.lines().map(str::trim) {
        if line.ends_with('{') {
            depth += 1;
        } else if line == "}" {
            depth -= 1;
        } else if depth == 1
            && let Some((found, value)) = line.split_once(" = ")
            && found == key
        {
            return Some(value.trim());
        }
    }
    None
}

/// The reading of a loaded job from its `launchctl print` output.
///
/// What: `Running` needs both `state = running` and a pid. An output with no
/// state, or a running state with no pid, is `Err`. The output itself is never
/// quoted: it carries the job's environment (#8236).
/// Test: `an_answer_that_cannot_be_read_is_unknown`,
/// `a_stopped_job_warns_with_its_last_exit_status`.
fn parse_loaded(printed: &str) -> Result<JobReading, String> {
    let state = job_value(printed, "state")
        .ok_or_else(|| "`launchctl print` answered without a job state".to_string())?;
    if state != "running" {
        // launchd prints `(never exited)` when it has no status to report.
        let last_exit = job_value(printed, "last exit code")
            .filter(|code| !code.starts_with('('))
            .map(|code| format!("last exit code {code}"))
            .or_else(|| {
                job_value(printed, "last terminating signal")
                    .map(|signal| format!("last terminating signal {signal}"))
            });
        return Ok(JobReading::Stopped {
            state: state.to_string(),
            last_exit,
        });
    }
    job_value(printed, "pid")
        .and_then(|pid| pid.parse().ok())
        .map(|pid| JobReading::Running { pid })
        .ok_or_else(|| "`launchctl print` says running but names no pid".to_string())
}

/// Read the job's state through `lc`; changes nothing.
///
/// What: `print` of the label. Only launchd's own "Could not find service" is
/// "not loaded"; any other failure is `Err`, and so is a call that did not
/// finish.
/// Test: `an_unloaded_job_warns_and_names_the_load`,
/// `an_answer_that_cannot_be_read_is_unknown`.
pub(crate) fn read_job(lc: &dyn Launchctl, job: &PlanJob) -> Result<JobReading, String> {
    let target = job.target();
    let printed = lc.run(&["print".to_string(), target.clone()])?;
    if printed.success {
        return parse_loaded(&printed.stdout);
    }
    if !printed.stderr.contains("Could not find service") {
        return Err(format!(
            "`launchctl print {target}` failed: {}",
            printed.stderr.trim()
        ));
    }
    Ok(JobReading::NotLoaded)
}

/// Whether the job's label is disabled in the user's domain; changes nothing.
///
/// Why: launchd refuses to load a disabled label, now and at login, and a
/// loaded job can carry one, so every state needs this answer (#13141).
/// What: `print-disabled`. A failed call, or an answer without the
/// `disabled services` block, is `Err`, never "enabled".
/// Test: `a_stopped_disabled_job_names_the_enable_before_the_restart`,
/// `an_unreadable_disabled_state_is_never_better_than_what_is_known`.
fn read_disabled(lc: &dyn Launchctl, job: &PlanJob) -> Result<bool, String> {
    let domain = job.domain();
    let listed = lc.run(&["print-disabled".to_string(), domain.clone()])?;
    if !listed.success {
        return Err(format!(
            "`launchctl print-disabled {domain}` failed: {}",
            listed.stderr.trim()
        ));
    }
    if !listed.stdout.contains("disabled services") {
        return Err(format!(
            "`launchctl print-disabled {domain}` answered without a list"
        ));
    }
    Ok(label_is_disabled(&listed.stdout, &job.label))
}

/// Fold both readings into the row, for a user who has assistants.
///
/// What: `Ok` only for a running job whose plist is present and whose label is
/// enabled. A missing, unloaded or stopped job, and a running one that will not
/// start at the next login, is `Warn` and names the repair. A disabled label
/// needs `launchctl enable` first, because `ta` does not enable it. When
/// `disabled` could not be read, a running job is `Unknown`; one that is not
/// running still warns, and the line carries the cause.
/// Test: `doctor_plan_runner_tests.rs`, one test per state.
fn build_check(
    job: &PlanJob,
    reading: &JobReading,
    disabled: &Result<bool, String>,
) -> DoctorCheck {
    let (label, domain, target) = (&job.label, job.domain(), job.target());
    let path = job.plist();
    let installed = path.is_file();
    let plist = path.display();
    // #13141: a bootstrap of a disabled label is refused, so enable comes first.
    let repair = |command: &str, verb: &str| match disabled {
        Ok(false) => format!("`{command}` {verb} it"),
        Ok(true) => format!(
            "the label is disabled: `launchctl enable {target}`, then `{command}`, {verb} it"
        ),
        Err(e) => format!(
            "`{command}` {verb} it; if the label is disabled, `launchctl enable {target}` must \
             come first, and that could not be read: {e}"
        ),
    };
    let (status, message) = match reading {
        JobReading::Running { pid } => match disabled {
            Err(e) => (
                CheckStatus::Unknown,
                format!(
                    "{label} is running (pid {pid}), but whether its label is disabled, so that \
                     it will not start at the next login, could not be read: {e}"
                ),
            ),
            Ok(_) if !installed => (
                CheckStatus::Warn,
                format!(
                    "{label} is running (pid {pid}), but there is no LaunchAgent plist at \
                     {plist}, so it will not start at the next login — {}",
                    repair(LOAD, "writes")
                ),
            ),
            Ok(true) => (
                CheckStatus::Warn,
                format!(
                    "{label} is running (pid {pid}), but its label is disabled in {domain}, so \
                     it will not start at the next login — `launchctl enable {target}` enables it"
                ),
            ),
            Ok(false) => (
                CheckStatus::Ok,
                format!("{label} loaded in {domain}, running (pid {pid})"),
            ),
        },
        JobReading::Stopped { state, last_exit } => {
            let exit = last_exit
                .as_ref()
                .map(|exit| format!(", {exit}"))
                .unwrap_or_default();
            (
                CheckStatus::Warn,
                format!(
                    "{label} is loaded in {domain} but not running (state: {state}{exit}); due \
                     plans do not start — {}",
                    repair(RESTART, "restarts")
                ),
            )
        }
        JobReading::NotLoaded => {
            let found = if installed {
                format!("{plist} is present but {label} is not loaded in {domain}")
            } else {
                format!("the plan runner is not installed: no LaunchAgent plist at {plist}")
            };
            let verb = if installed { "loads" } else { "installs" };
            (
                CheckStatus::Warn,
                format!("{found}; due plans do not start — {}", repair(LOAD, verb)),
            )
        }
    };
    DoctorCheck::new(CHECK_NAME, status, message)
}

/// The row for `job`, asking launchd through `lc`.
///
/// What: `Ok` without a launchd call when [`set_up`] finds no assistant;
/// `Unknown` when the files or launchd could not be read; else [`build_check`].
/// Test: `doctor_plan_runner_tests.rs`.
pub(crate) fn check_with(lc: &dyn Launchctl, job: &PlanJob) -> DoctorCheck {
    let unknown = |e: String| {
        DoctorCheck::new(
            CHECK_NAME,
            CheckStatus::Unknown,
            format!("could not read the state of {}: {e}", job.label),
        )
    };
    match set_up(job) {
        Err(e) => unknown(e),
        Ok(false) => DoctorCheck::new(
            CHECK_NAME,
            CheckStatus::Ok,
            format!(
                "no assistant is set up (no {}.* LaunchAgent in {}, no assistant home in {}); \
                 no plan runner expected",
                assistants_label(),
                job.agents_dir.display(),
                job.assistants_root.display()
            ),
        ),
        Ok(true) => match read_job(lc, job) {
            Ok(reading) => build_check(job, &reading, &read_disabled(lc, job)),
            Err(e) => unknown(e),
        },
    }
}

/// The `plan_runner` row for the current user. Read-only.
///
/// What: off macOS, and in the library's own unit-test build, `Ok` and "not
/// applicable"; otherwise [`check_with`] over the real `launchctl`. The `tm`
/// binary's tests link the library without `cfg(test)`, so on a Mac
/// `doctor_checks_match_run_doctor_names` can reach the real `launchctl print`
/// and `print-disabled`; both only read.
/// Test: `the_live_row_never_reads_launchd_in_a_test_build`;
/// `tm_doctor_reports_a_stopped_plan_runner` (`tests/tm_doctor_standalone.rs`).
pub(crate) fn check_plan_runner(home: &Path) -> DoctorCheck {
    if !cfg!(target_os = "macos") || cfg!(test) {
        return DoctorCheck::new(
            CHECK_NAME,
            CheckStatus::Ok,
            "not applicable on this platform (launchd is macOS-only)",
        );
    }
    let agents = super::doctor_launchd_process_type::launch_agents_dir(home);
    let root = assistants_root(home, |key| std::env::var_os(key));
    check_with(&LiveLaunchctl, &PlanJob::current(agents.path, root))
}

#[cfg(test)]
#[path = "doctor_plan_runner_tests.rs"]
mod tests;
