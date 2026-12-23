//! The port of `dashboard_add.py`: the dashboard form that adds a ledger task or goal (#12029 P2i).
//!
//! Why: adding a task or goal from the page must be deterministic: one
//! server-side path writes the Intent Ledger, the linked dashboard document
//! and one `il_steers` notice, with no model step. During the overlap the
//! frozen server and the port write the same ledger and store, so the port
//! must make the same `datg` calls, write the same documents and answer
//! with the same status and text.
//! What: [`text_field`] and [`int_field`] (the body checks), [`add_task`],
//! [`add_goal`], [`apply`] (by `kind`) and [`post`] (the handler's answer
//! after its guard: `by` checked outside the `try` as the script does, then
//! the status of each outcome). Ledger calls go through [`ledger::Ledger`]
//! (`datg` on `PATH`), dashboard creates through [`ledger::DashDb`]
//! (`dashboard-db`'s code in process, the store's `flock` and writer class).
//! The item is [`item::new_item`]. The console dashboard serves it (#12717 PR3b).
//! Intended divergences, each pinned: `datg` runs from `PATH` where the
//! script runs `python3 -I datg.py` and imports `load_state` (so a timeout
//! names `datg`, and the state read is `datg show`); `dashboard-db` runs in
//! process, so it cannot time out (`datg_runs_from_path_end_to_end`,
//! `dashboard_add_recordings_replay_clean_against_the_port`). The script's
//! fail-open and mislabelled arms are kept (rulings Q5, Q6), each pinned in
//! `tests.rs`. Known gap: a dashboard goal rank past `i64` is skipped by the
//! `max + 1` default.
//! Test: `dashboard_add_recordings_replay_clean_against_the_port`, the
//! error-arm tests in `tests.rs`.

pub mod cases;
pub(crate) mod item;
pub(crate) mod ledger;
#[cfg(test)]
mod tests;

use crate::clock::Clock;
use crate::dashboard::pydb::{dict, s};
use crate::dashboard::store::py::{PyStore, PyStoreError};
use crate::pyjson_load::{PyInt, PyValue, loads};
use crate::pystr::{splitlines, strip};
use crate::pyval::{dumps, get, truthy};
use item::{Raised, key};
use ledger::{DashDb, Fault, Ledger, err_text, ledger_error};

/// `TITLE_MAX`.
pub const TITLE_MAX: usize = 160;
/// `TEXT_MAX`.
pub const TEXT_MAX: usize = 300;

/// `AddError`: a refused or half-done add, with its HTTP status.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{msg}")]
pub struct AddError {
    /// `str(e)`.
    pub msg: String,
    /// `e.status`.
    pub status: u16,
}

/// How an add ended other than in success.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AddFail {
    /// `AddError`.
    #[error("{0}")]
    Refused(AddError),
    /// `DatgError`, `OSError` or `SubprocessError`: `str(e)` (the handler's 502).
    #[error("{0}")]
    Escape(String),
    /// Any other exception: `<Class>: <message>`.
    #[error("{0}")]
    Uncaught(String),
}

impl From<AddError> for AddFail {
    fn from(e: AddError) -> Self {
        Self::Refused(e)
    }
}

fn refuse<T>(msg: impl Into<String>) -> Result<T, AddFail> {
    Err(AddFail::Refused(AddError {
        msg: msg.into(),
        status: 400,
    }))
}

fn raised(r: Raised) -> AddFail {
    AddFail::Uncaught(r)
}

fn fault(f: Fault) -> AddFail {
    match f {
        Fault::Datg(m) | Fault::Os(m) | Fault::Timeout(m) => AddFail::Escape(m),
        Fault::Uncaught(m) => AddFail::Uncaught(m),
    }
}

fn store_fail(e: PyStoreError) -> AddFail {
    match e {
        PyStoreError::Os { msg, .. } => AddFail::Escape(msg),
        e => AddFail::Uncaught(format!("{}: {e}", e.class())),
    }
}

/// The handler's answer.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Reply {
    /// `_send(status, body)`.
    Sent(u16, PyValue),
    /// `_err(status, code, message)`.
    Err(u16, &'static str, String),
    /// An exception the handler does not catch: `<Class>: <message>`.
    Uncaught(String),
}

/// Why: every text field is checked the same way, in code points after a Unicode strip.
/// What: `_text(body, key, required, limit)`: a non-string is `""`; empty
/// and required, or longer than `limit`, is refused naming the key with `_`
/// as a space.
/// Test: `dashboard_add_recordings_replay_clean_against_the_port` (`cases-item`, `cases-add`).
///
/// # Errors
/// The `AddError` (400).
pub(crate) fn text_field(
    body: &PyValue,
    k: &str,
    required: bool,
    limit: usize,
) -> Result<String, AddError> {
    let v = match get(body, k) {
        Some(PyValue::Str(t)) => strip(t).to_owned(),
        _ => String::new(),
    };
    let name = k.replace('_', " ");
    let err = |msg: String| AddError { msg, status: 400 };
    if required && v.is_empty() {
        return Err(err(format!("{name} is required")));
    }
    if v.chars().count() > limit {
        return Err(err(format!("{name} is over {limit} characters")));
    }
    Ok(v)
}

/// Why: priority and rank take whole numbers only; a bool or a float is refused.
/// What: `_int(body, key, lo, hi)`: absent, `null` or `""` is `None`; else an
/// `int` (never a `bool`) from `lo` to `hi`.
/// Test: `dashboard_add_recordings_replay_clean_against_the_port` (`cases-item`).
///
/// # Errors
/// `<key> must be a whole number from <lo> to <hi>` (400).
pub(crate) fn int_field(
    body: &PyValue,
    k: &str,
    lo: i64,
    hi: i64,
) -> Result<Option<i64>, AddError> {
    match get(body, k) {
        None | Some(PyValue::Null) => Ok(None),
        Some(PyValue::Str(t)) if t.is_empty() => Ok(None),
        Some(PyValue::Int(PyInt::Small(n))) if (lo..=hi).contains(n) => Ok(Some(*n)),
        _ => Err(AddError {
            msg: format!("{k} must be a whole number from {lo} to {hi}"),
            status: 400,
        }),
    }
}

/// One add's context: the store, the ledger, the writers and the clock.
pub(crate) struct Add<'a> {
    /// `srv.store`.
    pub(crate) store: &'a PyStore,
    /// `srv.architect_il`.
    pub(crate) il: &'a str,
    /// `datg`.
    pub(crate) ledger: &'a dyn Ledger,
    /// `dashboard-db`.
    pub(crate) db: &'a dyn DashDb,
    /// `datetime.now`.
    pub(crate) clock: &'a dyn Clock,
    /// What the script prints to stderr (`dash_goal`'s warning).
    pub(crate) stderr: std::cell::RefCell<String>,
}

impl Add<'_> {
    fn now(&self) -> String {
        crate::il::time::fmt_sec(self.clock.now_unix().floor() as i64)
    }

    /// `_datg(il, args)`: stdout stripped, or the ledger's refusal (400).
    fn datg(&self, args: &[String]) -> Result<String, AddFail> {
        let mut argv = vec!["--project".to_owned(), self.il.to_owned()];
        argv.extend_from_slice(args);
        let ran = self.ledger.call(&argv, None).map_err(fault)?;
        if ran.rc != 0 {
            return refuse(ledger_error(&ran.stderr));
        }
        Ok(strip(&ran.stdout).to_owned())
    }

    /// `_dash(root, args)`: the parsed stdout (`{}` when empty), or a 502.
    fn dash(&self, args: &[String]) -> Result<PyValue, AddFail> {
        let ran = self.db.run(&self.store.root, args);
        let msg = err_text(&ran.stderr);
        if ran.rc != 0 {
            let why = if msg.is_empty() { "no message" } else { &msg };
            return Err(AddFail::Refused(AddError {
                msg: format!("dashboard write failed: {why}"),
                status: 502,
            }));
        }
        let out = strip(&ran.stdout);
        if out.is_empty() {
            return Ok(dict(vec![]));
        }
        loads(out).map_err(|e| AddFail::Uncaught(format!("JSONDecodeError: {}", e.py_str())))
    }

    fn docs(&self, coll: &str) -> Result<Vec<crate::dashboard::store::py::PyDocOut>, AddFail> {
        self.store
            .list_docs(&s(coll), None, None, false, None)
            .map_err(store_fail)
    }

    /// `_notify`: one `il_steers` document, actor `page`.
    fn notify(
        &self,
        kind: &str,
        title: &str,
        by: &str,
        il_id: &str,
        dash: &PyValue,
    ) -> Result<(), AddFail> {
        let doc = dict(vec![
            ("status", s("new")),
            ("at", s(&self.now())),
            ("ask_type", s(kind)),
            ("text", s(title)),
            ("by", s(by)),
            ("filed_as", s(il_id)),
            ("dash", dash.clone()),
        ]);
        self.store
            .add(&s("il_steers"), Some(&doc), Some("page"))
            .map(|_| ())
            .map_err(store_fail)
    }
}

/// `<datg stdout>.splitlines()[-1].strip()`.
fn last_line(out: &str) -> Result<String, AddFail> {
    splitlines(out)
        .last()
        .map(|l| strip(l).to_owned())
        .ok_or_else(|| AddFail::Uncaught("IndexError: list index out of range".into()))
}

/// `_il_goal(st, dash_goal)`: the ledger goal whose `maps` is it, else whose id suffix is it.
fn il_goal(st: &PyValue, dash_goal: &str) -> Result<Option<String>, Raised> {
    for g in item::items(key(st, "goals")?)? {
        let maps = get(g, "maps").filter(|v| truthy(v));
        let mapped = match maps {
            None => dash_goal.is_empty(),
            Some(PyValue::Str(m)) => m == dash_goal,
            Some(_) => false,
        };
        let id = match key(g, "id")? {
            PyValue::Str(id) => id,
            other => {
                return Err(format!(
                    "AttributeError: '{}' object has no attribute 'split'",
                    crate::pyval::type_name(other)
                ));
            }
        };
        if mapped || id.split_once('-').map_or(id.as_str(), |(_, b)| b) == dash_goal {
            return Ok(Some(id.clone()));
        }
    }
    Ok(None)
}

fn owned(v: &[&str]) -> Vec<String> {
    v.iter().map(|x| (*x).to_owned()).collect()
}

/// `{"ok": True, "kind": kind, "id": id, "dash": dash}`.
fn answer(kind: &str, id: &str, dash: PyValue) -> PyValue {
    dict(vec![
        ("ok", PyValue::Bool(true)),
        ("kind", s(kind)),
        ("id", s(id)),
        ("dash", dash),
    ])
}

/// Why: the task form: ledger first (its ids, checks and WIP cap), then the item, then the notice.
/// What: `add_task`: the field checks; a dashboard goal must be active and
/// map to a ledger goal; a session must be known; `datg add T`, `datg
/// update --priority` when given, `datg show`, the item ([`item::new_item`],
/// the session when given) through `dashboard-db create items T`, then
/// `_notify`. A failure after `datg add` inside the script's `try` is the
/// 502 naming the ledger task; any other exception escapes as the script's.
/// Test: `dashboard_add_recordings_replay_clean_against_the_port`,
/// `a_failed_priority_update_is_reported_as_a_missing_item`,
/// `a_state_read_after_the_add_escapes_as_nothing_was_added`.
///
/// # Errors
/// [`AddFail`].
pub(crate) fn add_task(a: &Add, body: &PyValue, by: &str) -> Result<PyValue, AddFail> {
    let title = text_field(body, "title", true, TITLE_MAX)?;
    let done = text_field(body, "done_when", true, TEXT_MAX)?;
    let prio = int_field(body, "priority", 1, 5)?;
    let session = text_field(body, "session", false, 60)?;
    let dgoal = text_field(body, "goal", false, 24)?;
    let mut args = owned(&["add", "T", "--title", &title, "--done-when", &done]);
    if !dgoal.is_empty() {
        let active = a.docs("goals")?.iter().any(|d| {
            let life = get(&d.data, "lifecycle");
            d.id == dgoal
                && (matches!(life, None | Some(PyValue::Null))
                    || crate::pyval::is_str(life, "active"))
        });
        if !active {
            return refuse(format!("goal {dgoal} is not an active dashboard goal"));
        }
        let st = ledger::load_state(a.ledger, a.il).map_err(fault)?;
        match il_goal(&st, &dgoal).map_err(raised)? {
            Some(g) if !g.is_empty() => args.extend(owned(&["--goal", &g])),
            _ => return refuse(format!("goal {dgoal} has no goal in the ledger")),
        }
    }
    if !session.is_empty() {
        let known = a
            .docs("sessions")?
            .iter()
            .any(|d| crate::pyval::is_str(get(&d.data, "name"), &session));
        if !known {
            return refuse(format!("session {session} is not a known session"));
        }
        args.extend(owned(&["--to", &session]));
    }
    let tid = last_line(&a.datg(&args)?)?;
    let made = (|| -> Result<PyValue, AddFail> {
        if let Some(p) = prio {
            a.datg(&owned(&["update", &tid, "--priority", &p.to_string()]))?;
        }
        let st = ledger::load_state(a.ledger, a.il).map_err(fault)?;
        let mut found = None;
        for x in item::items(key(&st, "tasks").map_err(raised)?).map_err(raised)? {
            if crate::pyval::is_str(Some(key(x, "id").map_err(raised)?), &tid) {
                found = Some(x);
                break;
            }
        }
        let t = found.ok_or_else(|| AddFail::Uncaught("StopIteration: ".into()))?;
        let mut warn = String::new();
        let made = item::new_item(t, "ar-", Some(&st), &a.now(), &mut warn);
        a.stderr.borrow_mut().push_str(&warn);
        let mut doc = made.map_err(raised)?;
        if !session.is_empty() {
            doc = crate::dashboard::pydb::set(&doc, "session", s(&session));
        }
        a.dash(&owned(&[
            "create",
            "items",
            "T",
            "--json",
            &dumps(&doc, None, true),
        ]))
    })();
    let res = match made {
        Err(AddFail::Refused(e)) => {
            return Err(AddFail::Refused(AddError {
                msg: format!(
                    "task {tid} is in the ledger but its dashboard item was not made ({e}); the next sync adds it"
                ),
                status: 502,
            }));
        }
        r => r?,
    };
    let dash = dash_id(&res, true)?;
    a.notify("task", &title, by, &tid, &dash)?;
    Ok(answer("task", &tid, dash))
}

/// `res.get("id") or res.get("doc", {}).get("id") or ""` (the `doc` arm for items only).
fn dash_id(res: &PyValue, with_doc: bool) -> Result<PyValue, AddFail> {
    let not_dict = |v: &PyValue| {
        AddFail::Uncaught(format!(
            "AttributeError: '{}' object has no attribute 'get'",
            crate::pyval::type_name(v)
        ))
    };
    if !matches!(res, PyValue::Dict(_)) {
        return Err(not_dict(res));
    }
    if let Some(id) = get(res, "id").filter(|v| truthy(v)) {
        return Ok(id.clone());
    }
    if with_doc && let Some(doc) = get(res, "doc") {
        if !matches!(doc, PyValue::Dict(_)) {
            return Err(not_dict(doc));
        }
        if let Some(id) = get(doc, "id").filter(|v| truthy(v)) {
            return Ok(id.clone());
        }
    }
    Ok(s(""))
}

/// Why: the goal form: the ledger goal, its dashboard goal, then the mapping between them.
/// What: `add_goal`: title, finish and rank checks; a rank already on a
/// dashboard goal is refused; `datg add G` (`--rank` when given), the
/// dashboard goal (rank given, else the largest dashboard rank + 1, ruling
/// Q6), `datg update <id> --maps <dashboard id>`, then `_notify`.
/// Test: `dashboard_add_recordings_replay_clean_against_the_port`,
/// `goal_rank_defaults_to_the_dashboard_max_plus_one`.
///
/// # Errors
/// [`AddFail`].
pub(crate) fn add_goal(a: &Add, body: &PyValue, by: &str) -> Result<PyValue, AddFail> {
    let title = text_field(body, "title", true, TITLE_MAX)?;
    let finish = text_field(body, "finish", true, TEXT_MAX)?;
    let rank = int_field(body, "rank", 1, 999)?;
    let ranks: Vec<i64> = a
        .docs("goals")?
        .iter()
        .filter_map(|d| match get(&d.data, "rank") {
            Some(PyValue::Int(PyInt::Small(n))) => Some(*n),
            Some(PyValue::Bool(b)) => Some(i64::from(*b)),
            _ => None,
        })
        .collect();
    if let Some(r) = rank
        && ranks.contains(&r)
    {
        return refuse(format!(
            "rank {r} is already taken; leave it empty to add the goal last"
        ));
    }
    let mut args = owned(&["add", "G", "--title", &title, "--finish", &finish]);
    if let Some(r) = rank {
        args.extend(owned(&["--rank", &r.to_string()]));
    }
    let gid = last_line(&a.datg(&args)?)?;
    let dash_rank =
        rank.unwrap_or_else(|| ranks.iter().copied().max().unwrap_or(0).saturating_add(1));
    let doc = dict(vec![
        ("kind", s("directed")),
        ("title", s(&title)),
        ("finish_line", s(&finish)),
        ("lifecycle", s("active")),
        ("rank", PyValue::Int(PyInt::Small(dash_rank))),
        ("updated", s(&a.now())),
    ]);
    let made = (|| -> Result<PyValue, AddFail> {
        let res = a.dash(&owned(&[
            "create",
            "goals",
            "G",
            "--json",
            &dumps(&doc, None, true),
        ]))?;
        let dash = dash_id(&res, false)?;
        a.datg(&owned(&[
            "update",
            &gid,
            "--maps",
            &crate::pyval::py_str(&dash),
        ]))?;
        Ok(dash)
    })();
    let dash = match made {
        Err(AddFail::Refused(e)) => {
            return Err(AddFail::Refused(AddError {
                msg: format!(
                    "goal {gid} is in the ledger but its dashboard goal or mapping was not finished ({e})"
                ),
                status: 502,
            }));
        }
        r => r?,
    };
    a.notify("goal", &title, by, &gid, &dash)?;
    Ok(answer("goal", &gid, dash))
}

/// `apply(store, il, body, by)`: `kind` must be `task` or `goal`.
///
/// # Errors
/// [`AddFail`].
pub(crate) fn apply(a: &Add, body: &PyValue, by: &str) -> Result<PyValue, AddFail> {
    match get(body, "kind") {
        Some(PyValue::Str(k)) if k == "task" => add_task(a, body, by),
        Some(PyValue::Str(k)) if k == "goal" => add_goal(a, body, by),
        _ => refuse("kind must be task or goal"),
    }
}

/// Why: the server's answer, so a caller needs one call per request.
/// What: `handle` after the guard and body read: `by` checked outside the
/// `try` (an over-long one escapes, ruling Q5), then [`apply`]: 201 with
/// the answer, an `AddError` as its status (`bad_request` or
/// `write_failed`), a ledger, OS or subprocess error as 502 `nothing was
/// added: <first 200 code points>`, anything else uncaught.
/// Test: `dashboard_add_recordings_replay_clean_against_the_port`,
/// `an_over_long_by_escapes_the_handler`.
pub(crate) fn post(a: &Add, body: &PyValue) -> Reply {
    let by_body = dict(vec![(
        "by",
        get(body, "by").cloned().unwrap_or(PyValue::Null),
    )]);
    let by = match text_field(&by_body, "by", false, 80) {
        Ok(b) => b,
        Err(e) => return Reply::Uncaught(format!("AddError: {e}")),
    };
    match apply(a, body, &by) {
        Ok(out) => Reply::Sent(201, out),
        Err(AddFail::Refused(e)) => {
            let code = if e.status == 400 {
                "bad_request"
            } else {
                "write_failed"
            };
            Reply::Err(e.status, code, e.msg)
        }
        Err(AddFail::Escape(m)) => Reply::Err(
            502,
            "write_failed",
            format!(
                "nothing was added: {}",
                m.chars().take(200).collect::<String>()
            ),
        ),
        Err(AddFail::Uncaught(m)) => Reply::Uncaught(m),
    }
}
