//! The seams and paths of the host steps the cycle runs (#12301 wire-1).
//!
//! Why: the host steps read the machine (the Tailscale CLI, `ps`, loopback
//! HTTP, `gh api rate_limit`, the dashboard store) and the Architect's rc
//! step starts `rc-restore.sh`. Tests must replace every one of them, and a
//! cycle that is not given them must run none of them.
//! What: [`HostSteps`] holds the seams and [`HostPaths`]; it rides on
//! [`ScriptSteps::with_host`](super::steps::scripts::ScriptSteps::with_host)
//! and is off by default. [`HostPaths::resolve`] gives the prototype's paths
//! over the Architect root, the home directory and the environment. The
//! adapters over [`Subprocess`] are [`run_text`] (Tailscale's `run`),
//! [`ps_lines`] (`ps -axo command=`), [`loopback_get`] (a loopback GET
//! through `curl`) and [`rc_restore`] (`run_rc_restore`).
//! #12301 fix round: the REST meter's accounts come from the rig only
//! ([`gh_accounts`]; none listed means no metering and an alert, never a
//! built-in list); [`resolve_home`] falls back to the passwd entry.
//! Known gaps: a child killed by a signal reads as exit -1 (Python reports
//! the negative signal number); the Tailscale CLI path is chosen once, at
//! [`HostPaths::resolve`], where the script checks it on every call.
//! Test: `tests/cycle_host_steps.rs`.

use std::collections::BTreeMap;
use std::ffi::{CStr, OsString};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::architect_rc::{
    RC_SCRIPT, RC_TIMEOUT, RcExit, RcRun, rc_restore_argv, rc_restore_result,
};
use super::steps::scripts::Subprocess;
use super::svc_probe::{checks_path, state_path};
use super::tailscale::TAILSCALE_CLI;
use crate::architect_config::{Env, expand_home, load_rig};
use crate::gh_limit::poll::{log_dir, quota_path};
use crate::gh_limit::stamp_path;
use crate::il::json::Json;

/// `ps -axo command=`'s bound (the script's `timeout=15`).
const PS_TIMEOUT: Duration = Duration::from_secs(15);
/// The loopback GET's bound (the script's `timeout=5`), passed to `curl`.
const HTTP_TIMEOUT_S: u64 = 5;
/// The most body bytes one GET keeps (the script's `r.read(1 << 20)`).
const HTTP_BODY_MAX: usize = 1 << 20;

/// Where the host steps read and write; every path is resolved once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostPaths {
    /// `~` for the svc_probe log templates.
    pub home: PathBuf,
    /// The daemon log directory gh_limit tails, or why it does not resolve.
    pub gh_logdir: Result<PathBuf, String>,
    /// The gh cooldown stamp.
    pub gh_stamp: PathBuf,
    /// The shared gh quota file.
    pub gh_quota: PathBuf,
    /// `(name, gh config dir)` per account the REST meter reads, or why the
    /// rig table does not load. Empty or an error, the cycle meters nothing,
    /// logs a line and raises one alert (#12301).
    pub gh_accounts: Result<Vec<(String, PathBuf)>, String>,
    /// svc_probe's `checks.json`.
    pub svc_checks: PathBuf,
    /// svc_probe's state file.
    pub svc_state: PathBuf,
    /// The dashboard store id_headroom reads.
    pub store_root: PathBuf,
    /// The dashboard schemas.
    pub schema_dir: PathBuf,
    /// Tailscale's repair off switch.
    pub tailscale_off: PathBuf,
    /// The Tailscale CLI.
    pub tailscale_cli: String,
    /// `<root>/scripts/rc-restore.sh`.
    pub rc_script: PathBuf,
}

impl HostPaths {
    /// The prototype's paths for the Architect at `root`.
    ///
    /// Why: each Python module finds its files from its own `ROOT`, `~` and
    /// variables; the port reads the same ones once.
    /// What: gh_limit's [`log_dir`], [`stamp_path`] and [`quota_path`];
    /// the REST accounts from the rig table's `gh_config_dirs` through
    /// [`gh_accounts`] (none when the rig names none, #12301); svc_probe's
    /// [`checks_path`] and [`state_path`]; the store at
    /// `<root>/local/owner-queue` with schemas at `<root>/schemas/dashboard`
    /// (as the scheduler's `ids_headroom` check); `<root>/local/tailscale-repair.off`;
    /// the app bundle's Tailscale CLI when it exists, else `tailscale`; and
    /// `<root>/scripts/rc-restore.sh`.
    /// Test: `host_paths_follow_the_prototype_defaults`.
    pub fn resolve(root: &Path, home: &Path, env: Env<'_>) -> Self {
        let gh_accounts = load_rig(root, env)
            .map(|rig| gh_accounts(&rig.gh_config_dirs, home))
            .map_err(|e| e.to_string());
        let cli = if Path::new(TAILSCALE_CLI).exists() {
            TAILSCALE_CLI.to_owned()
        } else {
            "tailscale".to_owned()
        };
        Self {
            home: home.to_path_buf(),
            gh_logdir: log_dir(home, env).map_err(|e| e.to_string()),
            gh_stamp: stamp_path(root, env),
            gh_quota: quota_path(root, env),
            gh_accounts,
            svc_checks: checks_path(root, env),
            svc_state: state_path(root, env),
            store_root: root.join("local").join("owner-queue"),
            schema_dir: root.join("schemas").join("dashboard"),
            tailscale_off: root.join("local").join("tailscale-repair.off"),
            tailscale_cli: cli,
            rc_script: root.join("scripts").join(RC_SCRIPT),
        }
    }
}

/// The REST meter's accounts for a rig's `gh_config_dirs`.
///
/// Why: the rig is the only source of gh accounts; the code holds no
/// built-in list (#12301).
/// What: one entry per directory (`~` expanded) in the map's key order;
/// when two names share a directory the first in that order is kept, so
/// the result is deterministic. An empty map is an empty list (the cycle
/// then meters nothing and alerts).
/// Test: `gh_accounts_keep_the_first_name_per_directory`,
/// `host_paths_follow_the_prototype_defaults`.
pub fn gh_accounts(dirs: &BTreeMap<String, String>, home: &Path) -> Vec<(String, PathBuf)> {
    let home_text = home.to_string_lossy().into_owned();
    let mut out: Vec<(String, PathBuf)> = Vec::new();
    for (name, dir) in dirs {
        let dir = PathBuf::from(expand_home(dir, Some(home_text.as_str())));
        // #12301: an alias of a directory already listed is dropped.
        if !out.iter().any(|(_, d)| *d == dir) {
            out.push((name.clone(), dir));
        }
    }
    out
}

/// The home directory the host steps use: `HOME` when set and non-empty,
/// else what `passwd` gives; `None` when neither names one.
///
/// Why: an unset or empty `HOME` (a launchd or cron start) turned every host
/// step off with only a startup warning (#12301).
/// What: `passwd` runs only when `HOME` is unset or empty; an empty result
/// is `None`.
/// Test: `resolve_home_falls_back_to_the_passwd_entry`.
pub fn resolve_home(
    var: Option<OsString>,
    passwd: impl FnOnce() -> Option<PathBuf>,
) -> Option<PathBuf> {
    var.filter(|h| !h.is_empty())
        .map(PathBuf::from)
        .or_else(passwd)
        .filter(|h| !h.as_os_str().is_empty())
}

/// The current user's home directory from the passwd database (`getpwuid_r`).
///
/// Test: `resolve_home_falls_back_to_the_passwd_entry`.
pub fn passwd_home() -> Option<PathBuf> {
    let mut len = 1024usize;
    while len <= (1 << 20) {
        let mut buf: Vec<libc::c_char> = vec![0; len];
        // SAFETY: an all-zero `passwd` is a valid value of a plain C struct.
        let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
        let mut found: *mut libc::passwd = std::ptr::null_mut();
        // SAFETY: every pointer is to a live local of the stated length.
        let rc = unsafe {
            libc::getpwuid_r(libc::getuid(), &mut pwd, buf.as_mut_ptr(), len, &mut found)
        };
        if rc == libc::ERANGE {
            len *= 2;
            continue;
        }
        if rc != 0 || found.is_null() || pwd.pw_dir.is_null() {
            return None;
        }
        // SAFETY: `pw_dir` points into `buf`, NUL-terminated by getpwuid_r.
        let dir = unsafe { CStr::from_ptr(pwd.pw_dir) };
        let dir = std::ffi::OsStr::from_bytes(dir.to_bytes());
        return (!dir.is_empty()).then(|| PathBuf::from(dir));
    }
    None
}

/// The seams of the host steps (#12301 wire-1).
///
/// Why: the cycle runs real processes and reads real files only through
/// these, so a test can script each and prove a dry run starts no actor.
/// What: one [`Subprocess`] for every child (Tailscale, `ps`, `curl`,
/// `rc-restore.sh`), the gh REST reader, Tailscale's sleep, the environment
/// the dashboard store reads its format from, and the paths.
/// Test: `tests/cycle_host_steps.rs`.
pub struct HostSteps<'a> {
    /// Starts every child the host steps run.
    pub run: &'a dyn Subprocess,
    /// `gh api rate_limit` for one config dir ([`crate::gh_limit::poll::run_rate_limit`] live).
    pub gh_reader: &'a dyn Fn(&Path) -> Result<Json, String>,
    /// Tailscale's wait between status reads, in whole seconds.
    pub sleep: &'a dyn Fn(u32),
    /// The environment the dashboard store reads.
    pub env: Env<'a>,
    /// Where the steps read and write.
    pub paths: HostPaths,
}

/// The class name of the exception `subprocess.run` raises for `e`.
fn exc_class(e: &io::Error) -> &'static str {
    if e.kind() == io::ErrorKind::TimedOut {
        "TimeoutExpired"
    } else {
        crate::writers::os_class(e)
    }
}

/// Tailscale's `_ts_run`: stdout then stderr, or the class of the exception.
pub fn run_text(run: &dyn Subprocess, argv: &[String], timeout_s: u64) -> Result<String, String> {
    run.output(argv, Duration::from_secs(timeout_s))
        .map(|o| o.stdout + &o.stderr)
        .map_err(|e| exc_class(&e).to_owned())
}

/// svc_probe's `real_ps`: every process's command line, or `Class: message`.
pub fn ps_lines(run: &dyn Subprocess) -> Result<Vec<String>, String> {
    let argv = ["ps", "-axo", "command="].map(str::to_owned);
    let out = run
        .output(&argv, PS_TIMEOUT)
        .map_err(|e| format!("{}: {e}", exc_class(&e)))?;
    if out.code != Some(0) {
        let code = out.code.unwrap_or(-1);
        return Err(format!(
            "CalledProcessError: Command '['ps', '-axo', 'command=']' returned non-zero exit status {code}."
        ));
    }
    Ok(crate::pystr::splitlines(&out.stdout)
        .into_iter()
        .map(str::to_owned)
        .collect())
}

/// The host of an `http://` or `https://` URL, lower-cased, brackets dropped.
fn url_host(url: &str) -> String {
    let rest = url
        .split_once("://")
        .map_or("", |(_, r)| r)
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default();
    let rest = rest.rsplit_once('@').map_or(rest, |(_, h)| h);
    let host = match rest.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or_default(),
        None => rest.split(':').next().unwrap_or_default(),
    };
    host.to_lowercase()
}

/// svc_probe's `real_http`: a loopback GET as `(status or 0, body)`.
///
/// Why: the crate has no HTTP client; `curl` is already the Slack push's
/// transport, and the probe only needs a status and a small body.
/// What: a URL whose host is not `127.0.0.1`, `localhost` or `::1` is
/// refused unread. Otherwise `curl -s --noproxy * --max-time 5` prints the
/// body and then the status on its own line; status `000` (no answer) is
/// `(0, "URLError")`, a status of 400 or more has an empty body (the
/// script's `HTTPError`), and the body keeps at most 1 MiB.
/// Test: `loopback_get_refuses_a_remote_host_and_reads_the_status`.
pub fn loopback_get(run: &dyn Subprocess, url: &str) -> (i64, String) {
    if !matches!(url_host(url).as_str(), "127.0.0.1" | "localhost" | "::1") {
        return (0, "refused: not a loopback URL".to_owned());
    }
    let secs = HTTP_TIMEOUT_S.to_string();
    let argv = [
        "curl",
        "-s",
        "--noproxy",
        "*",
        "--max-time",
        secs.as_str(),
        "-w",
        "\\n%{http_code}",
        "--",
        url,
    ]
    .map(str::to_owned);
    let out = match run.output(&argv, Duration::from_secs(HTTP_TIMEOUT_S + 5)) {
        Ok(out) => out,
        Err(e) => return (0, exc_class(&e).to_owned()),
    };
    let (body, code) = out
        .stdout
        .rsplit_once('\n')
        .unwrap_or(("", out.stdout.as_str()));
    match code.trim().parse::<i64>() {
        Ok(0) | Err(_) => (0, "URLError".to_owned()),
        Ok(status) if status >= 400 => (status, String::new()),
        Ok(status) => {
            let mut end = body.len().min(HTTP_BODY_MAX);
            while !body.is_char_boundary(end) {
                end -= 1;
            }
            (status, body[..end].to_owned())
        }
    }
}

/// `run_rc_restore(session, rename_only)`: one bounded `rc-restore.sh` run.
///
/// What: [`rc_restore_argv`] through `run` within [`RC_TIMEOUT`] seconds,
/// mapped by [`rc_restore_result`]; a spawn error carries Python's
/// `OSError` text.
/// Test: `live_cycle_runs_architect_rc_and_raises_rc_restored`.
pub fn rc_restore(run: &dyn Subprocess, script: &Path, session: &str, rename_only: bool) -> RcRun {
    let script = script.to_string_lossy();
    let argv = rc_restore_argv(&script, session, rename_only);
    match run.output(&argv, Duration::from_secs(RC_TIMEOUT)) {
        Ok(out) => rc_restore_result(
            session,
            RcExit::Exited {
                code: out.code.unwrap_or(-1),
                stdout: &out.stdout,
            },
        ),
        Err(e) if e.kind() == io::ErrorKind::TimedOut => {
            rc_restore_result(session, RcExit::TimedOut)
        }
        Err(e) => {
            let text = crate::writers::errno_text(&e, &script);
            rc_restore_result(session, RcExit::NotRun(&text))
        }
    }
}
