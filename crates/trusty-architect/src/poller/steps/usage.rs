//! The poller's usage step: `usage.py`'s `poll_step` and `fleet-poll.py`'s
//! `usage_alerts` wrapper (Architect 0d1ef3b; `usage.py` at the P3 freeze
//! 2088d57a4b since #12030 P3c0).
//!
//! Why: each cycle samples Claude account usage into the ledger and raises
//! `usage` alerts (weekly 80/90%, cutover recommended; no 5h alert since
//! fad85e6a7a), so cutovers can be planned (#9801 slice 1).
//! What: [`poll_step`] samples the statusline cache, decides whether a
//! `/usage` probe is due (on an account change, three tries, else hourly
//! when no fresh reading exists), starts it in the first idle pane through a
//! [`ProbeLauncher`], and returns the alert tuples. [`usage_step`] wraps it
//! for the cycle: alerts become `usage` alerts and a failure is a `poll.log`
//! line, never a stopped cycle. Paths come from [`UsagePaths`], read the way
//! `usage.py` reads them (`USAGE_LEDGER`, `USAGE_STATUSLINE_CACHE`,
//! `USAGE_CLAUDE_JSON`, `CLAUDE_CONFIG_DIR`); no secret is read.
//!
//! Fail-Open Check (#9801): the usage state commits only when the step
//! reaches its probe decision, so a failure before it leaves the stored
//! state as it was. A probe counts (`last_probe`, `tries`) only after the
//! launcher started it; a failed launch is logged and the alerts are kept.
//! The prototype records the probe first and loses the alerts.
//! #12301: a launcher may save that record before the start
//! ([`ProbeLauncher::record`]); when it cannot, no probe starts.
//! Test: `tests/parity_usage.rs`, `tests/usage_ported.rs`,
//! `tests/steps_fail_open.rs`, `tests/steps_cycle.rs`.

mod capture;
pub mod cli;
mod display;
mod format;
mod invalidate;
mod ledger;
mod plan;
pub mod probe;
mod record;
mod utc;
mod zone;

use std::fs::OpenOptions;
use std::io;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde_json::{Map, Value};

pub use self::capture::{parse_reset, parse_usage_capture};
pub use self::display::{dur, in_text, reset_text};
pub use self::format::{format_plan, format_runway, format_summary, hm};
pub use self::invalidate::invalidate_row;
pub use self::ledger::{
    CACHE_MAX_AGE, CacheData, CacheReading, LEDGER_LOCK_WAIT, LedgerRecord, Pct, Reading,
    WRITE_EVERY, append_ledger, detect_account, ledger_lock_path, read_cache, read_ledger,
    rows_from_values,
};
use self::ledger::{latest, truthy};
pub use self::plan::{
    BURN_MIN_RISE, BURN_RELIABLE_SPAN, Burn, Effective, Plan, Projection, Runway, WEEK_WARN,
    Window, burn_rate, effective, plan, project, runway, usage_alerts,
};
pub use self::record::{
    ACCOUNT_CHANGE_WINDOW, CARRYOVER_PCT, CARRYOVER_RESET, Outcome,
    carried_over_from_previous_account, record_outcome, record_reading, refusal_text, sample_cache,
};
pub use self::utc::UtcTime;
pub use self::zone::{Wall, Zone};
use crate::classify::{Alert, BoxReading, PaneInfo, alert};
pub use crate::error::UsageError;
use crate::input::InputState;

/// The `/usage` fallback probe runs at most once per this many seconds.
pub const PROBE_EVERY: f64 = 60.0 * 60.0;
/// A probe still running after this long is killed.
pub const PROBE_DEADLINE: Duration = Duration::from_secs(120);
/// How often the reaper checks whether the probe has exited.
const REAP_POLL: Duration = Duration::from_millis(100);
/// Probe tries after an account change before falling back to hourly.
const PENDING_TRIES: f64 = 3.0;

/// Where the usage step reads and writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsagePaths {
    /// `USAGE_LEDGER`, else `<root>/local/usage/ledger.jsonl`.
    pub ledger: PathBuf,
    /// `USAGE_STATUSLINE_CACHE`, else `<inbox>/statusline-usage.json`.
    pub cache: PathBuf,
    /// `USAGE_CLAUDE_JSON`, else `<CLAUDE_CONFIG_DIR or
    /// ~/.trusty-tools/trusty-mpm/claude-config>/.claude.json`.
    pub claude_json: PathBuf,
    /// `<root>/scripts/usage-probe.sh`.
    pub probe_script: PathBuf,
    /// `<inbox>/usage-probe.log`: the probe's stdout and stderr.
    pub probe_log: PathBuf,
}

impl UsagePaths {
    /// The paths as `usage.py` reads them for the Architect project at
    /// `root`: each variable when set and non-empty, else its default.
    ///
    /// Why: the poller and the `usage` CLI must read one ledger (#12030 P3c3).
    /// What: the claude-config dir is `CLAUDE_CONFIG_DIR`, else
    /// `<config dir>/.trusty-tools/trusty-mpm/claude-config` with the config
    /// dir from [`crate::install_paths::config_dir`] (#11821).
    /// Test: `poller_and_cli_read_the_same_usage_paths`.
    ///
    /// # Errors
    /// As [`crate::install_paths::config_dir`].
    pub fn from_env(
        root: &Path,
        home: &Path,
        get: &dyn Fn(&str) -> Option<String>,
    ) -> Result<Self, crate::install_paths::InstallPathsError> {
        let path = |name: &str, default: PathBuf| {
            get(name)
                .filter(|v| !v.is_empty())
                .map_or(default, PathBuf::from)
        };
        let base = crate::install_paths::config_dir(home, get)?.path;
        let config = base.join(".trusty-tools/trusty-mpm/claude-config");
        let inbox = path("SUPERVISOR_INBOX_DIR", root.join("inbox"));
        let claude_dir = path("CLAUDE_CONFIG_DIR", config);
        Ok(Self {
            ledger: path("USAGE_LEDGER", root.join("local/usage/ledger.jsonl")),
            cache: path(
                "USAGE_STATUSLINE_CACHE",
                inbox.join("statusline-usage.json"),
            ),
            claude_json: path("USAGE_CLAUDE_JSON", claude_dir.join(".claude.json")),
            probe_script: root.join("scripts/usage-probe.sh"),
            probe_log: inbox.join("usage-probe.log"),
        })
    }
}

/// Starts a `/usage` probe in one idle pane.
pub trait ProbeLauncher {
    /// Starts the probe for `account` in `session`'s `pane` and returns once
    /// it is running; its reading lands in the ledger by itself.
    ///
    /// # Errors
    /// The probe could not be started.
    fn launch(&self, session: &str, pane: &str, account: &str) -> io::Result<()>;

    /// Saves `usage`, the `usage` state that counts the probe about to start;
    /// called again with the uncounted state when that start failed. The
    /// default saves nothing: the caller commits the state after the cycle.
    ///
    /// # Errors
    /// The record could not be saved; the probe must not start.
    fn record(&self, _usage: &Map<String, Value>) -> io::Result<()> {
        Ok(())
    }
}

/// The real launcher: `usage-probe.sh <session> <pane> <account>` in a new
/// session, stdin closed, output appended to `usage-probe.log`, reaped by a
/// thread when it exits (the prototype's `Popen(..., start_new_session=True)`).
/// The thread kills the probe's process group when it is still running after
/// [`PROBE_DEADLINE`] (the prototype never waits).
#[derive(Debug, Clone)]
pub struct ScriptProbe {
    script: PathBuf,
    log: PathBuf,
    deadline: Duration,
}

impl ScriptProbe {
    /// The launcher for `paths`' probe script and log.
    pub fn new(paths: &UsagePaths) -> Self {
        Self {
            script: paths.probe_script.clone(),
            log: paths.probe_log.clone(),
            deadline: PROBE_DEADLINE,
        }
    }

    /// The same launcher with another deadline.
    #[must_use]
    pub fn with_deadline(mut self, deadline: Duration) -> Self {
        self.deadline = deadline;
        self
    }
}

impl ProbeLauncher for ScriptProbe {
    fn launch(&self, session: &str, pane: &str, account: &str) -> io::Result<()> {
        let log = OpenOptions::new()
            .append(true)
            .create(true)
            .open(&self.log)?;
        let mut cmd = Command::new(&self.script);
        cmd.args([session, pane, account])
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log);
        // SAFETY: setsid is async-signal-safe and touches no parent memory.
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = cmd.spawn()?;
        // Reap it when it exits, or kill its process group at the deadline
        // (#9801); a failed thread spawn leaves a zombie until the poller
        // exits, never a failed probe.
        let deadline = self.deadline;
        let _ = std::thread::Builder::new()
            .name("usage-probe-reaper".to_owned())
            .spawn(move || reap(&mut child, deadline));
        Ok(())
    }
}

/// Waits for `child` to exit; at `deadline` kills its process group (it is a
/// session leader, so its pid is the group id) and reaps it.
fn reap(child: &mut Child, deadline: Duration) {
    let end = Instant::now() + deadline;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) if Instant::now() < end => std::thread::sleep(REAP_POLL),
            Ok(None) => break,
            Err(_) => return,
        }
    }
    if let Ok(pid) = i32::try_from(child.id()) {
        // SAFETY: kill(2) on a process group this launcher created.
        unsafe {
            libc::kill(-pid, libc::SIGKILL);
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// A launcher for tests: records each launch; [`RecordingProbe::failing`]
/// also refuses each one.
#[derive(Debug, Default)]
pub struct RecordingProbe {
    launched: Mutex<Vec<[String; 3]>>,
    fail: bool,
}

impl RecordingProbe {
    /// A launcher whose every launch fails (after being recorded).
    pub fn failing() -> Self {
        Self {
            fail: true,
            ..Self::default()
        }
    }

    /// Every `[session, pane, account]` launched, oldest first.
    pub fn launched(&self) -> Vec<[String; 3]> {
        self.launched
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl ProbeLauncher for RecordingProbe {
    fn launch(&self, session: &str, pane: &str, account: &str) -> io::Result<()> {
        self.launched
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push([session, pane, account].map(str::to_owned));
        if self.fail {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "usage-probe.sh: no such file (recording probe)",
            ));
        }
        Ok(())
    }
}

/// A pane a `/usage` probe may type into: an empty or suggestion box, not
/// busy, no dialog, Remote Control up and no usage limit on screen.
pub fn probe_idle(info: &PaneInfo) -> bool {
    matches!(
        info.box_reading,
        BoxReading::Input(InputState::Empty | InputState::Suggestion)
    ) && !info.busy
        && info.dialog.is_none()
        && !info.rc_failed
        && info.limit.is_none()
}

/// What one [`poll_step`] did after its probe decision.
#[derive(Debug)]
pub struct Polled {
    /// The alert tuples, or why they could not be computed.
    pub alerts: Result<Vec<(String, String)>, UsageError>,
    /// The probe launch that failed, when one did.
    pub launch_error: Option<io::Error>,
}

fn num(st: &Map<String, Value>, key: &str) -> Result<f64, UsageError> {
    match st.get(key) {
        None => Ok(0.0),
        Some(Value::Bool(b)) => Ok(f64::from(u8::from(*b))),
        Some(Value::Number(n)) => n.as_f64().ok_or(UsageError::OutOfRange),
        Some(v) => Err(UsageError::WrongType {
            key: format!("usage.{key}"),
            value: v.to_string(),
            want: "a number",
        }),
    }
}

/// Records the probe (`probed`), then starts it in `[session, pane, account]`.
/// A failed start puts the record back to `unprobed`, so it is tried again.
///
/// # Errors
/// The record was not saved (nothing started), or the probe did not start.
fn start_probe(
    launcher: &dyn ProbeLauncher,
    [session, pane, account]: [&str; 3],
    unprobed: &Map<String, Value>,
    probed: &Map<String, Value>,
) -> io::Result<()> {
    // #12301: record first; a later process must see a probe that typed.
    launcher
        .record(probed)
        .map_err(|e| io::Error::other(format!("not started, its record was not saved: {e}")))?;
    launcher
        .launch(session, pane, account)
        .map_err(|e| match launcher.record(unprobed) {
            Ok(()) => e,
            Err(r) => io::Error::other(format!("{e}; the failed start stays recorded: {r}")),
        })
}

/// `poll_step(state, now, idle_panes, dry_run, launcher)` over the poll
/// state's other keys (`state["usage"]`). See the module docs for the
/// commit rule.
///
/// # Errors
/// A failure before the probe decision (claude.json is read leniently): an
/// unreadable ledger, a cache that raises, a failed ledger append, a
/// malformed `usage` state. `state` is then unchanged apart from an empty
/// `usage` object where there was none.
pub fn poll_step(
    paths: &UsagePaths,
    launcher: &dyn ProbeLauncher,
    state: &mut Map<String, Value>,
    now_ts: f64,
    idle: &[(String, String)],
    dry_run: bool,
) -> Result<Polled, UsageError> {
    let stored = state
        .entry("usage")
        .or_insert_with(|| Value::Object(Map::new()));
    let mut st = match stored {
        Value::Object(m) => m.clone(),
        other => {
            return Err(UsageError::WrongType {
                key: "usage".to_owned(),
                value: other.to_string(),
                want: "an object",
            });
        }
    };
    let now = UtcTime::from_unix(now_ts)?;
    let Some(acct) = detect_account(&paths.claude_json) else {
        return Ok(Polled {
            alerts: Ok(Vec::new()),
            launch_error: None,
        });
    };
    if st.get("account").and_then(Value::as_str) != Some(acct.as_str()) {
        let pending = st.get("account").is_some_and(|v| !v.is_null());
        st.insert("account".to_owned(), Value::String(acct.clone()));
        st.insert("since".to_owned(), now_ts.into());
        st.insert("tries".to_owned(), 0.into());
        st.insert("pending".to_owned(), pending.into());
    }
    let mut rows = read_ledger(&paths.ledger)?;
    if !dry_run {
        sample_cache(paths, now, Some(&rows))?;
        rows = read_ledger(&paths.ledger)?;
    }
    let fresh = match latest(&rows, &acct) {
        Some(last) if last.not_manual() => {
            let ts = last.time()?;
            ts.timestamp() >= num(&st, "since")? - 60.0 && now.seconds_since(ts) < PROBE_EVERY
        }
        _ => false,
    };
    let pending = st.get("pending").is_some_and(truthy);
    if pending && fresh {
        st.insert("pending".to_owned(), false.into());
    }
    let pending = pending && !fresh;
    let tries = num(&st, "tries")?;
    let due = (pending && tries < PENDING_TRIES)
        || (!fresh && now_ts - num(&st, "last_probe")? >= PROBE_EVERY);
    let alerts = usage_alerts(&rows, now, &acct);
    let mut launch_error = None;
    if let (true, Some((session, pane)), false) = (due, idle.first(), dry_run) {
        // #9801: a probe counts only once it started (the prototype counts first).
        let next = match st.get("tries") {
            Some(Value::Number(n)) if n.is_f64() => Value::from(tries + 1.0),
            _ => Value::from(tries as i64 + 1),
        };
        let mut probed = st.clone();
        probed.insert("last_probe".to_owned(), now_ts.into());
        probed.insert("tries".to_owned(), next);
        match start_probe(launcher, [session, pane, &acct], &st, &probed) {
            Ok(()) => st = probed,
            Err(e) => launch_error = Some(e),
        }
    }
    state.insert("usage".to_owned(), Value::Object(st));
    Ok(Polled {
        alerts,
        launch_error,
    })
}

/// `fleet-poll.py`'s `usage_alerts`: one `usage` alert per tuple, and a
/// `poll.log` line (no alert) for each failure. Never fails the cycle.
pub fn usage_step(
    paths: &UsagePaths,
    launcher: &dyn ProbeLauncher,
    state: &mut Map<String, Value>,
    now: f64,
    idle: &[(String, String)],
    dry_run: bool,
) -> (Vec<Alert>, Vec<String>) {
    let mut log = Vec::new();
    let polled = match poll_step(paths, launcher, state, now, idle, dry_run) {
        Ok(p) => p,
        Err(e) => return (Vec::new(), vec![format!("usage sampler ERROR {e}")]),
    };
    if let Some(e) = polled.launch_error {
        log.push(format!("usage probe ERROR {e}"));
    }
    let alerts = match polled.alerts {
        Ok(found) => found
            .iter()
            .map(|(fp, detail)| alert("usage", fp, detail, "", "", now))
            .collect(),
        Err(e) => {
            log.push(format!("usage sampler ERROR {e}"));
            Vec::new()
        }
    };
    (alerts, log)
}
