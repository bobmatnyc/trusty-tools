//! The host and Architect steps of `fleet-poll.py`'s `cycle`, called by
//! [`collect`](super::cycle::collect) (#12301 wire-1).
//!
//! Why: account_change, tailscale, gh_limit, svc_probe, id_headroom and the
//! Architect's Remote Control and name steps were ported with goldens
//! (#12294 C3, C4a, C4b) but only the Python poller ran them; the Rust cycle
//! must raise their alerts before the cutover.
//! What: each function is one call site of the cycle, in `fleet-poll.py`
//! order: [`architect_steps`] before the pane loop (`architect_rc`: rc, then
//! the name unless rc typed, then the completion alert), [`account_step`]
//! after usage, [`quota_steps`] (gh_limit, svc_probe, id_headroom) after the
//! ctx-cycle queue, and [`tailscale_step`] after the host alerts. All but
//! the completion alert are off unless the cycle has [`HostSteps`]. A step
//! error is one `poll.log` line and never stops the cycle; a corrupt rc or
//! architect_name book (#13553) is also one `rc_failed` alert for the
//! failing set, naming the book and key, and that book is not written. A dry
//! or shadow run writes no step file, types nothing and starts no
//! `rc-restore.sh` and no Tailscale repair. A rig that does not load, a rig
//! that lists no gh accounts, an unresolved gh log dir, or host steps off
//! for want of a home directory are each one alert in the failing set
//! (#12301), never a silent off.
//! Test: `tests/cycle_host_steps.rs`.

use super::SUPERVISOR;
use super::account_change::account_change_alerts;
use super::architect::is_shell;
use super::architect_rc::{
    ArchitectIo, RC_RECONNECT_UNDER_NAME, RcRun, architect_name_step, architect_rc_step,
};
use super::completion::{completion_alerts, il_task_complete_for};
use super::cycle::Sensors;
use super::host_steps::{HostSteps, loopback_get, ps_lines, rc_restore, run_text};
use super::listing::{Pane, capture};
use super::state::PollState;
use super::steps::usage::detect_account;
use super::svc_probe::{self, ProbeIo};
use super::tailscale::tailscale_alerts;
use crate::classify::{Alert, PaneInfo, alert, parse_pane};
use crate::error::RcStateError;
use crate::gh_limit::poll::{Meter, PollIo, poll, poll_without_log};
use crate::pystr::py_repr;
use crate::self_ctx::self_ctx_tokens;
use crate::tmux::{PaneId, Tmux};

/// #12301: the `poll.log` line of a cycle whose rig lists no gh accounts.
const NO_ACCOUNTS_LINE: &str =
    "gh_limit accounts NONE: the rig lists no gh_config_dirs; no REST quota metered";

/// What the Architect's own pane gave one cycle.
#[derive(Debug, Default)]
pub(super) struct ArchitectPane {
    /// `rc_restored`, `rc_failed` and completion alerts.
    pub found: Vec<Alert>,
    /// `self_refresh` faults: the pane or its transcript could not be read.
    pub faults: Vec<Alert>,
    /// One `rc_failed` alert per corrupt rc or architect_name book (#13553).
    pub failing: Vec<Alert>,
    /// `poll.log` lines; a dry run's `would run` lines start with two spaces.
    pub lines: Vec<String>,
    /// `rc-restore.sh` ran: keys went into the Architect's box this cycle.
    pub ran: bool,
}

/// The cycle's host steps, when it has them.
fn host_of<'s, T: Tmux + ?Sized>(s: &Sensors<'s, T>) -> Option<&'s HostSteps<'s>> {
    s.steps.and_then(|steps| steps.host())
}

/// `fleet-poll.py`'s `architect_rc`: the Architect's pane, read once, then
/// rc, the name (unless rc ran) and the completion alert.
///
/// Why: an account change or a self-clear leaves the Architect without
/// Remote Control or its name; the poller restores both with nobody typing
/// (#12294 C4b), and the completion alert reads the same capture.
/// What: no Architect pane: nothing. A dry run without host steps reads
/// nothing (as before #12301); with them it reads the pane and logs the
/// prototype's `would run rc-restore.sh` lines, and runs nothing. A failed
/// capture is a log line (and, outside a dry run, a `self_refresh` fault).
/// Live: [`architect_rc_step`], then [`architect_name_step`] when rc did not
/// run, each through [`rc_restore`] with the owner re-read; an
/// [`RcStateError`] is a log line and one `rc_failed` alert in `failing`
/// (fingerprint `state:<book>:<key>`), and the next step still runs. Then
/// the completion alert from the transcript's ctx.
/// Test: `live_cycle_runs_architect_rc_and_raises_rc_restored`,
/// `live_cycle_runs_architect_name_and_raises_rc_failed`,
/// `corrupt_rc_state_alerts_once_and_the_cycle_completes`,
/// `corrupt_architect_name_state_alerts_once_and_the_cycle_completes`,
/// `shadow_cycle_writes_no_state_and_launches_no_runner`.
pub(super) fn architect_steps<T: Tmux + ?Sized>(
    s: &Sensors<'_, T>,
    panes: &[Pane],
    state: &mut PollState,
    now: f64,
) -> ArchitectPane {
    let mut out = ArchitectPane::default();
    let host = host_of(s);
    if s.dry_run && host.is_none() {
        return out;
    }
    let mut sup: Vec<&Pane> = panes
        .iter()
        .filter(|p| p.session == s.config.supervisor && !is_shell(&p.cmd))
        .collect();
    sup.sort_by_key(|p| p.active != "11");
    let Some(p) = sup.first() else {
        return out;
    };
    let sess = s.config.supervisor.clone();
    let fault = |fp: &str, e: &dyn std::fmt::Display| {
        let detail = format!("self-refresh {fp}: {e}");
        alert("self_refresh", fp, &detail, &sess, "", now)
    };
    let mut info = match capture(s.tmux, &p.pane) {
        Ok(raw) => parse_pane(&raw),
        Err(e) => {
            out.lines.push(format!("architect rc capture ERROR {e}"));
            if !s.dry_run {
                out.faults.push(fault("architect-capture", &e));
            }
            return out;
        }
    };
    if s.dry_run {
        // #12301: the prototype's dry run prints what it would run, and runs nothing.
        out.lines.extend(would_run(&sess, &info));
        return out;
    }
    match host {
        // #12301: the rc steps name and re-check `tm-architect` only; another
        // supervisor session would be renamed to it.
        Some(h) if sess == SUPERVISOR => {
            rc_and_name(h, s.tmux, &p.pane, &info, state, now, &mut out);
        }
        Some(_) => out.lines.push(format!(
            "architect rc off: the supervisor session is {sess}, not {SUPERVISOR}"
        )),
        None => {}
    }
    let tokens = match self_ctx_tokens(&s.config.self_ctx_dir) {
        Ok(t) => t,
        Err(e) => {
            out.lines.push(format!("architect rc self_ctx ERROR {e}"));
            out.faults.push(fault("tokens", &e));
            None
        }
    };
    info.ctx = match (tokens, s.config.self_ctx_window) {
        (Some(t), Some(w)) if w > 0 => u64::try_from(100 * i128::from(t) / i128::from(w)).ok(),
        _ => None,
    };
    let il = |name: &str| il_task_complete_for(&s.config.il_schedule, name);
    let pid = p.pane.as_target();
    let found = completion_alerts(&mut state.other, &sess, pid, &info, now, &il);
    out.found.extend(found);
    out
}

/// The dry run's `would run` lines for the Architect's pane.
fn would_run(sess: &str, info: &PaneInfo) -> Vec<String> {
    let mut lines = Vec::new();
    if info.rc_failed {
        lines.push(format!(
            "  {sess} shows /rc failed: would run rc-restore.sh"
        ));
    }
    if info.has_box && info.session_name != sess {
        lines.push(format!(
            "  {sess} name reads {}: would run rc-restore.sh --rename-only",
            py_repr(&info.session_name)
        ));
    }
    lines
}

/// rc, then the name when rc typed nothing; a corrupt book is isolated.
fn rc_and_name<T: Tmux + ?Sized>(
    h: &HostSteps<'_>,
    tmux: &T,
    pane: &PaneId,
    info: &PaneInfo,
    state: &mut PollState,
    now: f64,
    out: &mut ArchitectPane,
) {
    let mut runner = |session: &str, rename_only: bool| -> RcRun {
        rc_restore(h.run, &h.paths.rc_script, session, rename_only)
    };
    let mut io = ArchitectIo {
        tmux,
        check_owner: true,
        runner: &mut runner,
    };
    // #12301: PM_RC_RESTORE is off, so the fan-out to the PMs is not read.
    match architect_rc_step(&mut state.other, pane, info, now, &mut io) {
        Ok(rc) => {
            out.found.extend(rc.alerts);
            out.ran = rc.ran;
        }
        Err(e) => state_fault(&e, now, out),
    }
    if out.ran {
        // rc-restore.sh renames too; a second run in one cycle would stack keys.
        return;
    }
    match architect_name_step(
        &mut state.other,
        pane,
        info,
        now,
        &mut io,
        RC_RECONNECT_UNDER_NAME,
    ) {
        Ok(named) => {
            out.found.extend(named.alerts);
            out.lines.extend(named.log);
            out.ran = named.ran;
        }
        Err(e) => state_fault(&e, now, out),
    }
}

/// #13553: a corrupt book is one log line and one `rc_failed` alert naming it.
fn state_fault(e: &RcStateError, now: f64, out: &mut ArchitectPane) {
    let (book, key) = match e {
        RcStateError::WrongType { book, key, .. } | RcStateError::Missing { book, key } => {
            (book, key)
        }
    };
    out.lines.push(format!("architect rc state ERROR {e}"));
    let fp = format!("state:{book}:{key}");
    let detail = format!("poll-state {book}[{key:?}] unreadable; nothing typed or written: {e}");
    out.failing
        .push(alert("rc_failed", &fp, &detail, SUPERVISOR, "", now));
}

/// `account_change_alerts(state, now) if not dry_run else []`.
///
/// Test: `live_cycle_raises_account_change`, `shadow_cycle_writes_no_state_and_launches_no_runner`.
pub(super) fn account_step<T: Tmux + ?Sized>(
    s: &Sensors<'_, T>,
    state: &mut PollState,
    now: f64,
) -> Vec<Alert> {
    if s.dry_run || host_of(s).is_none() {
        return Vec::new();
    }
    let claude_json = &s.config.usage.claude_json;
    account_change_alerts(&mut state.other, now, || detect_account(claude_json))
}

/// `gh_limit_alerts`, `svc_probe_alerts` and `id_headroom_alerts`, in order.
///
/// Why: the three read-only quota and service probes run between the session
/// alerts and the dashboard steps in the prototype.
/// What: each passes `dry_run` (no stamp, quota or state file written in a
/// dry run); an error is `<step> ERROR <Class: message>` in `log` and no
/// alerts. svc_probe also logs `svc_probe alerts=N`. Returns the alerts and,
/// apart, the failing set's alerts (a rig that does not load or lists no
/// gh accounts, an unresolved gh log dir, #12301).
/// Test: `live_cycle_raises_gh_limit`, `live_cycle_raises_svc_error`,
/// `live_cycle_raises_ids_low`, `shadow_cycle_raises_ids_low` (#11826: a
/// dry run runs it too), `host_step_errors_never_stop_the_cycle`,
/// `bad_rig_still_scans_refusals_and_alerts_once`,
/// `no_rig_meters_nothing_and_alerts_once_per_cycle`,
/// `rig_accounts_are_metered_in_rig_order`,
/// `unresolved_log_dir_alerts_once_and_still_meters`.
pub(super) fn quota_steps<T: Tmux + ?Sized>(
    s: &Sensors<'_, T>,
    now: f64,
    log: &mut Vec<String>,
) -> (Vec<Alert>, Vec<Alert>) {
    let Some(h) = host_of(s) else {
        return (Vec::new(), Vec::new());
    };
    let (mut found, mut failing) = (Vec::new(), Vec::new());
    let sup = &s.config.supervisor;
    match gh_limit(h, now, s.dry_run, log, |a| failing.push(a), sup) {
        Ok(alerts) => found.extend(alerts),
        Err(e) => log.push(format!("gh_limit ERROR {e}")),
    }
    let checks = svc_probe::load(&h.paths.svc_checks);
    let mut ps = || ps_lines(h.run);
    let mut http = |url: &str| loopback_get(h.run, url);
    let mut io = ProbeIo {
        ps: &mut ps,
        http: &mut http,
        home: &h.paths.home,
    };
    match svc_probe::poll(now, s.dry_run, &checks, &h.paths.svc_state, &mut io) {
        Ok(alerts) => {
            log.push(format!("svc_probe alerts={}", alerts.len()));
            found.extend(alerts);
        }
        Err(e) => log.push(format!("svc_probe ERROR {e}")),
    }
    let paths = &h.paths;
    let headroom =
        crate::sched::headroom::poll(&paths.store_root, paths.schema_dir.clone(), h.env, now);
    match headroom {
        Ok(alerts) => found.extend(alerts),
        Err(line) => log.push(format!("id_headroom ERROR {line}")),
    }
    (found, failing)
}

/// `gh_limit.poll` over the host paths.
///
/// #12301: the REST meter reads only the rig's accounts. A rig that does
/// not load (fingerprint `rig`) or lists none (fingerprint `no-accounts`)
/// is one `poll.log` line and one `gh_limit` alert for the failing set per
/// cycle (the alert dedup keeps the owner's view to one); the poll still
/// runs the refusal scan and stamp, with no account to meter, so no
/// `gh api rate_limit` call and no quota write. An unresolved log dir is the
/// same with fingerprint `logdir`: no refusal scan, but the meter and stamp
/// run.
fn gh_limit(
    h: &HostSteps<'_>,
    now: f64,
    dry_run: bool,
    log: &mut Vec<String>,
    mut fail: impl FnMut(Alert),
    sup: &str,
) -> Result<Vec<Alert>, String> {
    let none: &[(String, std::path::PathBuf)] = &[];
    let accounts = match &h.paths.gh_accounts {
        Ok(accounts) if !accounts.is_empty() => accounts.as_slice(),
        Ok(_) => {
            log.push(NO_ACCOUNTS_LINE.to_owned());
            let detail = "the rig lists no gh accounts (gh_config_dirs in local/rig.json); \
                          gh_limit meters no REST quota";
            fail(alert("gh_limit", "no-accounts", detail, sup, "", now));
            none
        }
        Err(e) => {
            log.push(format!("gh_limit rig ERROR {e}"));
            let detail = format!("rig table unreadable; gh_limit meters no REST quota: {e}");
            fail(alert("gh_limit", "rig", &detail, sup, "", now));
            none
        }
    };
    let mut reader = |cfg: &std::path::Path| (h.gh_reader)(cfg);
    let (stamp, quota) = (&h.paths.gh_stamp, &h.paths.gh_quota);
    let polled = match h.paths.gh_logdir.as_ref() {
        Ok(logdir) => {
            let mut io = PollIo {
                logdir,
                accounts,
                reader: &mut reader,
                stamp,
                quota,
            };
            poll(now, dry_run, &mut io)
        }
        Err(e) => {
            // #12301: no log dir turns off the refusal scan only; say so in
            // the failing set, and still meter and stamp.
            log.push(format!("gh_limit ERROR log dir: {e}"));
            let detail = format!(
                "gh log directory unresolved; no refusal scan, the REST meter and \
                 cooldown stamp still run: {e}"
            );
            fail(alert("gh_limit", "logdir", &detail, sup, "", now));
            let meter = Meter {
                accounts,
                reader: &mut reader,
                stamp,
                quota,
            };
            poll_without_log(now, dry_run, meter)
        }
    };
    polled.map_err(|e| e.to_string())
}

/// #12301: host steps off for want of a home directory: one `host_steps`
/// alert (fingerprint `home`) for the failing set and one `poll.log` line.
///
/// Test: `host_steps_off_without_a_home_alert_in_the_failing_set`.
pub(super) fn host_off_alert<T: Tmux + ?Sized>(
    s: &Sensors<'_, T>,
    now: f64,
    log: &mut Vec<String>,
) -> Option<Alert> {
    let reason = s.steps?.host_off()?;
    log.push(format!("host steps OFF {reason}"));
    Some(alert(
        "host_steps",
        "home",
        reason,
        &s.config.supervisor,
        "",
        now,
    ))
}

/// The `script_clocks` alerts for the failing set.
///
/// What: `write`, with a log line, when the clock file could not be written:
/// the timed scripts did not start, or a failed start stays recorded (#12301).
/// `start:<script>` for each timed script whose last three or more starts
/// failed (#13834); each failed start is already a log line.
/// `exit:<script>`, `silent:<script>` and `stale:runtime selftest` for runs
/// that started and then failed, gave no result, or left the selftest's state
/// unchanged (#13847). `selftest:not-configured` while the self-test has no
/// usable canary root and is not switched off (#13850).
///
/// Test: `unwritable_clocks_start_no_timed_script_and_alert`,
/// `an_unusable_canary_root_is_an_open_alert_until_it_is_fixed`,
/// `an_unsaved_release_raises_the_write_alert`,
/// `a_third_failed_start_alerts_until_the_script_starts`,
/// `the_loop_alerts_on_the_third_failed_start`,
/// `a_missing_script_alerts_once_and_a_good_run_clears_it`.
pub(super) fn script_clocks_alert<T: Tmux + ?Sized>(
    s: &Sensors<'_, T>,
    now: f64,
    log: &mut Vec<String>,
) -> Vec<Alert> {
    let Some(steps) = s.steps else {
        return Vec::new();
    };
    let sup = &s.config.supervisor;
    let mut found = Vec::new();
    if let Some(detail) = steps.clock_fault() {
        log.push(format!("script clocks ERROR {detail}"));
        found.push(alert("script_clocks", "write", &detail, sup, "", now));
    }
    // #13834: a timed script that cannot start is dead without this.
    for name in steps.not_starting() {
        let fp = format!("start:{name}");
        let detail = format!("{name} did not start three times in a row; see poll.log");
        found.push(alert("script_clocks", &fp, &detail, sup, "", now));
    }
    // #13847: one that starts and then fails is as dead.
    for (fp, detail) in steps.run_faults() {
        found.push(alert("script_clocks", &fp, &detail, sup, "", now));
    }
    // #13850: a self-test that cannot start is off without a word.
    if let Some(why) = steps.selftest_unconfigured() {
        let detail = format!("the runtime selftest does not start: {why}");
        let fp = "selftest:not-configured";
        found.push(alert("script_clocks", fp, &detail, sup, "", now));
    }
    found
}

/// `tailscale_alerts(state, now, dry_run)`: a dry run reads the status only.
///
/// Test: `live_cycle_raises_tailscale`, `shadow_cycle_writes_no_state_and_launches_no_runner`.
pub(super) fn tailscale_step<T: Tmux + ?Sized>(
    s: &Sensors<'_, T>,
    state: &mut PollState,
    now: f64,
) -> Vec<Alert> {
    let Some(h) = host_of(s) else {
        return Vec::new();
    };
    let mut run = |argv: &[String], timeout: u64| run_text(h.run, argv, timeout);
    let mut sleep = |secs: u32| (h.sleep)(secs);
    tailscale_alerts(
        Some(&mut state.other),
        now,
        s.dry_run,
        &mut run,
        &mut sleep,
        &h.paths.tailscale_off,
        &h.paths.tailscale_cli,
    )
}
