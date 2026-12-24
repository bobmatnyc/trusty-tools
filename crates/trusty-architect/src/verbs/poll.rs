//! `tm architect poll`: the port of `fleet-poll.py`'s command line.
//!
//! Why: `start-fleet-poll.sh` runs the poller in its own tmux session with
//! `fleet-poll.py [--once] [--interval N] [--dry-run]` (#9822).
//! What: [`poll_config`] builds the poller [`Config`] from the environment,
//! with the shipped scripts' names: `ARCHITECT_INBOX_DIR` (which outranks
//! `SUPERVISOR_INBOX_DIR`, as in the script), `ARCHITECT_QUIET_SESSIONS_FILE` for the quiet
//! list, `ARCHITECT_SESSION` (default `tm-architect`) for the one pane the
//! poller wakes and `ARCHITECT_POLL_SESSION` (default `<that>-poll`) for its
//! own session; `tm fleet init --session` sets both. [`poll`] runs the
//! loop on the real tmux, clock and host: `--once` and `--dry-run` run one
//! cycle through [`Runner::run_single`], which fails where the script logs
//! and exits 0. #9167: each submitted wake is recorded through the caller's
//! [`MessageSink`] (`tm` passes its trusty-events producer). #9779: the
//! watchdog runs every cycle (relaunch via `session-relaunch.sh`), and
//! `--shadow` redirects every write to `<inbox>/shadow/` and acts on nothing.
//! #12301 wire-1: the cycle's host steps (account_change, tailscale,
//! gh_limit, svc_probe, id_headroom, the Architect's rc and name) run on the
//! real machine, through [`HostSteps`]; with no `HOME` they use the passwd
//! entry's home, and with none at all each cycle raises a `host_steps` alert.
//! #12301: a live `--once` keeps the script steps' clocks in
//! `<inbox>/script-clocks.json`, so one process per minute keeps the cadence.
//! Test: `poll_config_reads_the_shipped_names`,
//! `run_single_fails_closed_when_tmux_cannot_list_panes` (tests/verbs_poll.rs).

use std::path::{Path, PathBuf};
use std::time::Duration;

use super::VerbError;
use crate::clock::SystemClock;
use crate::error::RunError;
use crate::gh_limit::poll::run_rate_limit;
use crate::poller::host_steps::{HostPaths, HostSteps, passwd_home, resolve_home};
use crate::poller::slack::{SEND_TIMEOUT, SLACK_POST_URL, SlackDm, SystemCurl, env_token};
use crate::poller::steps::notify_macos::Osascript;
use crate::poller::steps::scripts::{ScriptSteps, SystemSubprocess};
use crate::poller::steps::usage::ScriptProbe;
use crate::poller::watchdog::relaunch::{RELAUNCH_TIMEOUT, ScriptRelauncher, SystemScriptRunner};
use crate::poller::{Config, MessageSink, RuleTriage, Runner, SystemHostProbe};
use crate::tmux::SystemTmux;

/// `fleet-poll.py`'s arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PollArgs {
    /// `--once`: one cycle, then exit.
    pub once: bool,
    /// `--interval N`, as typed: seconds between cycles; callers default it
    /// to [`configured_interval`] (#11369).
    pub interval: String,
    /// `--dry-run`: one cycle that prints, writes no file and sends no keys.
    pub dry_run: bool,
    /// `--shadow`: writes only `<inbox>/shadow/`, takes no lock, sends no
    /// keys and relaunches nothing (#9779).
    pub shadow: bool,
}

/// The poller configuration for the Architect in `root`; see the module doc.
///
/// # Errors
/// [`VerbError::Usage`] when `ARCHITECT_SESSION` or `ARCHITECT_POLL_SESSION`
/// is not a tmux session name (it holds `:`, `.` or whitespace);
/// [`VerbError::Failed`] when the config dir does not resolve (#11821).
pub fn poll_config(
    root: &Path,
    home: &Path,
    get: &dyn Fn(&str) -> Option<String>,
) -> Result<Config, VerbError> {
    let set = |name: &str| get(name).filter(|v| !v.is_empty());
    // #12433: one derivation (`poller::skip`), shared with the governor.
    let (supervisor, poll_session) = crate::poller::skip::architect_sessions(get);
    for (name, value) in [
        ("ARCHITECT_SESSION", &supervisor),
        ("ARCHITECT_POLL_SESSION", &poll_session),
    ] {
        // #13643: the same rule the relauncher applies before `new-session`.
        if !crate::poller::watchdog::relaunch::is_session_name(value) {
            return Err(VerbError::Usage(format!(
                "{name}={value:?} is not a tmux session name"
            )));
        }
    }
    let lookup = |name: &str| match name {
        // #9822: fleet-poll.py reads only ARCHITECT_INBOX_DIR, so it wins.
        "SUPERVISOR_INBOX_DIR" => set("ARCHITECT_INBOX_DIR").or_else(|| set(name)),
        _ => get(name),
    };
    // #11821: a broken install.toml is a failure to report, not a usage error.
    let mut config =
        Config::from_env(root, home, &lookup).map_err(|e| VerbError::Failed(e.to_string()))?;
    if let Some(file) = set("ARCHITECT_QUIET_SESSIONS_FILE") {
        config.quiet_sessions = PathBuf::from(file);
    }
    Ok(config)
}

/// Runs the poller as `fleet-poll.py` would with `args`, recording each
/// submitted wake through `messages`; see the module doc.
///
/// # Errors
/// [`VerbError::Usage`] for an interval that is not a positive whole number;
/// [`VerbError::Failed`] when another poller holds the lock, the inbox cannot
/// be written, or a single run's cycle fails or is incomplete.
pub fn poll(args: &PollArgs, config: &Config, messages: &dyn MessageSink) -> Result<(), VerbError> {
    let mut config = config.clone();
    config.shadow = args.shadow;
    let result = with_live_runner(&config, args.dry_run, messages, &mut |runner| {
        if args.once || args.dry_run {
            runner.run_single(&args.interval).map(drop)
        } else {
            runner.run_loop(&args.interval, None)
        }
    });
    result.map_err(run_error)
}

/// What `poll` or `serve` does with the production runner.
pub(crate) type LiveCycle<'f> =
    dyn FnMut(&Runner<'_, SystemTmux, SystemClock>) -> Result<(), RunError> + 'f;

/// The production [`Runner`] for `config` handed to `f`: the real tmux,
/// clock, host, usage probe, notifier, relaunch script, script steps and
/// Slack push. `poll` and `serve` (#9779) share it, so they run one cycle.
pub(crate) fn with_live_runner(
    config: &Config,
    dry_run: bool,
    messages: &dyn MessageSink,
    f: &mut LiveCycle<'_>,
) -> Result<(), RunError> {
    let tmux = config
        .tmux_socket
        .as_ref()
        .map_or_else(SystemTmux::new, SystemTmux::with_socket);
    // #9801: the real usage probe (usage-probe.sh) and macOS notifier.
    let usage_probe = ScriptProbe::new(&config.usage);
    // #9779: the watchdog relaunches through the Python session-relaunch.sh.
    let relauncher = ScriptRelauncher {
        tmux: &tmux,
        runner: &SystemScriptRunner,
        script: config.relaunch_script.clone(),
        session: config.supervisor.clone(),
        root: config.root.clone(),
        timeout: RELAUNCH_TIMEOUT,
    };
    // df-T7i P1b: the run_* scripts, zone watch and self-refresh start.
    let steps = ScriptSteps::new(&SystemSubprocess, config);
    // #12301 wire-1: the host steps run on the real machine. An unset or
    // empty HOME falls back to the passwd entry; with no home at all the
    // poller still runs every other step and each cycle alerts (failing set)
    // rather than stop the pane watch and the wake too.
    let env = |k: &str| std::env::var(k).ok();
    let sleep = |secs: u32| std::thread::sleep(Duration::from_secs(u64::from(secs)));
    let reader = run_rate_limit;
    let steps = match resolve_home(std::env::var_os("HOME"), passwd_home) {
        Some(home) => steps.with_host(HostSteps {
            run: &SystemSubprocess,
            gh_reader: &reader,
            sleep: &sleep,
            env: &env,
            paths: HostPaths::resolve(&config.root, &home, &env),
        }),
        None => {
            let why = "no home directory: HOME is unset or empty and the passwd entry names none";
            tracing::error!("{why}: the poller's host steps are off");
            steps.with_host_off(format!("{why}; the host steps are off"))
        }
    };
    // #9779 D5t: the owner push; sends only with ARCHITECT_PUSH_CHANNEL=slack.
    let slack = SlackDm {
        curl: &SystemCurl,
        token: &env_token,
        url: SLACK_POST_URL.to_owned(),
        timeout: SEND_TIMEOUT,
    };
    // See MB1595: alert_triage.py's rules, not wake-for-all.
    let triage = RuleTriage {
        rules: config.triage_rules.clone(),
        schedule: config.il_schedule.clone(),
        ..RuleTriage::default()
    };
    let runner = Runner {
        tmux: &tmux,
        clock: &SystemClock,
        probe: &SystemHostProbe,
        triage: &triage,
        config,
        usage_probe: &usage_probe,
        notifier: &Osascript::default(),
        messages,
        relauncher: Some(&relauncher),
        steps: Some(&steps),
        pusher: Some(&slack),
        dry_run,
    };
    f(&runner)
}

/// The `local/architect.json` key holding the poll cadence in whole seconds.
pub const POLL_INTERVAL_KEY: &str = "poll_interval_s";

/// The cadence when `local/architect.json` names none; `architect_config.py`'s
/// `DEFAULT_POLL_INTERVAL_S`.
pub const DEFAULT_POLL_INTERVAL_S: u64 = crate::architect_config::DEFAULT_POLL_INTERVAL_S;

/// The poll interval, as `--interval` text, every start path shares.
///
/// Why: #11369 — the shell start scripts, `fleet-poll.py` and `tm architect
/// poll` each carried their own default, so the running cadence depended on
/// who started the poller.
/// What: [`POLL_INTERVAL_KEY`] as [`crate::architect_config::load`] resolves
/// it, so the poller starts only on a config the bundled `architect_config.py`
/// accepts as a whole.
/// Test: `configured_interval_reads_architect_json`,
/// `configured_interval_refuses_a_config_the_loader_refuses` (tests/verbs_poll.rs);
/// the cross-path parity test lives in `tm`'s `commands/architect.rs`.
///
/// # Errors
/// [`VerbError::Usage`] with the loader's message (path and key, never the
/// value) for any config the loader refuses.
pub fn configured_interval(
    root: &Path,
    get: &dyn Fn(&str) -> Option<String>,
) -> Result<String, VerbError> {
    // #12433: the one loader, not a reader that checked only this key.
    crate::architect_config::load(root, get)
        .map(|c| c.poll_interval_s.to_string())
        .map_err(|e| VerbError::Usage(e.to_string()))
}

/// A bad interval is a usage error, as argparse's `type=int` makes it.
pub(crate) fn run_error(e: RunError) -> VerbError {
    match e {
        RunError::Config(c) => VerbError::Usage(c.to_string()),
        other => VerbError::Failed(other.to_string()),
    }
}
