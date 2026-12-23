//! The poll loop: `fleet-poll.py`'s `main` and the write half of `cycle`
//! (988152c lines 1572-1636).
//!
//! Why: the loop must keep every alert it found and every wake it owes
//! across a crash, an unreadable file or a failed write, and never spin
//! (#9171 A3b-2, plan AC3 and AC4).
//! What: [`Runner::run_once`] runs one cycle on a copy of the state: collect
//! and dedup, append the new alerts to `alerts.jsonl`, triage, wake, log,
//! then commit the copy and save it. After the append, each `architect_*`
//! alert is a macOS notification; a failed one is a `notify ERROR` log line
//! and changes nothing (#9801). Any failure before the commit (a
//! sensor, the append, a phase hook) commits nothing, so the same alerts
//! come out again next cycle; dedup keys repeat identically. The one
//! exception is the usage state: a `/usage` probe that started stays
//! recorded in memory, so a failing cycle never repeats it (#9801); a live
//! single run also saves that record before the probe starts (#12301). A `list-panes`
//! failure logs `panes=? ERROR ...; cycle skipped`. [`Runner::run_loop`]
//! checks the interval before any tmux call, takes `poll.lock`, loads the
//! state ([`PollSession::load`]) and sleeps the interval exactly once after
//! every cycle, whatever the cycle did. Every cycle also logs each bad
//! `Config::problems` entry with the sensor it turned off. A dry run takes no lock, writes no
//! file, sends no keys and runs one cycle. No signal handler (A3 ruling Q8).
//! [`Runner::run_single`] is `--once`: the same start, one cycle, no sleep,
//! and an error for a skipped or unsaved cycle, or for any `Config::problems`
//! entry, which the loop only logs (#9822).
//! A dry run also prints the shadow keys marker, a `would alert key:` JSON line
//! after each `would alert:` and a `would wake key:` line per woken alert,
//! so the shadow record never rebuilds keys from display text (MB1595).
//! #12301: when `rc-restore.sh` typed into the Architect's box, the wake and
//! the self-refresh wait a cycle ([`ARCH_RAN_WAKE`]).
//! Test: `tests/cycle_loop.rs`, `tests/state_session.rs`, `tests/verbs_poll.rs`,
//! `dry_run_prints_structured_alert_and_wake_keys`,
//! `live_cycle_runs_architect_rc_and_raises_rc_restored`.

use std::fs;
use std::io;
use std::time::Duration;

use super::config::Config;
use super::cycle::{Sensors, Stopped, collect};
use super::digest::WakeItem;
use super::dry_keys::{alert_key_line, wake_key_lines};
use super::host::HostProbe;
use super::laps::write_or_warn;
use super::lock::PollLock;
use super::messages::MessageSink;
use super::probe_record::RecordedProbe;
use super::pyfmt::py_int;
use super::self_refresh::self_refresh_step;
use super::session::PollSession;
use super::shadow::prepare_shadow;
use super::sink::{append_alerts, append_log};
use super::slack::PushSender;
use super::state::{PollState, save_state};
use super::steps::notify_macos::{Notifier, notifies, notify_watchdog_alerts};
use super::steps::scripts::ScriptSteps;
use super::steps::usage::ProbeLauncher;
use super::triage::Triage;
use super::wake::{WakeContext, Waker, dispatch_wake_with};
use super::watchdog::Relauncher;
use crate::classify::Alert;
use crate::classify::alerts::iso;
use crate::clock::Clock;
use crate::error::{ConfigError, RunError};
use crate::tmux::Tmux;

/// The wake phrase of a cycle in which `rc-restore.sh` typed into the
/// Architect's box (#12301).
pub const ARCH_RAN_WAKE: &str = "deferred: architect rc-restore typed this cycle";

/// A point in [`Runner::run_once_with`] where a test can stop the run, as a
/// kill would.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// The new alerts are in `alerts.jsonl`; nothing is committed or saved.
    AlertsAppended,
    /// The state is committed and saved.
    StateSaved,
}

/// What one cycle did.
#[derive(Debug, Default)]
pub struct CycleSummary {
    /// The cycle's new alerts.
    pub new: Vec<Alert>,
    /// Alerts dropped as repeats.
    pub suppressed: usize,
    /// How many new alerts triage sent to the Architect.
    pub woken: usize,
    /// How many new alerts triage only logged.
    pub logged: u64,
    /// The wake phrase; `None` when the cycle was skipped.
    pub wake: Option<String>,
    /// Why the cycle was skipped (the `list-panes` error), when it was.
    pub skipped: Option<String>,
}

/// `--interval`: whole seconds, at least 1.
///
/// # Errors
/// [`ConfigError`] for zero, a negative number, or text Python's `int()`
/// rejects. The prototype accepts 0 and then spins.
pub fn parse_interval(text: &str) -> Result<Duration, ConfigError> {
    match py_int(text) {
        Some(n) if n > 0 => Ok(Duration::from_secs(n.unsigned_abs())),
        _ => Err(ConfigError {
            name: "interval",
            value: text.to_owned(),
            want: "positive whole number of seconds",
        }),
    }
}

/// What a bad environment variable turns off (see [`Config::problems`]).
fn sensor_off(name: &str) -> &'static str {
    match name {
        "LOAD_FACTOR" => "host alerts (load, disk, swap, band)",
        "PANE_CTX_WINDOW" => "pane ctx",
        _ => "self_ctx",
    }
}

/// #9801: a `/usage` probe launched in a cycle that then failed has already
/// typed into a pane, so its record (the `usage` state with the new
/// `last_probe`) survives the discarded copy; otherwise the probe repeats
/// every cycle and the three-try cap never holds. A copy whose `last_probe`
/// is unchanged, and the rest of the copy, are dropped as before.
fn carry_usage(session: &mut PollSession, next: &PollState) {
    let probe = |s: &PollState| {
        s.other
            .get("usage")
            .and_then(|u| u.get("last_probe"))
            .cloned()
    };
    if probe(next) != probe(&session.state)
        && let Some(usage) = next.other.get("usage")
    {
        session
            .state
            .other
            .insert("usage".to_owned(), usage.clone());
    }
}

/// Everything the loop runs on.
pub struct Runner<'a, T: Tmux + ?Sized, C: Clock + ?Sized> {
    /// The tmux server holding the fleet.
    pub tmux: &'a T,
    /// Time, the pointer's stamp and every sleep.
    pub clock: &'a C,
    /// The host sensors.
    pub probe: &'a dyn HostProbe,
    /// Which new alerts wake the Architect.
    pub triage: &'a dyn Triage,
    /// Paths and thresholds.
    pub config: &'a Config,
    /// Starts the usage step's `/usage` probe (#9801).
    pub usage_probe: &'a dyn ProbeLauncher,
    /// Shows the macOS notification for `architect_*` alerts (#9801).
    pub notifier: &'a dyn Notifier,
    /// Records each submitted wake (#9167).
    pub messages: &'a dyn MessageSink,
    /// The watchdog's relaunch path; `None` turns the watchdog off (#9779).
    pub relauncher: Option<&'a dyn Relauncher>,
    /// The run_* scripts, the zone watch and the self-refresh start, through
    /// one subprocess seam; `None` turns them off (df-T7i P1b; tests).
    pub steps: Option<&'a ScriptSteps<'a>>,
    /// Sends the owner push (#9779 D5t); never called in a dry or shadow run.
    pub pusher: Option<&'a dyn PushSender>,
    /// One cycle that writes nothing and sends nothing.
    pub dry_run: bool,
}

impl<T: Tmux + ?Sized, C: Clock + ?Sized> Runner<'_, T, C> {
    /// True when the run must act on nothing: a dry run, or a shadow run
    /// (#9779: no keys, no relaunch, no notification, no probe).
    fn hands_off(&self) -> bool {
        self.dry_run || self.config.shadow
    }

    /// One cycle; see the module docs.
    ///
    /// # Errors
    /// As [`Runner::run_once_with`].
    pub fn run_once(&self, session: &mut PollSession) -> Result<CycleSummary, RunError> {
        self.run_once_with(session, &mut |_| Ok(()))
    }

    /// One cycle, calling `hook` at each [`Phase`]; an error from `hook`
    /// stops the run there. Every error is also logged.
    ///
    /// # Errors
    /// [`RunError::Cycle`] (a sensor failed), [`RunError::Io`] (the append
    /// or a hook failed): nothing was committed. [`RunError::State`]: the
    /// alerts were written and the state is committed in memory, not saved.
    pub fn run_once_with(
        &self,
        session: &mut PollSession,
        hook: &mut dyn FnMut(Phase) -> io::Result<()>,
    ) -> Result<CycleSummary, RunError> {
        let now = self.clock.now_unix();
        let mut log = Vec::new();
        session.retry_load(self.config, self.dry_run, now, &mut log);
        // #9171: a bad variable is reported by every cycle, not once at loop
        // start, so a quiet summary never reads as a healthy sensor.
        log.extend(
            self.config
                .problems
                .iter()
                .map(|p| format!("config ERROR {p}; {} off", sensor_off(p.name))),
        );
        let result = self.cycle(session, now, &mut log, hook);
        if let Err(e) = &result {
            log.push(format!("ERROR {e}"));
        }
        self.write_log(&log);
        result
    }

    fn cycle(
        &self,
        session: &mut PollSession,
        now: f64,
        log: &mut Vec<String>,
        hook: &mut dyn FnMut(Phase) -> io::Result<()>,
    ) -> Result<CycleSummary, RunError> {
        // #12301: a live single run saves the probe's record before it starts.
        let state_file = (!session.save_blocked()).then(|| self.config.state());
        let recorded = session.record_probes.then_some(RecordedProbe {
            inner: self.usage_probe,
            base: &session.state,
            file: state_file,
        });
        let usage_probe: &dyn ProbeLauncher = match &recorded {
            Some(probe) => probe,
            None => self.usage_probe,
        };
        let sensors = Sensors {
            tmux: self.tmux,
            probe: self.probe,
            config: self.config,
            usage_probe,
            dry_run: self.hands_off(),
            relauncher: self.relauncher,
            steps: self.steps,
            pusher: self.pusher,
        };
        // #9171 A3b-2: work on a copy; nothing is committed before the append.
        let mut next = session.state.clone();
        let found = match collect(sensors, &mut session.transcripts, &mut next, now) {
            Ok(found) => found,
            Err(Stopped::ListPanes(e)) => {
                log.push(format!("panes=? ERROR {e}; cycle skipped"));
                return Ok(CycleSummary {
                    skipped: Some(e.to_string()),
                    ..CycleSummary::default()
                });
            }
            Err(Stopped::Failed(e, lines)) => {
                log.extend(lines);
                carry_usage(session, &next);
                return Err(e.into());
            }
        };
        log.extend(found.log);
        let mut laps = found.laps;
        let phase = |p: Phase| {
            move |source| RunError::Io {
                what: format!("phase {p:?}"),
                source,
            }
        };
        if self.dry_run {
            // MB1595 fix round: the structured keys the shadow record reads.
            log.push(format!("  {}", crate::sched::shadow::KEYS_MARKER));
            for a in &found.new {
                log.push(format!("  would alert: {}", a.display));
                log.push(alert_key_line(a));
                if notifies(a) {
                    log.push(format!("  would notify: {}", a.display)); // #9801
                }
            }
        } else {
            if let Err(source) = append_alerts(&self.config.alerts(), &found.new) {
                carry_usage(session, &next);
                return Err(RunError::Io {
                    what: "append alerts".to_owned(),
                    source,
                });
            }
            if self.config.shadow {
                // #9779: a shadow run notifies nobody; it logs what it would.
                let would = found.new.iter().filter(|a| notifies(a));
                log.extend(would.map(|a| format!("  would notify: {}", a.display)));
            } else {
                // #9801: notify_macos after the append; a failure is a log line.
                log.extend(notify_watchdog_alerts(self.notifier, &found.new));
            }
        }
        if let Err(source) = hook(Phase::AlertsAppended) {
            carry_usage(session, &next);
            return Err(phase(Phase::AlertsAppended)(source));
        }
        let (woken, logged) = self
            .triage
            .triage(&found.new, now, &mut next, self.hands_off());
        laps.lap("triage");
        if self.dry_run {
            // See MB1595: the shadow's parity leaves these wakes out.
            let haiku = self.triage.haiku_woken();
            log.push(format!("  triage haiku-path wakes: {haiku}"));
            log.extend(wake_key_lines(&woken, &self.triage.haiku_keys()));
        }
        let alerts = self.config.alerts();
        let waker = Waker {
            tmux: self.tmux,
            clock: self.clock,
            alerts: &alerts,
            dry_run: self.hands_off(),
            messages: self.messages,
        };
        // df-T7i P1b: the digest, the self-clear marker and the D39 record.
        let items: Vec<WakeItem> = woken.iter().map(WakeItem::from).collect();
        let ctx = WakeContext {
            woken: &items,
            messages: Some(&self.config.pm_messages),
            alerts: Some(&alerts),
            suppress: Some(&self.config.wake_suppress),
            wake_alert: Some(&self.config.wake_alert),
        };
        let wake = if found.arch_ran {
            // #12301: rc-restore.sh typed into the box this cycle; the wake is
            // owed and waits for the next one (fleet-poll.py's arch_ran).
            let n = woken.len() as u64;
            let hands_off = self.hands_off();
            dispatch_wake_with(
                &mut next,
                n,
                Some(logged),
                hands_off,
                self.clock,
                &ctx,
                |_, _, _| Ok(ARCH_RAN_WAKE.to_owned()),
            )
        } else {
            waker.dispatch_as(
                &self.config.supervisor,
                &mut next,
                &found.panes,
                woken.len() as u64,
                Some(logged),
                &ctx,
            )
        };
        // df-T7i P1b (D22): never type into the box twice in a cycle.
        let mut watch_phrase = found.watch_phrase;
        let typed = wake.starts_with("sent") || found.arch_ran;
        if let Some(steps) = self.steps.filter(|_| !typed) {
            let phrase = self_refresh_step(
                &mut next.other,
                self.config,
                self.tmux,
                steps.runner,
                &found.panes,
                now,
                self.hands_off(),
                log,
            );
            watch_phrase = format!("{watch_phrase} {phrase}").trim_end().to_owned();
        }
        laps.lap("wake");
        let line = format!(
            // #12294 C4a: `wake_level=` before `wake=`, as the freeze's cycle line.
            "panes={} new={} woken={} logged={logged} suppressed={} wake_level={} wake={wake} {}",
            found.watched,
            found.new.len(),
            woken.len(),
            found.suppressed,
            super::wake::wake_level(&wake),
            watch_phrase
        );
        log.push(line.trim_end().to_owned());
        session.state = next;
        // A dry run saves only to its own ARCHITECT_DRY_RUN_STATE file, and
        // never over one it could not read.
        // See #11616
        let save_to = if session.save_blocked() {
            None
        } else if self.dry_run {
            self.config.dry_run_state.clone()
        } else {
            Some(self.config.state())
        };
        if let Some(path) = save_to {
            save_state(&path, &session.state)?;
            hook(Phase::StateSaved).map_err(phase(Phase::StateSaved))?;
        }
        // #13397: diagnostics only; a failed write never fails the cycle.
        write_or_warn(self.config, &laps, &mut session.phase_log_warned, log);
        Ok(CycleSummary {
            new: found.new,
            suppressed: found.suppressed,
            woken: woken.len(),
            logged,
            wake: Some(wake),
            skipped: None,
        })
    }

    /// Writes `lines` to `poll.log`, or prints them in a dry run.
    fn write_log(&self, lines: &[String]) {
        let now = self.clock.now_unix();
        for line in lines {
            if self.dry_run {
                if line.starts_with("  ") {
                    println!("{line}");
                } else {
                    println!("{} {line}", iso(now));
                }
            } else if let Err(e) = append_log(&self.config.log(), now, line) {
                tracing::warn!(error = %e, line, "poll.log append failed");
            }
        }
    }

    /// The loop: `interval` is checked first, then the lock is taken and the
    /// state loaded; each cycle is followed by one sleep of the interval.
    /// `cycles` bounds the loop (`None` runs until the process ends). A dry
    /// run returns after one cycle and no sleep.
    ///
    /// # Errors
    /// [`RunError::Config`] for a bad interval, [`RunError::AlreadyRunning`]
    /// when another poller holds the lock, [`RunError::Io`] when the inbox or
    /// lock cannot be made. A failed cycle is logged, never returned.
    pub fn run_loop(&self, interval: &str, cycles: Option<u64>) -> Result<(), RunError> {
        let every = parse_interval(interval)?;
        let (_lock, mut session) = self.start(every)?;
        let mut done = 0u64;
        loop {
            // #9171 AC4: a failed cycle is already logged; it never skips the sleep.
            let _ = self.run_once(&mut session);
            if self.dry_run {
                return Ok(());
            }
            self.clock.sleep(every);
            done += 1;
            if cycles.is_some_and(|n| done >= n) {
                return Ok(());
            }
        }
    }

    /// `fleet-poll.py --once` / `--dry-run`: the loop's start, one cycle and no
    /// sleep, failing closed where the prototype logs and exits 0 (#9822).
    ///
    /// # Errors
    /// As [`Runner::run_loop`] before the cycle; then the cycle's own error,
    /// or [`RunError::Incomplete`] when tmux could not list panes or the
    /// state could not be read and so was not saved. [`RunError::BadConfig`]
    /// (before the lock or any file) when `Config::problems` is not empty.
    pub fn run_single(&self, interval: &str) -> Result<CycleSummary, RunError> {
        let every = parse_interval(interval)?;
        // #9822: a bad variable turns a sensor off; a single run refuses to
        // report that as success. The loop keeps running with the sensor off.
        if !self.config.problems.is_empty() {
            let list: Vec<String> = self
                .config
                .problems
                .iter()
                .map(|p| format!("{p}; {} would be off", sensor_off(p.name)))
                .collect();
            return Err(RunError::BadConfig(list.join("; ")));
        }
        let (_lock, mut session) = self.start(every)?;
        // #12301: each `--once` is a new process, so the scripts' clocks are a
        // file, used only while `_lock` is held; a dry or shadow run has none.
        if let Some(steps) = self.steps.filter(|_| !self.hands_off()) {
            let now = self.clock.now_unix();
            let line = steps.share_clocks(self.config.script_clocks(), now);
            self.write_log(line.as_slice());
        }
        session.record_probes = !self.hands_off(); // #12301
        let summary = self.run_once(&mut session)?;
        if let Some(why) = &summary.skipped {
            return Err(RunError::Incomplete(format!(
                "tmux could not list panes: {why}"
            )));
        }
        if !self.dry_run && session.save_blocked() {
            return Err(RunError::Incomplete(format!(
                "{} could not be read, so it was not saved",
                self.config.state().display()
            )));
        }
        Ok(summary)
    }

    /// Takes the lock (not in a dry or shadow run), loads the state and logs
    /// the start. `tm architect serve` holds the returned lock for its life.
    ///
    /// # Errors
    /// [`RunError::AlreadyRunning`] when another poller holds the lock;
    /// [`RunError::Io`] when the inbox, shadow dir or lock cannot be made.
    pub fn start(&self, every: Duration) -> Result<(Option<PollLock>, PollSession), RunError> {
        let mut seeded = Vec::new();
        let lock = if self.dry_run {
            None
        } else if self.config.shadow {
            // #9779: a shadow run takes no lock; it writes only the shadow dir.
            seeded = prepare_shadow(self.config).map_err(|source| RunError::Io {
                what: format!("prepare {}", self.config.shadow_dir().display()),
                source,
            })?;
            None
        } else {
            fs::create_dir_all(&self.config.inbox).map_err(|source| RunError::Io {
                what: format!("create {}", self.config.inbox.display()),
                source,
            })?;
            Some(PollLock::acquire(&self.config.lock())?)
        };
        let (session, mut lines) =
            PollSession::load(self.config, self.dry_run, self.clock.now_unix());
        lines.splice(0..0, seeded);
        if !self.dry_run {
            lines.push(format!("poll start interval={}s", every.as_secs()));
        }
        self.write_log(&lines);
        Ok((lock, session))
    }
}
