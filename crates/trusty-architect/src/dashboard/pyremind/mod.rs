//! The port of `dashboard_remind.py`: the reminder toast's Done and Snooze (#12029 P2i).
//!
//! Why: a due-reminder toast on the page offers Done and Snooze; both must
//! change the ledger reminder, the source of truth, with the same ops,
//! answers and refusals as the frozen server during the overlap.
//! What: [`check_body`] (the handler's body check: `id` matches
//! `ID_RE`, `n` an `int` 1-999, `action` done or snooze, `minutes` an `int`
//! 5-1440, 60 only when the key is absent), [`build_ops`], [`apply`]
//! (`datg show`, the ops, one `datg batch`) and [`post`] (the handler's
//! answer: 200, 404 for a missing task or reminder, 409 for snoozing a
//! done one, 502 for a failed ledger read or write). The console dashboard
//! serves it (#12717 PR3b).
//! Intended divergence: the state is read with `datg show` and written with
//! one `datg batch` on `PATH`, where the script imports `load_state` and
//! `write_ops_ev` (ruling Q2); a `datg` timeout escapes as the script's
//! uncaught `TimeoutExpired` would (`a_ledger_timeout_escapes_the_handler`).
//! Test: `dashboard_add_recordings_replay_clean_against_the_port`
//! (`cases-remind`), the error-arm tests in `tests.rs`.

pub(crate) mod cases;
#[cfg(test)]
mod tests;

use crate::dashboard::pyadd::Reply;
use crate::dashboard::pyadd::item::{items, key};
use crate::dashboard::pyadd::ledger::{self, Fault, Ledger};
use crate::dashboard::pydb::{dict, s, set};
use crate::pyjson_load::{PyInt, PyValue};
use crate::pyval::{get, py_str, truthy};

/// `DEFAULT_MIN`, `MIN_MIN`, `MAX_MIN`.
pub const DEFAULT_MIN: i64 = 60;
const MIN_MIN: i64 = 5;
const MAX_MIN: i64 = 1440;

/// The 400 text of a body that fails [`check_body`].
pub const BAD_BODY: &str =
    "id (<prefix>-T..), n (integer), action (done|snooze) and minutes (5..1440) are required";

/// How a reminder action ended other than in success.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RemindFail {
    /// `KeyError` (404): its first argument.
    #[error("{0}")]
    NotFound(String),
    /// `ValueError` (409).
    #[error("{0}")]
    Conflict(String),
    /// `DatgError` or `OSError` (502).
    #[error("{0}")]
    Write(String),
    /// Any other exception: `<Class>: <message>`.
    #[error("{0}")]
    Uncaught(String),
}

/// A raised `KeyError: 'k'` is a 404 naming `k`; any other exception is uncaught.
fn raised(r: String) -> RemindFail {
    match r.strip_prefix("KeyError: ") {
        Some(k) => RemindFail::NotFound(k.trim_matches('\'').to_owned()),
        None => RemindFail::Uncaught(r),
    }
}

fn fault(f: Fault) -> RemindFail {
    match f {
        Fault::Datg(m) | Fault::Os(m) => RemindFail::Write(m),
        Fault::Timeout(m) => RemindFail::Uncaught(format!("TimeoutExpired: {m}")),
        Fault::Uncaught(m) => RemindFail::Uncaught(m),
    }
}

/// `ID_RE.match(tid)`: `^[a-z]{2,6}-T[0-9a-z]{2,4}$`, `$` also before a final `\n`.
pub(crate) fn id_ok(tid: &str) -> bool {
    let t = tid.strip_suffix('\n').unwrap_or(tid);
    let Some((code, rest)) = t.split_once("-T") else {
        return false;
    };
    let low = |c: char| c.is_ascii_lowercase();
    (2..=6).contains(&code.len())
        && code.chars().all(low)
        && (2..=4).contains(&rest.len())
        && rest.chars().all(|c| low(c) || c.is_ascii_digit())
}

/// An `int` that is not a `bool`, within `lo..=hi`.
fn whole(v: Option<&PyValue>, lo: i64, hi: i64) -> Option<i64> {
    match v {
        Some(PyValue::Int(PyInt::Small(n))) if (lo..=hi).contains(n) => Some(*n),
        _ => None,
    }
}

/// `str(body.get(k) or "")`.
fn text(body: &PyValue, k: &str) -> String {
    get(body, k)
        .filter(|v| truthy(v))
        .map_or(String::new(), py_str)
}

/// One checked request: `(task id, n, action, minutes)`.
pub(crate) type Checked = (String, i64, String, i64);

/// Why: the handler refuses a malformed body before it reads the ledger.
/// What: the script's one condition, in its order of evaluation; an
/// explicit `minutes: null` is refused (the default applies only when the
/// key is absent).
/// Test: `dashboard_add_recordings_replay_clean_against_the_port` (`cases-remind`),
/// `an_explicit_null_minutes_is_refused_but_an_absent_one_is_60`.
///
/// # Errors
/// `None` for a body the handler answers 400 [`BAD_BODY`].
pub(crate) fn check_body(body: &PyValue) -> Option<Checked> {
    let tid = text(body, "id");
    let action = text(body, "action");
    let default = PyValue::Int(PyInt::Small(DEFAULT_MIN));
    let minutes = get(body, "minutes").unwrap_or(&default);
    if !id_ok(&tid) || !matches!(action.as_str(), "done" | "snooze") {
        return None;
    }
    let n = whole(get(body, "n"), 1, 999)?;
    let minutes = whole(Some(minutes), MIN_MIN, MAX_MIN)?;
    Some((tid, n, action, minutes))
}

/// Why: Done acks reminder #n; Snooze ends it and adds a new one `minutes` out, in one write.
/// What: `build_ops(task, n, action, minutes, now)`: `remind_done` on #n;
/// for a snooze `end: true` and a `remind` at now + minutes (`%Y-%m-%dT%H:%MZ`)
/// with the same `every` and note. A missing reminder is 404, snoozing a
/// done one is 409.
/// Test: `snooze_is_one_batch_call`.
///
/// # Errors
/// [`RemindFail`].
pub(crate) fn build_ops(
    task: &PyValue,
    n: i64,
    action: &str,
    minutes: i64,
    now: f64,
) -> Result<(PyValue, Option<String>), RemindFail> {
    let rs = match get(task, "reminders").filter(|v| truthy(v)) {
        None => Vec::new(),
        Some(v) => items(v).map_err(raised)?,
    };
    let want = PyValue::Int(PyInt::Small(n));
    let mut found = None;
    for x in rs {
        if crate::dashboard::pyderive::py_eq(Some(key(x, "n").map_err(raised)?), Some(&want)) {
            found = Some(x);
            break;
        }
    }
    let id = key(task, "id").map_err(raised)?.clone();
    let Some(r) = found else {
        return Err(RemindFail::NotFound(format!(
            "{} has no reminder #{n}",
            py_str(&id)
        )));
    };
    let done = dict(vec![
        ("op", s("remind_done")),
        ("id", id.clone()),
        ("n", want),
    ]);
    if action == "done" {
        return Ok((PyValue::List(vec![done]), None));
    }
    let done = set(&done, "end", PyValue::Bool(true));
    if crate::pyval::is_str(Some(key(r, "state").map_err(raised)?), "done") {
        return Err(RemindFail::Conflict(format!(
            "reminder #{n} of {} is already done",
            py_str(&id)
        )));
    }
    let at = crate::il::time::fmt_min(now.floor() as i64 + minutes * 60);
    let again = dict(vec![
        ("op", s("remind")),
        ("id", id),
        ("at", s(&at)),
        ("every", get(r, "every").cloned().unwrap_or(PyValue::Null)),
        ("note", key(r, "note").map_err(raised)?.clone()),
    ]);
    Ok((PyValue::List(vec![done, again]), Some(at)))
}

/// Why: one action on one reminder, against the ledger.
/// What: `apply(project, tid, n, action, minutes)`: the state, the task by
/// id (404 `no task <id>`), [`build_ops`], one [`ledger::write_ops`]; the
/// answer `{ok, id, n, action[, at]}`.
/// Test: `dashboard_add_recordings_replay_clean_against_the_port` (`cases-remind`).
///
/// # Errors
/// [`RemindFail`].
pub(crate) fn apply(
    l: &dyn Ledger,
    il: &str,
    req: &Checked,
    now: f64,
) -> Result<PyValue, RemindFail> {
    let (tid, n, action, minutes) = req;
    let st = ledger::load_state(l, il).map_err(fault)?;
    let mut task = None;
    for t in items(key(&st, "tasks").map_err(raised)?).map_err(raised)? {
        if crate::pyval::is_str(Some(key(t, "id").map_err(raised)?), tid) {
            task = Some(t);
            break;
        }
    }
    let task = task.ok_or_else(|| RemindFail::NotFound(format!("no task {tid}")))?;
    let (ops, at) = build_ops(task, *n, action, *minutes, now)?;
    ledger::write_ops(l, il, &ops).map_err(fault)?;
    let mut out = dict(vec![
        ("ok", PyValue::Bool(true)),
        ("id", s(tid)),
        ("n", PyValue::Int(PyInt::Small(*n))),
        ("action", s(action)),
    ]);
    if let Some(at) = at {
        out = set(&out, "at", s(&at));
    }
    Ok(out)
}

/// Why: the server's answer for `POST /api/remind` after its guard.
/// What: [`check_body`] (400), then [`apply`]: 200, 404, 409, 502 `the
/// reminder was not changed: <first 200 code points>`, or uncaught.
/// Test: `dashboard_add_recordings_replay_clean_against_the_port` (`cases-remind`).
pub(crate) fn post(l: &dyn Ledger, il: &str, body: &PyValue, now: f64) -> Reply {
    let Some(req) = check_body(body) else {
        return Reply::Err(400, "bad_request", BAD_BODY.into());
    };
    match apply(l, il, &req, now) {
        Ok(out) => Reply::Sent(200, out),
        Err(RemindFail::NotFound(m)) => Reply::Err(404, "not_found", m),
        Err(RemindFail::Conflict(m)) => Reply::Err(409, "conflict", m),
        Err(RemindFail::Write(m)) => Reply::Err(
            502,
            "write_failed",
            format!(
                "the reminder was not changed: {}",
                m.chars().take(200).collect::<String>()
            ),
        ),
        Err(RemindFail::Uncaught(m)) => Reply::Uncaught(m),
    }
}
