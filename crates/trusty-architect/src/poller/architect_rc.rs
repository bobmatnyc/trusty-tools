//! Remote Control restore and the Architect's session name: `fleet-poll.py`'s
//! `run_rc_restore`, `rc_step`, `architect_rc_step` and `architect_name_step`
//! (#12294 C4b, freeze 052219389e).
//!
//! Why: an account change drops Remote Control on every pane, and a `/login`,
//! a relaunch or a self-clear leaves the Architect unnamed; both are restored
//! with nobody typing (Bob 2026-10-02, 2026-10-07, 2026-12-09).
//! What: [`rc_step`] decides one pane's restore run (debounce, skip count,
//! alert); [`architect_rc_step`] drives it for the Architect's own pane on
//! `/rc failed` or an account change, and [`architect_name_step`] runs the
//! rename when the box's top-rule label is not [`SUPERVISOR`]. Both re-read
//! the pane through [`capture`] (and the owner through `display-message`)
//! right before the runner. The runner, `rc-restore.sh`, is injected through
//! [`ArchitectIo::runner`]; [`rc_restore_argv`] and [`rc_restore_result`] are
//! the pure halves of `run_rc_restore`. State lives in the caller's
//! `poll-state.json` map; a stored value of the wrong type is an
//! [`RcStateError`] and the step writes nothing. Unwired until the poller
//! cutover (#12301).
//! Test: `architect_rc_matches_the_freeze_goldens`,
//! `rc_restore_result_reports_timeout_and_spawn_failure`,
//! `rc_step_runner_failure_alerts_rc_failed`,
//! `architect_rc_capture_error_is_a_skip_and_types_nothing`,
//! `architect_name_capture_error_logs_and_types_nothing`,
//! `corrupt_rc_state_is_an_error_and_writes_nothing`,
//! `corrupt_architect_name_state_is_an_error_and_types_nothing`.

use serde_json::{Map, Value, json};

use super::SUPERVISOR;
use super::listing::capture;
use super::pyfmt::py_float_repr;
use crate::classify::alerts::fingerprint;
use crate::classify::{Alert, PaneInfo, alert, parse_pane};
use crate::error::{RcStateError, TmuxError};
use crate::pystr::{py_repr, splitlines, strip};
use crate::self_ctx::truthy;
use crate::tmux::{PaneId, Tmux};

/// Seconds between restore runs for one session.
pub const RC_DEBOUNCE: f64 = 600.0;
/// Seconds one `rc-restore.sh` run may take.
pub const RC_TIMEOUT: u64 = 120;
/// Consecutive skips (busy pane, typed input) before an `rc_failed` alert.
pub const RC_SKIPS_ALERT: i64 = 3;
/// The restore script's file name (the prototype runs it from its own directory).
pub const RC_SCRIPT: &str = "rc-restore.sh";
/// PM panes get no Remote Control restore (Bob 2026-11-12 18:41Z); the
/// Architect's own pane is unaffected.
pub const PM_RC_RESTORE: bool = false;
/// A wrong name with no Remote Control connected also reconnects
/// (ar-Tg8@1209; default off). A connected Remote Control is never touched.
pub const RC_RECONNECT_UNDER_NAME: bool = false;
/// Consecutive failed name runs before the retry gap grows to [`RC_NAME_BACKOFF`].
pub const RC_NAME_FAILS_BACKOFF: i64 = 2;
/// Seconds between name runs once the name has failed twice in a row.
pub const RC_NAME_BACKOFF: f64 = 3600.0;
/// Seconds before a skipped (busy, typed) name run is tried again.
pub const RC_NAME_SKIP_DEBOUNCE: f64 = 60.0;
/// The boxes a PM pane may be restored from.
pub const PM_IDLE_BOXES: [&str; 2] = ["empty", "suggestion"];

/// How one restore run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RcStatus {
    /// Exit 0: restored (the detail is the URL, or the name).
    Restored,
    /// Exit 2, or a pane not idle: nothing typed, retried next poll.
    Skipped,
    /// Anything else.
    Failed,
}

impl RcStatus {
    /// The prototype's status string.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Restored => "restored",
            Self::Skipped => "skipped",
            Self::Failed => "failed",
        }
    }
}

/// One restore run's `(status, detail)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RcRun {
    /// How the run ended.
    pub status: RcStatus,
    /// The URL, the name, or the reason; may be empty.
    pub detail: String,
}

impl RcRun {
    /// A run with `status` and `detail`.
    pub fn new(status: RcStatus, detail: impl Into<String>) -> Self {
        Self {
            status,
            detail: detail.into(),
        }
    }

    /// `detail or status`: the detail, or the status string when it is empty.
    fn detail_or_status(&self) -> &str {
        if self.detail.is_empty() {
            self.status.as_str()
        } else {
            &self.detail
        }
    }
}

/// How the `rc-restore.sh` process ended, as the caller saw it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RcExit<'a> {
    /// The script exited with `code` (a signal is the caller's negative code).
    Exited {
        /// The exit code.
        code: i32,
        /// The script's stdout.
        stdout: &'a str,
    },
    /// The run passed [`RC_TIMEOUT`] seconds.
    TimedOut,
    /// The script could not be started; the text is the spawn error.
    NotRun(&'a str),
}

/// The argv `run_rc_restore` runs: `script [--rename-only] session`.
pub fn rc_restore_argv(script: &str, session: &str, rename_only: bool) -> Vec<String> {
    let mut argv = vec![script.to_owned()];
    if rename_only {
        argv.push("--rename-only".to_owned());
    }
    argv.push(session.to_owned());
    argv
}

/// `run_rc_restore`'s result for one finished (or failed) run.
///
/// Why: the subprocess is the runner's (S2); the mapping of its exit to a
/// status and detail is the prototype's and is held to it here.
/// What: the detail is the text after the second space of the last stdout
/// line that starts with `"<session> "` (empty when none). Exit 0 is
/// restored, 2 skipped, any other code failed (detail, else `exit N`); a
/// timeout and a spawn failure are failed with the prototype's text.
/// Test: `architect_rc_matches_the_freeze_goldens`,
/// `rc_restore_result_reports_timeout_and_spawn_failure`.
pub fn rc_restore_result(session: &str, exit: RcExit<'_>) -> RcRun {
    let (code, stdout) = match exit {
        RcExit::Exited { code, stdout } => (code, stdout),
        RcExit::TimedOut => {
            return RcRun::new(RcStatus::Failed, format!("timeout after {RC_TIMEOUT}s"));
        }
        // #12294: `e` is the caller's spawn error text; Python prints an OSError's own str().
        RcExit::NotRun(e) => {
            return RcRun::new(RcStatus::Failed, format!("cannot run rc-restore.sh: {e}"));
        }
    };
    let prefix = format!("{session} ");
    let tail = splitlines(stdout)
        .into_iter()
        .rfind(|l| l.starts_with(&prefix))
        .filter(|l| l.matches(' ').count() >= 2)
        .and_then(|l| l.splitn(3, ' ').nth(2))
        .unwrap_or_default();
    match code {
        0 => RcRun::new(RcStatus::Restored, tail),
        2 => RcRun::new(RcStatus::Skipped, tail),
        _ if tail.is_empty() => RcRun::new(RcStatus::Failed, format!("exit {code}")),
        _ => RcRun::new(RcStatus::Failed, tail),
    }
}

/// The seams the Architect's steps act through.
pub struct ArchitectIo<'a, T: Tmux + ?Sized> {
    /// The re-check capture and, with `check_owner`, the owner read.
    pub tmux: &'a T,
    /// Re-read the pane's session before the runner (the prototype's
    /// `owner=pane_owner`; `false` is its `owner=None`).
    pub check_owner: bool,
    /// `run_rc_restore(session, rename_only)`; the one call that types keys.
    pub runner: &'a mut dyn FnMut(&str, bool) -> RcRun,
}

/// [`architect_rc_step`]'s `(alerts, ran, fanout)`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ArchitectRc {
    /// `rc_restored` / `rc_failed` alerts.
    pub alerts: Vec<Alert>,
    /// The runner was invoked (keys were typed: no wake this cycle).
    pub ran: bool,
    /// A restore succeeded after an account change: check the PMs.
    pub fanout: bool,
}

/// [`architect_name_step`]'s `(alerts, ran)` plus its `poll.log` lines.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NameStep {
    /// The `rc_failed` alert of a failed rename.
    pub alerts: Vec<Alert>,
    /// The runner was invoked.
    pub ran: bool,
    /// `poll.log` messages, without the timestamp `append_log` adds.
    pub log: Vec<String>,
}

/// [`RcStateError::WrongType`] for `book[key]` holding `v`.
fn wrong(book: &str, key: &str, v: &Value, want: &'static str) -> RcStateError {
    RcStateError::WrongType {
        book: book.to_owned(),
        key: key.to_owned(),
        value: v.to_string(),
        want,
    }
}

/// `m.setdefault(key, seed())` as an object; a stored non-object is an error.
// #12294: fail closed like Python's raise; never replace a corrupt book with the seed.
fn object_at<'m>(
    m: &'m mut Map<String, Value>,
    book: &str,
    key: &str,
    seed: fn() -> Map<String, Value>,
) -> Result<&'m mut Map<String, Value>, RcStateError> {
    match m
        .entry(key.to_owned())
        .or_insert_with(|| Value::Object(seed()))
    {
        Value::Object(o) => Ok(o),
        other => Err(wrong(book, key, other, "an object")),
    }
}

fn seed_rc() -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("last".to_owned(), json!(0));
    m.insert("skips".to_owned(), json!(0));
    m
}

fn seed_name() -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("last".to_owned(), json!(0));
    m
}

/// `book[key]` (`default` None) or `book.get(key, default)`, read by `get`.
// #12294: a present value of the wrong type is an error, never 0; an absent
// required key is Python's KeyError.
fn field<N>(
    m: &Map<String, Value>,
    book: &str,
    key: &str,
    default: Option<N>,
    get: fn(&Value) -> Option<N>,
    want: &'static str,
) -> Result<N, RcStateError> {
    match m.get(key) {
        Some(v) => get(v).ok_or_else(|| wrong(book, key, v, want)),
        None => default.ok_or_else(|| RcStateError::Missing {
            book: book.to_owned(),
            key: key.to_owned(),
        }),
    }
}

/// A stored time: any JSON number.
fn time_of(
    m: &Map<String, Value>,
    book: &str,
    key: &str,
    default: Option<f64>,
) -> Result<f64, RcStateError> {
    field(m, book, key, default, Value::as_f64, "a number")
}

/// A stored count: a JSON integer.
fn count_of(
    m: &Map<String, Value>,
    book: &str,
    key: &str,
    default: Option<i64>,
) -> Result<i64, RcStateError> {
    field(m, book, key, default, Value::as_i64, "an integer")
}

/// `pane_owner(pane)`: the session that owns `pane` (read-only).
fn pane_owner<T: Tmux + ?Sized>(tmux: &T, pane: &PaneId) -> Result<String, TmuxError> {
    let out = tmux.run(&[
        "display-message",
        "-p",
        "-t",
        pane.as_target(),
        "#{session_name}",
    ])?;
    Ok(strip(&out).to_owned())
}

/// Alerts for one pane's Remote Control state. Pure but for `runner`.
///
/// Why: an account change drops Remote Control on every PM at once; Bob wants
/// it restored without anyone typing (2026-10-02 17:27Z).
/// What: no `/rc failed` marker clears `state["rc"][session]`. With it, a run
/// happens at most once per [`RC_DEBOUNCE`] s; a busy pane or a box outside
/// `idle_boxes` is a skip, not a failure: it retries next poll and alerts
/// `rc_failed` (fingerprint `skips`) from [`RC_SKIPS_ALERT`] consecutive
/// skips. A run that is not a skip alerts `rc_restored` or `rc_failed`.
/// A stored book, `last` or `skips` that is absent from an existing entry or
/// of the wrong type is an [`RcStateError`]; the runner is not called and
/// `state` is unchanged.
/// Test: `architect_rc_matches_the_freeze_goldens`,
/// `rc_step_runner_failure_alerts_rc_failed`,
/// `corrupt_rc_state_is_an_error_and_writes_nothing`.
pub fn rc_step(
    state: &mut Map<String, Value>,
    session: &str,
    pane: &str,
    info: &PaneInfo,
    now: f64,
    runner: &mut dyn FnMut(&str) -> RcRun,
    idle_boxes: &[&str],
) -> Result<Vec<Alert>, RcStateError> {
    let book = object_at(state, "state", "rc", Map::new)?;
    if !info.rc_failed {
        book.remove(session);
        return Ok(Vec::new());
    }
    let e = object_at(book, "rc", session, seed_rc)?;
    let path = format!("rc.{session}");
    if now - time_of(e, &path, "last", None)? < RC_DEBOUNCE {
        return Ok(Vec::new());
    }
    // #12294: read before the runner so a corrupt count never follows typed keys.
    let skips = count_of(e, &path, "skips", None)?;
    let box_now = info.box_reading.as_str();
    let run = if info.busy || !idle_boxes.contains(&box_now) {
        let detail = if info.busy {
            "pane busy".to_owned()
        } else {
            format!("input {box_now}")
        };
        RcRun::new(RcStatus::Skipped, detail)
    } else {
        runner(session)
    };
    if run.status == RcStatus::Skipped {
        let skips = skips + 1;
        e.insert("skips".to_owned(), json!(skips));
        if skips >= RC_SKIPS_ALERT {
            let detail = format!("rc restore skipped {skips} polls: {}", run.detail);
            return Ok(vec![alert(
                "rc_failed",
                "skips",
                &detail,
                session,
                pane,
                now,
            )]);
        }
        return Ok(Vec::new());
    }
    e.insert("last".to_owned(), json!(now));
    e.insert("skips".to_owned(), json!(0));
    let kind = if run.status == RcStatus::Restored {
        "rc_restored"
    } else {
        "rc_failed"
    };
    let f = fingerprint(&format!("{kind}{}", py_float_repr(now)));
    Ok(vec![alert(
        kind,
        &f,
        run.detail_or_status(),
        session,
        pane,
        now,
    )])
}

/// True when a re-read pane is not strictly idle (`empty` box, no turn, no dialog).
fn not_idle(p: &PaneInfo) -> bool {
    p.busy || p.dialog.is_some() || p.box_reading.as_str() != "empty"
}

/// `(alerts, ran, fanout)` for the Architect's own pane after a `/login`.
///
/// Why: Bob, 2026-10-07: a login to a different account must rename the
/// Architect to tm-architect again; the skip set keeps it out of the PM loop.
/// What: triggers on `/rc failed` or a `✻<account>` field that differs from
/// `state["architect_account"]` (first sight only records it; the record
/// moves only after a restore succeeds, so a failed one retries). Acts
/// through [`rc_step`] on a strictly `empty` box; the guard re-reads the
/// owner (with `check_owner`) and the pane right before the runner, so a turn
/// started since the cycle's capture is never typed over. ar-T75: an account
/// change while the status line shows a connected `/rc` only moves the
/// record and types nothing. A corrupt rc book is [`rc_step`]'s
/// [`RcStateError`], returned with `state` unchanged.
/// Test: `architect_rc_matches_the_freeze_goldens`,
/// `architect_rc_capture_error_is_a_skip_and_types_nothing`,
/// `corrupt_rc_state_is_an_error_and_writes_nothing`.
pub fn architect_rc_step<T: Tmux + ?Sized>(
    state: &mut Map<String, Value>,
    pane: &PaneId,
    info: &PaneInfo,
    now: f64,
    io: &mut ArchitectIo<'_, T>,
) -> Result<ArchitectRc, RcStateError> {
    let acct = info.account.as_deref().filter(|a| !a.is_empty());
    let mut rec = state
        .get("architect_account")
        .filter(|v| !v.is_null())
        .cloned();
    // #12294: the first-sight record is written only after rc_step reads its book.
    let first_sight = acct.is_some() && rec.is_none();
    if first_sight {
        rec = acct.map(|a| json!(a));
    }
    let changed = acct.is_some_and(|a| {
        rec.as_ref()
            .is_some_and(|r| truthy(r) && r.as_str() != Some(a))
    });
    if let Some(a) = acct
        && changed
        && info.rc_active
        && !info.rc_failed
    {
        state.insert("architect_account".to_owned(), json!(a));
        return Ok(ArchitectRc::default());
    }
    let pid = pane.as_target();
    let mut ran = false;
    let mut guarded = |session: &str| -> RcRun {
        if io.check_owner {
            match pane_owner(io.tmux, pane) {
                Ok(o) if o == SUPERVISOR => {}
                // ar-Tdj@1205: the exact session, never a sibling.
                Ok(_) => {
                    let detail = format!("pane {pid} is not session {SUPERVISOR}");
                    return RcRun::new(RcStatus::Skipped, detail);
                }
                Err(e) => {
                    let detail = format!("re-check capture failed: {e}");
                    return RcRun::new(RcStatus::Skipped, detail);
                }
            }
        }
        let fresh = match capture(io.tmux, pane) {
            Ok(raw) => parse_pane(&raw),
            Err(e) => {
                let detail = format!("re-check capture failed: {e}");
                return RcRun::new(RcStatus::Skipped, detail);
            }
        };
        if not_idle(&fresh) {
            return RcRun::new(RcStatus::Skipped, "pane not idle on re-check");
        }
        ran = true;
        (io.runner)(session, false)
    };
    let mut trigger = info.clone();
    trigger.rc_failed = changed || info.rc_failed;
    let alerts = rc_step(
        state,
        SUPERVISOR,
        pid,
        &trigger,
        now,
        &mut guarded,
        &["empty"],
    )?;
    let restored = alerts.iter().any(|a| a.kind == "rc_restored");
    if let Some(a) = acct
        && (first_sight || restored)
    {
        state.insert("architect_account".to_owned(), json!(a));
    }
    Ok(ArchitectRc {
        alerts,
        ran,
        fanout: restored && changed,
    })
}

/// `(alerts, ran)` for the Architect's session name, whatever event unset it.
///
/// Why: Bob 2026-12-09 19:14Z: after an account change, a relaunch or
/// self-clear, and a fleet restart the session must be named tm-architect
/// with nobody typing (ar-Tg8@1209).
/// What: the name is the box's top-rule label (`info.session_name`). Equal
/// to [`SUPERVISOR`]: nothing. Otherwise, at the first strictly idle point
/// and after a re-read of the owner and the pane, runs the runner with
/// `rename_only` (the full restore when `reconnect` and no Remote Control is
/// connected). A skip waits [`RC_NAME_SKIP_DEBOUNCE`] s; at most one run per
/// [`RC_DEBOUNCE`] s; a failure alerts `rc_failed` under a fixed fingerprint,
/// and from [`RC_NAME_FAILS_BACKOFF`] failures in a row the gap is
/// [`RC_NAME_BACKOFF`] s. State: `state["architect_name"]`. A stored book
/// that is not an object, or a `last` (required), `fails` or `skip` of the
/// wrong type, is an [`RcStateError`]: nothing is read from tmux, typed or
/// written.
/// Test: `architect_rc_matches_the_freeze_goldens`,
/// `architect_name_capture_error_logs_and_types_nothing`,
/// `corrupt_architect_name_state_is_an_error_and_types_nothing`.
pub fn architect_name_step<T: Tmux + ?Sized>(
    state: &mut Map<String, Value>,
    pane: &PaneId,
    info: &PaneInfo,
    now: f64,
    io: &mut ArchitectIo<'_, T>,
    reconnect: bool,
) -> Result<NameStep, RcStateError> {
    const BOOK: &str = "architect_name";
    let mut out = NameStep::default();
    let book = object_at(state, "state", BOOK, seed_name)?;
    if !info.has_box {
        return Ok(out);
    }
    if info.session_name == SUPERVISOR {
        book.insert("fails".to_owned(), json!(0));
        return Ok(out);
    }
    // #12294: every gate value is read before any tmux read or run; none reads as 0.
    let fails = count_of(book, BOOK, "fails", Some(0))?;
    let last = time_of(book, BOOK, "last", None)?;
    let skip = time_of(book, BOOK, "skip", Some(0.0))?;
    let gap = if fails >= RC_NAME_FAILS_BACKOFF {
        RC_NAME_BACKOFF
    } else {
        RC_DEBOUNCE
    };
    if now - last < gap || now - skip < RC_NAME_SKIP_DEBOUNCE {
        return Ok(out);
    }
    if not_idle(info) {
        return Ok(out);
    }
    let full = reconnect && !info.rc_active;
    let checked = if io.check_owner {
        pane_owner(io.tmux, pane).map(|o| o == SUPERVISOR)
    } else {
        Ok(true)
    };
    let fresh = match checked.and_then(|ok| ok.then(|| capture(io.tmux, pane)).transpose()) {
        Ok(Some(raw)) => parse_pane(&raw),
        Ok(None) => return Ok(out),
        Err(e) => {
            out.log
                .push(format!("architect name re-check capture ERROR {e}"));
            return Ok(out);
        }
    };
    if not_idle(&fresh) || fresh.session_name == SUPERVISOR {
        return Ok(out);
    }
    let run = (io.runner)(SUPERVISOR, !full);
    out.ran = true;
    if run.status == RcStatus::Skipped {
        book.insert("skip".to_owned(), json!(now));
        return Ok(out);
    }
    book.insert("last".to_owned(), json!(now));
    if run.status == RcStatus::Restored {
        let was = if info.session_name.is_empty() {
            "unnamed"
        } else {
            info.session_name.as_str()
        };
        out.log.push(format!(
            "architect name set to {SUPERVISOR} (was {})",
            py_repr(was)
        ));
        return Ok(out);
    }
    // A fixed fingerprint dedups the alert across retries.
    book.insert("fails".to_owned(), json!(fails + 1));
    let detail = format!("session name not set: {}", run.detail_or_status());
    out.alerts.push(alert(
        "rc_failed",
        &fingerprint("architect-name-not-set"),
        &detail,
        SUPERVISOR,
        pane.as_target(),
        now,
    ));
    Ok(out)
}
