//! The poll cycle's `effort` alerts: `fleet-poll.py`'s `effort_alerts` (#11826).
//!
//! Why: the deployed poller raises an `effort` alert for every session the
//! effort governor would change; the port never ran the step, so every live
//! `effort` alert was poller-only in the parity report.
//! What: [`effort_alerts`] reads the usage ledger and the governor state,
//! runs [`reading`] and [`decide`], and wraps each change as
//! `alert("effort", "<session>|<level>|<reset>", "set /effort <level>:
//! <reason>; run scripts/effort-send.sh <session> <level>", <session>)`, no
//! pane. It runs in a dry run and a shadow too, as the Python does. It only
//! decides: it sends no keys and never writes the state.
//! Test: `tests/effort_poll_step.rs`.

use super::config::Config;
use super::skip::COLLECTOR;
use super::steps::usage::{UtcTime, read_ledger};
use crate::classify::{Alert, alert};
use crate::session::effort::{decide, load_state, reading};

/// `effort_alerts(sessions, now, dry_run)`: the alerts and the log lines.
///
/// Why: parity with `fleet-poll.py:669-686`, live and shadow (#11826).
/// What: `usage.read_ledger()` (a missing or unreadable file is no rows),
/// `effort_governor.reading`, `load_state()` (a missing, corrupt or non-object
/// file is `{}`, silently: the port's warning is dropped, as the Python logs
/// nothing), then `decide`. Any error is one `effort governor ERROR <msg>`
/// line and no alerts; the cycle goes on. Skipped sessions are the poller's
/// own set ([`super::skip`]).
/// Test: `effort_alerts_match_python_for_a_lower_and_a_restore`,
/// `effort_alerts_are_raised_in_a_dry_run_and_a_shadow`,
/// `effort_step_never_writes_state_or_sends_keys`,
/// `an_effort_error_logs_one_line_and_the_cycle_continues`,
/// `missing_ledger_or_state_is_no_reading_or_no_state`.
pub(crate) fn effort_alerts(
    config: &Config,
    sessions: &[String],
    now: f64,
) -> (Vec<Alert>, Vec<String>) {
    match changes(config, sessions, now) {
        Ok(found) => (found, Vec::new()),
        Err(e) => (Vec::new(), vec![format!("effort governor ERROR {e}")]),
    }
}

fn changes(config: &Config, sessions: &[String], now: f64) -> Result<Vec<Alert>, String> {
    let rows = read_ledger(&config.usage.ledger).map_err(|e| e.to_string())?;
    let when = UtcTime::from_unix(now).map_err(|e| e.to_string())?;
    let rd = reading(&rows, when)?;
    // #11826: fleet-poll.py's load_state reads a corrupt file as {} with no log line.
    let (state, _warning) = load_state(&config.effort_state);
    let skip = [
        config.supervisor.clone(),
        config.poll_session.clone(),
        COLLECTOR.to_owned(),
    ];
    let found = decide(sessions, rd.as_ref(), &state, &skip)?;
    Ok(found
        .iter()
        .map(|c| {
            let detail = format!(
                "set /effort {level}: {reason}; run scripts/effort-send.sh {s} {level}",
                level = c.level,
                reason = c.reason,
                s = c.session,
            );
            alert("effort", &c.fingerprint(), &detail, &c.session, "", now)
        })
        .collect())
}
