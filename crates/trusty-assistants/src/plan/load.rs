//! Load a written `ta` LaunchAgent into launchd, once (#13141).
//!
//! Why: the deploy path must leave the plan runner running, not only its
//! plist on disk, and a second deploy must neither fail nor load it twice.
//! launchd reads a plist only at bootstrap, so a changed plist (a new `ta`
//! path or environment) needs `bootout` then `bootstrap`; `kickstart` would
//! restart the job with its old environment.
//! What: [`plan_steps`] is the decision: not loaded → bootstrap; loaded and
//! the plist unchanged → nothing; loaded and changed, or `restart` set (the
//! install replaced the `ta` binary) → bootout, wait until launchd drops the
//! job, bootstrap. [`Launchctl`] is the seam over
//! `launchctl print|bootout|bootstrap`; [`SystemLaunchctl`] runs the real
//! one. [`load`] probes, decides and runs the steps; [`dry_run_lines`]
//! describes them without running anything.
//! Test: `super::tests::load_tests` — every case against a fake launchctl.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

/// The launchctl the real seam runs.
const LAUNCHCTL: &str = "/bin/launchctl";

/// How often, and how many times, [`load`] checks that a booted-out job is gone.
const GONE_POLL: Duration = Duration::from_millis(200);
const GONE_ATTEMPTS: u32 = 50;

/// Why a load failed.
#[derive(Debug, thiserror::Error)]
pub enum LoadError {
    /// `launchctl` could not be started.
    #[error("launchctl {verb} could not run: {source}")]
    Spawn {
        verb: &'static str,
        #[source]
        source: std::io::Error,
    },
    /// `launchctl` ran and exited non-zero.
    #[error("`{command}` failed ({status}): {stderr}")]
    Failed {
        command: String,
        status: String,
        stderr: String,
    },
    /// The job was still loaded after `bootout` and the wait.
    #[error("{service} is still loaded after launchctl bootout; not bootstrapping it again")]
    StillLoaded { service: String },
}

/// One launchctl call that changes launchd's state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// `launchctl bootout <service>`.
    Bootout { service: String },
    /// `launchctl bootstrap <domain> <plist>`.
    Bootstrap { domain: String, plist: PathBuf },
}

impl Step {
    /// The step as the command line an operator would type.
    pub fn command_line(&self) -> String {
        match self {
            Self::Bootout { service } => format!("launchctl bootout {service}"),
            Self::Bootstrap { domain, plist } => {
                format!("launchctl bootstrap {domain} {}", plist.display())
            }
        }
    }
}

/// Which job to load, from which plist, whether the plist just changed, and
/// whether a loaded job must restart anyway.
#[derive(Debug, Clone)]
pub struct LoadTarget {
    pub uid: u32,
    pub label: String,
    pub plist: PathBuf,
    pub changed: bool,
    /// `--restart`: the `ta` binary was replaced, so a loaded job restarts
    /// even when the plist is unchanged.
    pub restart: bool,
}

impl LoadTarget {
    /// The per-user GUI domain, `gui/<uid>`.
    pub fn domain(&self) -> String {
        format!("gui/{}", self.uid)
    }

    /// The job's service target, `gui/<uid>/<label>`.
    pub fn service(&self) -> String {
        format!("{}/{}", self.domain(), self.label)
    }
}

/// The launchctl calls [`load`] makes; a fake stands in for it in tests.
pub trait Launchctl {
    /// Whether `launchctl print <service>` finds the job.
    fn is_loaded(&self, service: &str) -> Result<bool, LoadError>;
    /// Run one state-changing step.
    fn run(&self, step: &Step) -> Result<(), LoadError>;
}

/// The real `/bin/launchctl`.
pub struct SystemLaunchctl;

impl Launchctl for SystemLaunchctl {
    fn is_loaded(&self, service: &str) -> Result<bool, LoadError> {
        let status = Command::new(LAUNCHCTL)
            .args(["print", service])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map_err(|source| LoadError::Spawn {
                verb: "print",
                source,
            })?;
        Ok(status.success())
    }

    fn run(&self, step: &Step) -> Result<(), LoadError> {
        let mut command = Command::new(LAUNCHCTL);
        let verb = match step {
            Step::Bootout { service } => {
                command.args(["bootout", service]);
                "bootout"
            }
            Step::Bootstrap { domain, plist } => {
                command.arg("bootstrap").arg(domain).arg(plist);
                "bootstrap"
            }
        };
        let out = command
            .output()
            .map_err(|source| LoadError::Spawn { verb, source })?;
        if out.status.success() {
            return Ok(());
        }
        Err(LoadError::Failed {
            command: step.command_line(),
            status: out.status.to_string(),
            stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
        })
    }
}

/// The steps that leave `target` loaded from its plist exactly once.
/// Test: `super::tests::load_tests::the_three_cases_decide_the_steps`,
/// `loaded_unchanged_and_restart_boots_out_then_bootstraps`.
pub fn plan_steps(loaded: bool, target: &LoadTarget) -> Vec<Step> {
    let bootstrap = Step::Bootstrap {
        domain: target.domain(),
        plist: target.plist.clone(),
    };
    // #13141: a replaced binary restarts the job the same way; never kickstart.
    match (loaded, target.changed || target.restart) {
        (false, _) => vec![bootstrap],
        (true, false) => Vec::new(),
        (true, true) => vec![
            Step::Bootout {
                service: target.service(),
            },
            bootstrap,
        ],
    }
}

/// Probe, decide and run; the steps that ran, empty when it was already loaded.
/// Test: `super::tests::load_tests::not_loaded_bootstraps_once`,
/// `loaded_and_unchanged_runs_nothing`, `loaded_and_changed_boots_out_then_bootstraps`.
pub fn load(ctl: &dyn Launchctl, target: &LoadTarget) -> Result<Vec<Step>, LoadError> {
    load_with(ctl, target, GONE_POLL)
}

/// [`load`] with the pause between "is it gone yet" checks.
pub(crate) fn load_with(
    ctl: &dyn Launchctl,
    target: &LoadTarget,
    pause: Duration,
) -> Result<Vec<Step>, LoadError> {
    let service = target.service();
    let steps = plan_steps(ctl.is_loaded(&service)?, target);
    for step in &steps {
        ctl.run(step)?;
        if matches!(step, Step::Bootout { .. }) {
            wait_gone(ctl, &service, pause)?;
        }
    }
    Ok(steps)
}

/// Wait until launchd no longer lists `service`: a bootstrap while the old
/// job is still exiting fails.
fn wait_gone(ctl: &dyn Launchctl, service: &str, pause: Duration) -> Result<(), LoadError> {
    for _ in 0..GONE_ATTEMPTS {
        if !ctl.is_loaded(service)? {
            return Ok(());
        }
        std::thread::sleep(pause);
    }
    Err(LoadError::StillLoaded {
        service: service.to_string(),
    })
}

/// Whether `rendered` differs from the plist at `path`; a plist that cannot
/// be read counts as changed, so the job is reloaded rather than left stale.
/// Test: `super::tests::load_tests::a_missing_or_different_plist_is_changed`.
pub fn plist_changed(path: &Path, rendered: &str) -> bool {
    !matches!(std::fs::read_to_string(path), Ok(on_disk) if on_disk == rendered)
}

/// What `--dry-run --load` prints: the probe and the steps for each state.
/// Runs nothing.
/// Test: `super::tests::load_tests::dry_run_names_every_step`.
pub fn dry_run_lines(target: &LoadTarget) -> Vec<String> {
    let line = |steps: Vec<Step>| match steps.as_slice() {
        [] => "nothing (the job already runs this plist)".to_string(),
        steps => steps
            .iter()
            .map(Step::command_line)
            .collect::<Vec<_>>()
            .join(", then "),
    };
    let mut lines = vec![
        format!("load: would probe `launchctl print {}`", target.service()),
        format!(
            "load: the plist on disk is {}",
            if target.changed {
                "changed"
            } else {
                "unchanged"
            }
        ),
    ];
    if target.restart {
        lines.push("load: --restart: a loaded job restarts even if the plist is unchanged".into());
    }
    lines.push(format!(
        "load: if not loaded: {}",
        line(plan_steps(false, target))
    ));
    lines.push(format!(
        "load: if loaded: {}",
        line(plan_steps(true, target))
    ));
    lines
}

/// This process's real user id, for the `gui/<uid>` domain.
pub fn current_uid() -> u32 {
    // SAFETY: getuid() takes no arguments and cannot fail. Same call as
    // `trusty_common::launchd::current_uid`, which is macOS-only.
    unsafe { libc::getuid() }
}
