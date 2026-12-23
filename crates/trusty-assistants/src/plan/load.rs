//! Load a written `ta` LaunchAgent into launchd, once (#13141).
//!
//! Why: the deploy path must leave the plan runner running, not only its
//! plist on disk, and a second deploy must neither fail nor load it twice.
//! launchd reads a plist only at bootstrap, so a changed plist (a new `ta`
//! path or environment) needs `bootout` then `bootstrap`; `kickstart` would
//! restart the job with its old environment.
//! What: [`plan_steps`] is the decision: not loaded → bootstrap; loaded and
//! unchanged → nothing; loaded and changed, or `restart` set → bootout, wait
//! until launchd drops the job, bootstrap. "Changed" is measured against the
//! [`LoadStamp`] written after the last successful load (the plist body's and
//! the `ta` binary's SHA-256), never against the plist on disk, which is
//! written before the load runs. [`Launchctl`] is the seam over
//! `launchctl print|bootout|bootstrap`; [`SystemLaunchctl`] runs the real
//! one. [`load_recorded`] probes, decides, runs the steps and then writes the
//! stamp; [`dry_run_lines`] describes the steps without running anything.
//! Test: `super::tests::load_tests` — every case against a fake launchctl.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use sha2::{Digest, Sha256};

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
    /// The job loaded, but its load stamp could not be written.
    #[error("the job loaded, but its load stamp {} could not be written: {source}", path.display())]
    Stamp {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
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

/// Which job to load, from which plist, whether it changed since the last
/// successful load, and whether a loaded job must restart anyway.
#[derive(Debug, Clone)]
pub struct LoadTarget {
    pub uid: u32,
    pub label: String,
    pub plist: PathBuf,
    /// #13141: [`changed_since_load`] — the plist or `ta` differs from the stamp.
    pub changed: bool,
    /// `--restart`: a loaded job restarts even when nothing changed.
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

/// The launchctl calls [`load_recorded`] makes; a fake stands in for it in tests.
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

/// Probe, decide and run, then record `current` at `stamp`; the steps that
/// ran, empty when the job already runs `current`.
/// Why: the next run must compare against what launchd loaded, not against
/// a plist written before a load that may have failed (#13141).
/// What: [`load_with`], then — only when it succeeded and ran a step — the
/// stamp is replaced. A failed load returns before the write, so the old
/// stamp, or none, stays and the next run reloads.
/// Test: `super::tests::load_tests::a_failed_load_leaves_the_old_stamp`,
/// `a_successful_load_writes_the_stamp_and_the_rerun_does_nothing`.
pub fn load_recorded(
    ctl: &dyn Launchctl,
    target: &LoadTarget,
    stamp: &Path,
    current: &LoadStamp,
) -> Result<Vec<Step>, LoadError> {
    load_recorded_with(ctl, target, stamp, current, GONE_POLL)
}

/// [`load_recorded`] with the pause between "is it gone yet" checks.
pub(crate) fn load_recorded_with(
    ctl: &dyn Launchctl,
    target: &LoadTarget,
    stamp: &Path,
    current: &LoadStamp,
    pause: Duration,
) -> Result<Vec<Step>, LoadError> {
    let steps = load_with(ctl, target, pause)?;
    // #13141: written only after launchd accepted the bootstrap.
    if !steps.is_empty() {
        current.write(stamp).map_err(|source| LoadError::Stamp {
            path: stamp.to_path_buf(),
            source,
        })?;
    }
    Ok(steps)
}

/// Probe, decide and run, pausing `pause` between "is it gone yet" checks;
/// writes no stamp.
/// Test: `super::tests::load_tests::not_loaded_bootstraps_once`,
/// `loaded_and_unchanged_runs_nothing`, `loaded_and_changed_boots_out_then_bootstraps`.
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

/// What launchd last loaded successfully: the SHA-256 of the plist body and
/// of the `ta` binary the job runs (#13141).
/// Why: a plist written by a run that did not load, or whose load failed,
/// must not read as loaded; a `ta` replaced since the load must restart the
/// job even when the plist is the same.
/// What: two `key=hex` lines, `plist-sha256` and `ta-sha256`, at
/// [`stamp_path`]. A missing or garbled stamp reads as `None`.
/// Test: `super::tests::load_tests::a_stamp_round_trips_and_garbage_is_none`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadStamp {
    pub plist_sha256: String,
    pub ta_sha256: String,
}

impl LoadStamp {
    /// The stamp for `rendered` run by the `ta` at `ta`; an unreadable `ta`
    /// is an error.
    pub fn of(rendered: &str, ta: &Path) -> std::io::Result<Self> {
        Ok(Self {
            plist_sha256: format!("{:x}", Sha256::digest(rendered.as_bytes())),
            ta_sha256: file_sha256(ta)?,
        })
    }

    /// The stamp at `path`; `None` when it is missing or not a stamp.
    pub fn read(path: &Path) -> Option<Self> {
        let text = std::fs::read_to_string(path).ok()?;
        let value = |key: &str| {
            text.lines()
                .find_map(|line| line.strip_prefix(key)?.strip_prefix('='))
                .filter(|v| !v.is_empty())
                .map(str::to_string)
        };
        Some(Self {
            plist_sha256: value("plist-sha256")?,
            ta_sha256: value("ta-sha256")?,
        })
    }

    /// Write the stamp to `path` (temp file, then rename).
    fn write(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("loaded.tmp");
        let body = format!(
            "plist-sha256={}\nta-sha256={}\n",
            self.plist_sha256, self.ta_sha256
        );
        std::fs::write(&tmp, body)?;
        std::fs::rename(&tmp, path)
    }
}

/// Where the load stamp for `label` lives: outside `LaunchAgents`, which
/// launchd reads as jobs.
pub fn stamp_path(home: &Path, label: &str) -> PathBuf {
    home.join("Library/Application Support/trusty-assistants/launchd")
        .join(format!("{label}.loaded"))
}

/// Whether `current` differs from the stamp at `stamp`; no stamp is changed.
/// Test: `super::tests::load_tests::loaded_with_the_plist_on_disk_but_no_stamp_reloads`,
/// `a_replaced_ta_restarts_a_loaded_job`.
pub fn changed_since_load(stamp: &Path, current: &LoadStamp) -> bool {
    // #13141: changed from what launchd loaded, not from the plist on disk.
    LoadStamp::read(stamp).as_ref() != Some(current)
}

/// The lowercase hex SHA-256 of the file at `path`, read in blocks.
fn file_sha256(path: &Path) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(format!("{:x}", hasher.finalize()))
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
            "load: since the last successful load, the plist or ta is {}",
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
