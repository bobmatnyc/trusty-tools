//! One poll cycle up to dedup: `fleet-poll.py`'s `cycle` (988152c lines
//! 1482-1591), core steps only.
//!
//! Why: the cycle turns the fleet's panes, hook events and host sensors into
//! the new alerts of this tick; the run around it writes them, wakes the
//! Architect and saves the state (#9171 A3b-2).
//! What: [`collect`] lists the panes, renames `tm-*` windows, and for each
//! watched pane either raises `exited` (a shell pane) or captures, parses,
//! fills ctx from the pane's own transcript when the status line has none,
//! and evaluates it. It then raises `exited` for each vanished session,
//! adds the fleet plan, events, host and self-ctx alerts, drops `idle` alerts
//! of quiet sessions, and dedups. Test-fixture sessions never raise `exited`.
//! It runs the usage step after the fleet plan (#9801 slice 1).
//! df-T7i P1b adds the completion alerts (each pane, and the Architect's
//! own outside a dry run), the queued ctx-cycle failures, the `run_*`
//! scripts and the zone watch (outside a dry run) and the selftest alert.
//! #11540 adds the ledger shim (live and shadow; its failures are `failing`).
//! #11541 review: the last self-refresh fault and the Architect pane's own
//! capture or self-ctx read failures are `self_refresh` alerts in `failing`.
//! #11826 (parity window 7) adds `owner_wont_do` and the `user_state` step.
//! MB1595 adds the PM-message intake (`pm_message`); PR-B2 the tm health
//! `dep_degraded` step; the MB1595 fix round the `token` watcher.
//! #11881 adds the six other owner kinds the script raises (`owner_kinds`).
//! #12301 wire-1 adds the ported host steps in the script's order (see
//! `cycle_host`): the Architect's rc and name before the pane loop,
//! account_change after usage, gh_limit, svc_probe and id_headroom after the
//! ctx-cycle queue, and tailscale after the host alerts. Wire-2 logs the
//! intake's held messages to `triage.jsonl`; a failed write is one
//! `pm_intake` alert in the failing set (`pm_intake_step`).
//! Steps owned elsewhere are left out: dashboard, the owner_* steps not
//! ported yet, auto_sleep and triage rules (#9801); the watchdog and Remote
//! Control (#9779).
//! Test: `tests/cycle_ported.rs` (the prototype's cycle tests, by name),
//! `cycle_falls_back_to_transcript_when_status_ctx_is_none`,
//! `failed_cycle_commits_nothing`, `tests/cycle_host_steps.rs`,
//! `tests/pm_intake_wire2.rs`, `tests/cycle_pm_intake.rs`.

use std::collections::BTreeMap;

use super::architect::is_shell;
use super::completion::{completion_alerts, il_task_complete_for};
use super::config::Config;
use super::ctx::TranscriptCtx;
use super::cycle_host::{
    ArchitectPane, account_step, architect_steps, host_off_alert, quota_steps, script_clocks_alert,
    tailscale_step,
};
use super::dep_health::{dep_health_step, read_tm_health};
use super::dry_keys::{pm_intake_line, wall_ms};
use super::effort_step::effort_alerts;
use super::events::read_events_with;
use super::host::{HostProbe, host_alerts};
use super::inbox_alerts::{ctx_cycle_alerts, selftest_alerts};
use super::laps::Laps;
use super::listing::{Pane, capture, list_panes};
use super::live_idle;
use super::owner_answers::{ANSWER_KEY, WONT_DO_KEY, owner_answer_step};
use super::owner_kinds::{KEYS as OWNER_KIND_KEYS, owner_kinds_step};
use super::pm_intake::pm_intake_step;
use super::push::{PushRoute, push_step};
use super::routines::routine_alerts;
use super::self_ctx_alerts::self_ctx_alerts;
use super::self_refresh::self_refresh_fault_alerts;
use super::slack::PushSender;
use super::state::PollState;
// #12301 wire-3: the Rust ledger steps, then the Python remainder.
use super::steps::ledger_cycle::ledger_step;
use super::steps::live_reminders::shadow_reminder_step;
use super::steps::scripts::ScriptSteps;
use super::steps::usage::{ProbeLauncher, probe_idle, usage_step};
use super::token::{live_tmux_sessions, token_alerts};
use super::user_state::{USER_STATE_KEY, user_state_step};
use super::watchdog::Relauncher;
use super::watchdog::wiring::watchdog_alerts;
use super::windows::rename_windows;
use super::zone::{read_zone, zone_alerts};
use crate::classify::{Alert, PaneInfo, alert, dedup, evaluate, fleet_plan_alerts, parse_pane};
use crate::error::{CycleError, TmuxError};
use crate::inbox::cursor::Inbox;
use crate::quiet::{is_test_fixture_session, read_quiet_sessions};
use crate::serve::serve_fault_alerts;
use crate::tmux::Tmux;

/// What one cycle found.
#[derive(Debug, Default)]
pub struct Collected {
    /// Every listed pane (the wake picks the Architect's from these).
    pub panes: Vec<Pane>,
    /// How many panes were watched.
    pub watched: usize,
    /// Alerts not seen within their re-emit interval.
    pub new: Vec<Alert>,
    /// Alerts dropped as repeats.
    pub suppressed: usize,
    /// `poll.log` lines; a dry run prints them instead.
    pub log: Vec<String>,
    /// The watchdog's `architect=...` phrase; empty when it is off (#9779).
    pub watch_phrase: String,
    /// The laps so far; the run adds triage and wake (#13397).
    pub laps: Laps,
    /// `rc-restore.sh` typed into the Architect's box this cycle: the run
    /// defers the wake (#12301, the prototype's `arch_ran`).
    pub arch_ran: bool,
}

/// Why [`collect`] did not finish, with the log lines written so far.
#[derive(Debug)]
pub enum Stopped {
    /// `list-panes` failed: the prototype logs it and skips the cycle.
    ListPanes(TmuxError),
    /// A sensor failed: the prototype raises and the cycle is lost.
    Failed(CycleError, Vec<String>),
}

/// The parts of the poller one cycle reads.
#[derive(Clone, Copy)]
pub struct Sensors<'a, T: Tmux + ?Sized> {
    /// The tmux server holding the fleet.
    pub tmux: &'a T,
    /// The host load, disk and memory.
    pub probe: &'a dyn HostProbe,
    /// Paths and thresholds.
    pub config: &'a Config,
    /// Starts the usage step's `/usage` probe (#9801).
    pub usage_probe: &'a dyn ProbeLauncher,
    /// When true, rename nothing, relaunch nothing and start no probe (a dry
    /// run or a shadow run).
    pub dry_run: bool,
    /// The watchdog's relaunch path; `None` turns the watchdog off (#9779).
    pub relauncher: Option<&'a dyn Relauncher>,
    /// The script steps and the subprocess seam the zone watch reads
    /// through; `None` turns both off (df-T7i P1b; tests).
    pub steps: Option<&'a ScriptSteps<'a>>,
    /// Sends the owner push (#9779 D5t); `None` makes a due push with a
    /// channel set a `push_failed` alert.
    pub pusher: Option<&'a dyn PushSender>,
}

/// `cycle()`'s dry-run line for one watched pane (988152c line 1527), with
/// Python's `str()` of each value: `True`/`False`, `None`, and the list of
/// alert kinds as its `repr`, or `-` when empty.
///
/// Test: `dry_run_pane_lines_match_python` (tests/verbs_poll.rs).
pub(crate) fn dry_run_line(
    sess: &str,
    pid: &str,
    cmd: &str,
    info: &PaneInfo,
    found: &[Alert],
) -> String {
    let py_bool = |b: bool| if b { "True" } else { "False" };
    let py_opt = |v: Option<u64>| v.map_or_else(|| "None".to_owned(), |n| n.to_string());
    let alerts = if found.is_empty() {
        "-".to_owned()
    } else {
        let kinds: Vec<String> = found.iter().map(|a| format!("'{}'", a.kind)).collect();
        format!("[{}]", kinds.join(", "))
    };
    format!(
        "  {sess} {pid} cmd={cmd} box={} agents={} busy={} dialog={} ctx={} plan={}/{} q={} alerts={alerts}",
        info.box_reading.as_str(),
        info.agents,
        py_bool(info.busy),
        py_bool(info.dialog.is_some()),
        py_opt(info.ctx),
        py_opt(info.plan5h),
        py_opt(info.planwk),
        py_bool(info.question.as_deref().is_some_and(|q| !q.is_empty())),
    )
}

/// Runs one cycle's sensing and dedup against `state` at time `now`.
///
/// # Errors
/// [`Stopped::ListPanes`] when tmux cannot list panes (nothing in `state`
/// changes); [`Stopped::Failed`] when `events.jsonl` or the host cannot be
/// read, after `state` may have changed: the caller must discard it.
pub fn collect<T: Tmux + ?Sized>(
    s: Sensors<'_, T>,
    transcripts: &mut TranscriptCtx,
    state: &mut PollState,
    now: f64,
) -> Result<Collected, Stopped> {
    // #13397: lap timings only; no step's work changes.
    let mut laps = Laps::default();
    let listing = list_panes(s.tmux).map_err(Stopped::ListPanes)?;
    let mut log: Vec<String> = listing
        .skipped
        .iter()
        .map(|row| format!("list-panes row without a %N pane id skipped: {row:?}"))
        .collect();
    log.extend(rename_windows(s.tmux, s.dry_run).1);
    // #9779: the prototype runs the watchdog before the pane loop.
    let mut watch_found = Vec::new();
    let mut watch_phrase = String::new();
    if let Some(r) = s.relauncher {
        let (found, phrase, lines) =
            watchdog_alerts(s.tmux, &listing.panes, state, s.config, now, r, s.dry_run);
        (watch_found, watch_phrase) = (found, phrase);
        log.extend(lines);
    }
    // #12301: fleet-poll.py's architect_rc: rc, the name, then the completion alert.
    let ArchitectPane {
        found: mut candidates,
        faults: sup_faults,
        failing: rc_failing,
        lines,
        ran: arch_ran,
    } = architect_steps(&s, &listing.panes, state, now);
    log.extend(lines);
    laps.lap("panes");
    let watched: Vec<&Pane> = listing
        .panes
        .iter()
        .filter(|p| p.session.starts_with("tm-") && !s.config.skips(&p.session))
        .collect();
    // MB1595 window 3: a shadow cycle takes the live poller's idle epochs.
    let live_idle = (s.dry_run && s.config.shadow)
        .then(|| live_idle::read(&s.config.read_inbox.join("poll-state.json"), &mut log))
        .flatten();
    let mut infos = Vec::new();
    let mut current = BTreeMap::new();
    let mut idle_panes = Vec::new();
    for p in &watched {
        let (sess, pid) = (p.session.as_str(), p.pane.as_target());
        current.insert(sess.to_owned(), pid.to_owned());
        let key = format!("{sess}|{pid}");
        let ps = state.panes.entry(key.clone()).or_default();
        if let Some(live) = &live_idle {
            live_idle::adopt(ps, live, &key);
        }
        if is_shell(&p.cmd) {
            ps.idle_since = None;
            if !is_test_fixture_session(sess) {
                let detail = format!("pane runs {}, not Claude", p.cmd);
                let fp = format!("shell-{}", p.cmd);
                candidates.push(alert("exited", &fp, &detail, sess, pid, now));
            }
            continue;
        }
        let raw = match capture(s.tmux, &p.pane) {
            Ok(raw) => raw,
            Err(e) => {
                log.push(format!("{sess} {pid} capture ERROR {e}"));
                continue;
            }
        };
        let mut info = parse_pane(&raw);
        if let Err(e) = transcripts.fill_ctx(s.config, &mut info, pid) {
            log.push(format!("transcript ctx ERROR {e}"));
        }
        if probe_idle(&info) {
            idle_panes.push((sess.to_owned(), pid.to_owned())); // #9801: a /usage probe may type here
        }
        let mut found = evaluate(&info, ps, now, sess, pid);
        // df-T7i P1b: a completed task asks for a refresh below the bar.
        let il = |name: &str| il_task_complete_for(&s.config.il_schedule, name);
        found.extend(completion_alerts(
            &mut state.other,
            sess,
            pid,
            &info,
            now,
            &il,
        ));
        if s.dry_run {
            // #9822: the prototype's per-pane dry-run line, for `tm architect poll --dry-run`.
            log.push(dry_run_line(sess, pid, &p.cmd, &info, &found));
        }
        candidates.extend(found);
        infos.push((sess.to_owned(), info));
    }
    for (sess, pid) in &state.sessions {
        if !current.contains_key(sess) && !is_test_fixture_session(sess) {
            candidates.push(alert(
                "exited",
                "gone",
                "session disappeared",
                sess,
                pid,
                now,
            ));
        }
    }
    let live: Vec<String> = current.iter().map(|(k, v)| format!("{k}|{v}")).collect();
    state.panes.retain(|k, _| live.contains(k));
    state.sessions = current;
    candidates.extend(fleet_plan_alerts(&infos, now));
    laps.lap("pane_scan");
    // #9801: a usage failure is a log line, never a stopped cycle.
    let usage = &s.config.usage;
    let (found, lines) = usage_step(
        usage,
        s.usage_probe,
        &mut state.other,
        now,
        &idle_panes,
        s.dry_run,
    );
    candidates.extend(found);
    log.extend(lines);
    // #12301: fleet-poll.py's account_change_alerts, after usage; never in a dry run.
    candidates.extend(account_step(&s, state, now));
    // #11826: fleet-poll.py's effort_alerts(list(current), ...), dry run too.
    let watched_now: Vec<String> = state.sessions.keys().cloned().collect();
    let (found, lines) = effort_alerts(s.config, &watched_now, now);
    candidates.extend(found);
    log.extend(lines);
    // MB1595 fix round: fleet-poll.py's token_alerts, after usage and effort.
    let live = live_tmux_sessions(s.tmux);
    let (found, lines) = token_alerts(s.config, now, s.dry_run, &live);
    candidates.extend(found);
    log.extend(lines);
    laps.lap("usage");
    // df-T7i P1b: queued ctx-cycle failures; the run_* scripts; selftest.
    let queue = &s.config.ctx_cycle_alerts;
    candidates.extend(ctx_cycle_alerts(&mut state.other, queue, now, s.dry_run));
    // #12301: gh_limit, svc_probe and id_headroom, before the run_* scripts.
    let (found, host_failing) = quota_steps(&s, now, &mut log);
    candidates.extend(found);
    if let Some(steps) = s.steps.filter(|_| !s.dry_run) {
        log.extend(steps.run(now));
    }
    // #11540: the ledger-bound steps run live or shadow (never in a dry
    // run), every 60 s (#9779 review); a step failure joins `failing`.
    laps.lap("scripts");
    let mut shim_failing = Vec::new();
    if let Some(steps) = s.steps.filter(|_| !s.dry_run || s.config.shadow) {
        // #12301 wire-3: the ported steps in Rust, the rest in fleet-poll-ledger.py.
        // #12301 wire-3c: `exited_step` lists panes over this cycle's tmux.
        let shim = ledger_step(steps, s.config, now, s.tmux);
        candidates.extend(shim.alerts);
        state.other.extend(shim.state);
        log.extend(shim.log);
        shim_failing = shim.failing;
    }
    laps.lap("ledger_shim");
    // MB1595 window 3: reminders the live poller fired before this cycle.
    if s.dry_run && s.config.shadow {
        let (found, lines) = shadow_reminder_step(s.config, &mut state.other, now);
        candidates.extend(found);
        log.extend(lines);
    }
    candidates.extend(selftest_alerts(&s.config.selftest_state, now));
    laps.lap("runtime_selftest");
    let failed = |e, log| Stopped::Failed(e, log);
    // #12433: the configured skip set (one source, `poller::skip`) drops events.
    let skips = |session: &str| s.config.skips(session);
    match read_events_with(&s.config.events(), &mut state.events_offset, now, &skips) {
        Ok(found) => candidates.extend(found),
        Err(e) => return Err(failed(CycleError::Events(e), log)),
    }
    // See MB1595: fleet-poll.py's pm_intake_alerts, between events and host.
    let pm = &s.config.pm_messages;
    // #11826: the acks and replies beside the queue hold an answered MCP message.
    let read_inbox = Inbox {
        dir: s.config.read_inbox.clone(),
    };
    let intake_start = wall_ms();
    // #12301 wire-2: held messages go to triage.jsonl; a failed write is failing.
    let intake = pm_intake_step(
        &mut state.other,
        pm,
        &read_inbox,
        &s.config.triage_log,
        &s.config.supervisor,
        now,
        s.dry_run,
        &mut log,
    );
    candidates.extend(intake.alerts);
    // #13397: the shadow record keeps when the intake read the queue and the
    // acks, so parity can prove or rule out a pm_message ack race.
    if s.dry_run && s.config.shadow {
        log.push(pm_intake_line(intake_start, wall_ms()));
    }
    laps.lap("events_pm_intake");
    match host_alerts(s.probe, s.config, now, Some(&mut state.band)) {
        Ok(found) => candidates.extend(found),
        Err(e) => return Err(failed(CycleError::Host(e), log)),
    }
    // #12301: fleet-poll.py's tailscale_alerts, after host_alerts.
    candidates.extend(tailscale_step(&s, state, now));
    if let Some(steps) = s.steps.filter(|_| !s.dry_run) {
        let read = || read_zone(steps.runner);
        let (found, lines) = zone_alerts(&mut state.other, now, read, &s.config.zone_log);
        candidates.extend(found);
        log.extend(lines);
    }
    laps.lap("host");
    match self_ctx_alerts(s.config, now) {
        Ok(found) => candidates.extend(found),
        Err(e) => log.push(format!("self_ctx ERROR {e}")),
    }
    // #11474: dashboard answers not yet relayed (fleet-poll.py's owner_answer step).
    let answers_ok = owner_answer_step(s.config, state, now, &mut candidates, &mut log);
    // #11881: feedback, unpark, command, interactive, effort and steer, one
    // read apart from the answers' so neither blocks the other.
    let kinds_ok = owner_kinds_step(s.config, now, &mut candidates, &mut log);
    laps.lap("owner_alerts");
    // PR-B2: tm health degraded because memory or search is down.
    let sock = s.config.tm_health_socket.as_deref();
    let (found, lines) = dep_health_step(sock, &read_tm_health, &mut state.other, now);
    candidates.extend(found);
    log.extend(lines);
    // #11826: the owner's presence state (fleet-poll.py's user_state step).
    let user_state_ok = user_state_step(s.config, now, &mut candidates, &mut log);
    laps.lap("deps");
    // #9779 D5r: routines ran; an overdue failure is due a push (never sent).
    let mut failing = watch_found.clone();
    failing.extend(shim_failing);
    // #12301: a corrupt rc or architect_name book (#13553), a rig that does
    // not load or lists no gh accounts, an unresolved gh log dir, and host
    // steps off for want of a home directory.
    failing.extend(rc_failing);
    failing.extend(host_failing);
    failing.extend(host_off_alert(&s, now, &mut log));
    // #12301: the timed scripts and the ledger step held back this cycle.
    failing.extend(script_clocks_alert(&s, now, &mut log));
    failing.extend(intake.failing);
    // #11541: self-refresh faults (last run's record, this cycle's reads).
    let sup = &s.config.supervisor;
    for a in self_refresh_fault_alerts(&state.other, sup, now)
        .into_iter()
        .chain(sup_faults)
        // #9779: `tm architect serve`'s source and panic faults.
        .chain(serve_fault_alerts(&state.other, sup, now))
    {
        if !failing
            .iter()
            .any(|f| f.kind == a.kind && f.fingerprint == a.fingerprint)
        {
            failing.push(a);
        }
    }
    match routine_alerts(&s.config.routines, &s.config.supervisor, now) {
        Ok(found) => failing.extend(found),
        Err(e) => {
            // #9779: a bad routines config is a failure, not a silent off.
            log.push(format!("routines ERROR {e}"));
            let detail = format!("routines config: {e}");
            let sup = &s.config.supervisor;
            failing.push(alert("routine_stale", "config", &detail, sup, "", now));
        }
    }
    // #9779 D5t: an overdue failure is a Slack DM; a failed send alerts.
    let route = PushRoute {
        channel: s.config.push_channel.as_deref(),
        recipient: s.config.push_recipient.as_deref(),
        sender: s.pusher,
        hands_off: s.dry_run,
        supervisor: &s.config.supervisor,
    };
    let (push_failed, lines) = push_step(&mut state.other, &failing, now, &route);
    log.extend(lines);
    candidates.extend(push_failed);
    candidates.extend(failing);
    laps.lap("fleet_alerts");
    let quiet = read_quiet_sessions(&s.config.quiet_sessions);
    candidates.retain(|a| !(a.kind == "idle" && quiet.contains(&a.session)));
    // #11474: a failed answer read says nothing about an answer; keep its
    // keys (#11826: the won't-do and user_state keys likewise).
    let mut kept = Vec::new();
    if !answers_ok {
        kept.extend(state.alerts.prefixed(ANSWER_KEY));
        kept.extend(state.alerts.prefixed(WONT_DO_KEY));
    }
    if !user_state_ok {
        kept.extend(state.alerts.prefixed(USER_STATE_KEY));
    }
    if !kinds_ok {
        // #11881: likewise the six owner kinds' keys.
        for key in OWNER_KIND_KEYS {
            kept.extend(state.alerts.prefixed(key));
        }
    }
    let (new, suppressed) = dedup(&mut state.alerts, &candidates, now);
    state.alerts.restore(kept);
    laps.lap("dedup_write");
    Ok(Collected {
        watched: watched.len(),
        panes: listing.panes,
        new,
        suppressed,
        log,
        watch_phrase,
        laps,
        arch_ran,
    })
}
