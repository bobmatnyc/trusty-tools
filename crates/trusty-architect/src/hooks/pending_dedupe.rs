//! The throttles of `pending_hook_dedupe.py` (#12291 W3c-2): which context
//! lines the PostToolUse / UserPromptSubmit hook repeats, and when.
//!
//! Why: the hook ran after every tool call and repeated the same pending line
//! about 130 times a session; each line now speaks on change or every
//! [`REMIND_SECS`], per session, through one state file.
//! What: [`decide`] (pending items and user state), [`turn_speaker`] and
//! [`level_line`] (#13855: a secondary user's own level), [`throttle`] (the
//! `unread_block` and `intake_line` shape) and [`owner_prompt`]. The state
//! file is whatever path the caller passes; the port never resolves the live
//! `inbox/pending-hook-state.json` itself. A state file that cannot be read
//! is empty and a failed save is ignored, as in the script; a raise is a
//! [`PyErr`] named as Python names it.
//! Test: `pending_dedupe_matches_python_goldens`, `owner_prompt_matches_python_goldens`,
//! `secondary_user_level_line_matches_the_bundled_python` (tests/hooks_w3c2_parity.rs).

use std::path::Path;

use crate::hooks::py::{PyErr, eq, no_get, non_owner, py_float, sort_by_key};
use crate::pyjson_load::{PyValue, loads};
use crate::pystr::lstrip;
use crate::pyval::{dumps, get, is_str, py_str, truthy};
use crate::secondary::sender::marked;

/// `REMIND_SECS`: a line repeats unchanged at most this often.
pub const REMIND_SECS: f64 = 900.0;
/// `MAX_SESSIONS`: session entries the state file keeps.
pub const MAX_SESSIONS: usize = 20;
/// `SELF_CLEAR_RESUME`: the start of the prompt `self-clear.sh` types.
pub const SELF_CLEAR_RESUME: &str = "Resume from the Architect IL:";
/// `DAILY_RECONCILE`: the cron prompt, kept out of `NON_OWNER`.
pub const DAILY_RECONCILE: &str = "[daily goal reconcile";
/// The start of a secondary user's prompt (`secondary::intake::on_prompt`), matched
/// in this exact case as the bundled `owner_prompt` does. #13871: kept out of
/// `NON_OWNER`, which also decides what `ilio_stop` rejects.
pub const SECONDARY_USER: &str = "[SECONDARY USER ";

type Dict = Vec<(String, PyValue)>;

/// `_load(path)`: the state dict; unreadable, not JSON or not a dict is `{}`.
pub(crate) fn load(path: &Path) -> Dict {
    let text = std::fs::read(path)
        .ok()
        .and_then(|b| String::from_utf8(b).ok());
    match text.and_then(|t| loads(&t).ok()) {
        Some(PyValue::Dict(d)) => d,
        _ => Vec::new(),
    }
}

/// `_save(path, data)`: write `path.tmp`, then rename; an I/O error is ignored.
pub(crate) fn save(path: &Path, data: &Dict) {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let text = dumps(&PyValue::Dict(data.clone()), None, true);
    // #12291: the script's `except OSError: pass`.
    if std::fs::write(&tmp, text).is_ok() {
        let _ = std::fs::rename(&tmp, path);
    }
}

pub(crate) fn set(d: &mut Dict, k: &str, v: PyValue) {
    match d.iter_mut().find(|(x, _)| x == k) {
        Some(slot) => slot.1 = v,
        None => d.push((k.to_owned(), v)),
    }
}

pub(crate) fn pop(d: &mut Dict, k: &str) {
    d.retain(|(x, _)| x != k);
}

/// `state.get(key) or {}`, raising where a later `.get` would.
pub(crate) fn entry(state: &Dict, key: &str) -> Result<Option<Dict>, PyErr> {
    match state.iter().find(|(k, _)| k == key).map(|(_, v)| v) {
        Some(v) if !truthy(v) => Ok(None),
        None => Ok(None),
        Some(PyValue::Dict(d)) => Ok(Some(d.clone())),
        Some(v) => Err(no_get(v)),
    }
}

fn field<'a>(d: &'a Option<Dict>, k: &str) -> Option<&'a PyValue> {
    d.as_ref()
        .and_then(|d| d.iter().find(|(x, _)| x == k).map(|(_, v)| v))
}

/// `now - float(prev.get(k, 0)) < REMIND_SECS`.
pub(crate) fn recent(prev: &Option<Dict>, k: &str, now: f64) -> Result<bool, PyErr> {
    let last = field(prev, k).map_or(Ok(0.0), py_float)?;
    Ok(now - last < REMIND_SECS)
}

/// `prev.get(k) == text` for a str `text`.
pub(crate) fn same(prev: &Option<Dict>, k: &str, text: &str) -> bool {
    is_str(field(prev, k), text)
}

fn key_err(k: &str) -> PyErr {
    PyErr::new("KeyError", k)
}

fn req<'a>(i: &'a PyValue, k: &str) -> Result<&'a PyValue, PyErr> {
    get(i, k).ok_or_else(|| key_err(k))
}

/// #12502 (baseline 57cb71a473): `ITEM_TEXT`, an item's text in a hook line.
pub(crate) const ITEM_TEXT: usize = 120;

/// Why: a hard slice ended an item mid-word; the reader must see it is cut.
/// What: `msg_limits.short(text, limit)`: `str(text or "")` with whitespace
/// runs folded to one space; unchanged when it fits, else cut at the last
/// word that fits, trailing ` ,;:-` dropped, and ended with `…`.
/// Test: `pending_dedupe_matches_python_goldens` (`all-kinds`, `unicode-text`).
pub(crate) fn short(v: &PyValue, limit: usize) -> String {
    let raw = if truthy(v) { py_str(v) } else { String::new() };
    let t: Vec<char> = raw
        .split(crate::pystr::is_space)
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .collect();
    if t.len() <= limit {
        return t.into_iter().collect();
    }
    let mut head = &t[..limit.saturating_sub(1)];
    if t.get(limit.saturating_sub(1)) != Some(&' ')
        && let Some(sp) = head.iter().rposition(|c| *c == ' ')
        && sp > 0
    {
        head = &head[..sp];
    }
    let kept: String = head.iter().collect();
    format!(
        "{}\u{2026}",
        kept.trim_end_matches([' ', ',', ';', ':', '-'])
    )
}

/// `_cut(i[k])`: [`short`] at [`ITEM_TEXT`] (#12502; was `i[k][:60]`).
fn cut(v: &PyValue) -> String {
    short(v, ITEM_TEXT)
}

/// `x or y`, formatted with `str()`.
fn or_str(
    v: Option<&PyValue>,
    fallback: impl FnOnce() -> Result<String, PyErr>,
) -> Result<String, PyErr> {
    match v {
        Some(v) if truthy(v) => Ok(py_str(v)),
        _ => fallback(),
    }
}

fn qid(i: &PyValue) -> Result<String, PyErr> {
    or_str(get(i, "qid"), || req(i, "id").map(py_str))
}

/// `architect_do_text(i)`.
fn architect_do_text(i: &PyValue) -> Result<String, PyErr> {
    let title = match get(i, "title") {
        Some(t) if truthy(t) => cut(t),
        _ => cut(req(i, "text")?),
    };
    let task = or_str(get(i, "task"), || Ok("MISSING".into()))?;
    let session = or_str(get(i, "session"), || Ok("MISSING".into()))?;
    Ok(format!(
        "{} (architect_do): {title} | task {task} | session {session}",
        qid(i)?
    ))
}

/// One item of the `OWNER ANSWERS PENDING` line.
fn item_text(i: &PyValue) -> Result<String, PyErr> {
    let kind = req(i, "kind")?;
    let k = |s: &str| is_str(Some(kind), s);
    let id = || req(i, "id").map(py_str);
    let text = || req(i, "text").map(cut);
    Ok(if k("interactive") {
        let id = id()?;
        format!(
            "INTERACTIVE: {id} {} -> run scripts/start-architect-questions.sh {id}; never a dialog in tm-architect",
            text()?
        )
    } else if k("nudge") {
        format!(
            "NUDGE {}: {} (relay to {}: check in and move it; then write nudge_cleared_at)",
            id()?,
            text()?,
            or_str(get(i, "session"), || Ok("the owning PM".into()))?
        )
    } else if k("status_request") && is_str(get(i, "via"), "status_requested_at") {
        format!(
            "STATUS {}: {} (write a status update, then status_at)",
            id()?,
            text()?
        )
    } else if k("architect_do") {
        architect_do_text(i)?
    } else if k("ask") {
        let opt = |f: &str| get(i, f).map_or_else(|| "None".to_owned(), py_str);
        format!(
            "ADDED {} ({}, dashboard {}): {} (added from the page, already filed; set il_steers {} status filed)",
            py_str(req(i, "filed_as")?),
            opt("type"),
            opt("dash"),
            text()?,
            id()?
        )
    } else {
        format!("{} ({}): {}", qid(i)?, py_str(kind), text()?)
    })
}

/// `json.dumps(sorted((i["id"], i["kind"], i["at"]) for i in items))`, `""` for none.
fn fingerprint(items: &[&PyValue]) -> Result<String, PyErr> {
    if items.is_empty() {
        return Ok(String::new());
    }
    let mut rows = items
        .iter()
        .map(|i| {
            Ok(PyValue::List(vec![
                req(i, "id")?.clone(),
                req(i, "kind")?.clone(),
                req(i, "at")?.clone(),
            ]))
        })
        .collect::<Result<Vec<_>, PyErr>>()?;
    sort_by_key(&mut rows, |r| r)?;
    Ok(dumps(&PyValue::List(rows), None, true))
}

/// `max(d.get("last", 0), d.get("us_last", 0))` of one session entry.
fn last_seen(v: &PyValue) -> Result<PyValue, PyErr> {
    let PyValue::Dict(_) = v else {
        return Err(no_get(v));
    };
    let zero = PyValue::Int(crate::pyjson_load::PyInt::Small(0));
    let a = get(v, "last").unwrap_or(&zero);
    let b = get(v, "us_last").unwrap_or(&zero);
    Ok(if crate::hooks::py::cmp(b, a)?.is_gt() {
        b.clone()
    } else {
        a.clone()
    })
}

/// Keeps the [`MAX_SESSIONS`] most recent entries, oldest first (the script's `keep`).
fn evict(state: Dict) -> Result<Dict, PyErr> {
    let mut keyed = state
        .into_iter()
        .map(|(k, v)| Ok((last_seen(&v)?, k, v)))
        .collect::<Result<Vec<_>, PyErr>>()?;
    sort_by_key(&mut keyed, |e| &e.0)?;
    let skip = keyed.len().saturating_sub(MAX_SESSIONS);
    Ok(keyed
        .into_iter()
        .skip(skip)
        .map(|(_, k, v)| (k, v))
        .collect())
}

/// Why: an interactive item already queued for a running questions session has
/// its dialog waiting; telling the Architect to start it again is noise (#12294).
/// What: `decide`'s filter at Architect `46b4c60a96`: when any item is
/// `interactive`, `queued()` (`queued_in_questions`) names the parked ids, an
/// error naming none (the script's `except Exception`); each interactive item
/// whose `id` is one of them is dropped. Other items pass untouched.
/// Test: `pending_dedupe_matches_python_goldens` (`interactive-*` cases).
///
/// # Errors
/// An interactive item with no `id` (`KeyError`) or a list or dict `id` (`TypeError`).
fn drop_queued<'a>(
    kept: Vec<&'a PyValue>,
    queued: &dyn Fn() -> Result<Vec<String>, PyErr>,
) -> Result<Vec<&'a PyValue>, PyErr> {
    let interactive = |i: &PyValue| is_str(get(i, "kind"), "interactive");
    if !kept.iter().any(|i| interactive(i)) {
        return Ok(kept);
    }
    // #12294: a tmux or file error means "say it": nothing is parked.
    let parked = queued().unwrap_or_default();
    let mut out = Vec::with_capacity(kept.len());
    for i in kept {
        if interactive(i) {
            match req(i, "id")? {
                PyValue::Str(id) if parked.contains(id) => continue,
                v @ (PyValue::List(_) | PyValue::Dict(_)) => {
                    return Err(PyErr::new(
                        "TypeError",
                        format!("unhashable type: '{}'", crate::pyval::type_name(v)),
                    ));
                }
                _ => {}
            }
        }
        out.push(i);
    }
    Ok(out)
}

/// Why: the pending line and the user state repeat only on change or every
/// [`REMIND_SECS`], per session.
/// What: `decide(items, state_path, session, now, user_state, state_reason)`:
/// `owner_unpark_due` items dropped, then (#12294) an interactive item already
/// in the running questions session's queue ([`drop_queued`]); the `USER STATE:` line when `user_state`
/// is non-empty and changed or due; the `OWNER ANSWERS PENDING` line when the
/// `(id, kind, at)` set changed or is due; the session entry saved only when
/// it changed, the oldest entries evicted past [`MAX_SESSIONS`].
/// Test: `pending_dedupe_matches_python_goldens` (`decide` cases).
///
/// # Errors
/// Where the script raises: an item that is not a dict or lacks `id`,
/// `kind`, `at` or `text`; `at` values that do not compare; a `last` that is
/// not a number; a session entry that is not a dict.
pub(crate) fn decide(
    items: &[PyValue],
    state_path: &Path,
    session: &str,
    now: f64,
    user_state: &str,
    state_reason: &str,
    queued: &dyn Fn() -> Result<Vec<String>, PyErr>,
) -> Result<Option<String>, PyErr> {
    let mut kept = Vec::new();
    for i in items {
        if !matches!(i, PyValue::Dict(_)) {
            return Err(no_get(i));
        }
        if !is_str(get(i, "kind"), "owner_unpark_due") {
            kept.push(i);
        }
    }
    let kept = drop_queued(kept, queued)?;
    let mut state = load(state_path);
    let prev = entry(&state, session)?;
    let ifp = fingerprint(&kept)?;
    let say_items = !ifp.is_empty() && (!same(&prev, "fp", &ifp) || !recent(&prev, "last", now)?);
    let say_state = !user_state.is_empty()
        && (!same(&prev, "us", user_state) || !recent(&prev, "us_last", now)?);
    let old = prev.clone().unwrap_or_default();
    let mut new = old.clone();
    if ifp.is_empty() {
        set(&mut new, "fp", PyValue::Str(String::new()));
    }
    if say_items {
        set(&mut new, "fp", PyValue::Str(ifp.clone()));
        set(&mut new, "last", PyValue::Float(now));
    }
    if say_state {
        set(&mut new, "us", PyValue::Str(user_state.to_owned()));
        set(&mut new, "us_last", PyValue::Float(now));
    }
    if !eq(&PyValue::Dict(new.clone()), &PyValue::Dict(old)) {
        set(&mut state, session, PyValue::Dict(new));
        if state.len() > MAX_SESSIONS {
            state = evict(state)?;
        }
        save(state_path, &state);
    }
    let mut lines = Vec::new();
    if say_state {
        let reason = if state_reason.is_empty() {
            String::new()
        } else {
            format!(" ({state_reason})")
        };
        lines.push(format!("USER STATE: {user_state}{reason}"));
    }
    if say_items {
        let parts = kept
            .iter()
            .map(|i| item_text(i))
            .collect::<Result<Vec<_>, PyErr>>()?;
        lines.push(format!(
            "OWNER ANSWERS PENDING (relay now, r-183): {}",
            parts.join("; ")
        ));
    }
    Ok((!lines.is_empty()).then(|| lines.join("\n")))
}

/// Why: the technical level rides beside the user state, on the same throttle.
/// What: `level_line(state_path, session, level, now, who)`: the throttle key
/// `tl` is the normalized level, `<who>:<level>` for a secondary user `who`
/// (#13855), so a change of level or of reader speaks at once. `None` for the
/// same key within [`REMIND_SECS`]; else the entry gains `tl` and `tl_last`,
/// is saved, and the `TECH LEVEL:` line returns (#12291: the bundled label),
/// naming `who` when set.
/// Test: `pending_dedupe_matches_python_goldens` (`level` cases),
/// `secondary_user_level_line_matches_the_bundled_python`.
///
/// # Errors
/// A session entry that is not a dict, a `tl_last` that is not a number.
pub fn level_line(
    state_path: &Path,
    session: &str,
    level: &str,
    now: f64,
    who: Option<&str>,
) -> Result<Option<String>, PyErr> {
    let level = crate::technical_level::normalize(level);
    // #13855: the bundled key is `f"{who}:{level}" if who else level`.
    let who = who.filter(|w| !w.is_empty());
    let key = who.map_or_else(|| level.to_owned(), |w| format!("{w}:{level}"));
    let mut state = load(state_path);
    let prev = entry(&state, session)?;
    if same(&prev, "tl", &key) && recent(&prev, "tl_last", now)? {
        return Ok(None);
    }
    let mut new = prev.unwrap_or_default();
    set(&mut new, "tl", PyValue::Str(key));
    set(&mut new, "tl_last", PyValue::Float(now));
    set(&mut state, session, PyValue::Dict(new));
    save(state_path, &state);
    Ok(Some(crate::technical_level::line_for(level, who)))
}

/// Why: #13855 (TL-8): a tool call carries no prompt, so the turn's reader is
/// kept from the prompt that began it.
/// What: `turn_speaker(state_path, session, d)`: a UserPromptSubmit stores
/// [`crate::technical_level::speaker`] of its prompt (`""` for the owner) as
/// the session's `tl_who`, saved only when it changed; any other event returns
/// the stored `tl_who` when truthy. `None` is the owner; a stored value that is
/// not a string comes back as it is, and reads [`crate::technical_level::DEFAULT`].
/// Test: `secondary_user_level_line_matches_the_bundled_python`.
///
/// # Errors
/// A session entry that is not a dict.
pub(crate) fn turn_speaker(
    state_path: &Path,
    session: &str,
    d: &PyValue,
) -> Result<Option<PyValue>, PyErr> {
    let mut state = load(state_path);
    let prev = entry(&state, session)?;
    if !is_str(get(d, "hook_event_name"), "UserPromptSubmit") {
        return Ok(field(&prev, "tl_who").filter(|v| truthy(v)).cloned());
    }
    let prompt = match get(d, "prompt") {
        Some(v) if truthy(v) => py_str(v),
        _ => String::new(),
    };
    let who = crate::technical_level::speaker(&prompt).unwrap_or_default();
    // `who != prev.get("tl_who", "")`
    let kept = field(&prev, "tl_who").map_or(who.is_empty(), |v| is_str(Some(v), &who));
    if !kept {
        let mut new = prev.unwrap_or_default();
        set(&mut new, "tl_who", PyValue::Str(who.clone()));
        set(&mut state, session, PyValue::Dict(new));
        save(state_path, &state);
    }
    Ok((!who.is_empty()).then_some(PyValue::Str(who)))
}

/// Why: the unread-message block and the intake line share one throttle.
/// What: `unread_block` (key `unread:<session>`) and `intake_line` (key
/// `intake:<session>`, `force` false): an empty `text` drops the entry and
/// returns `None`; the same text within [`REMIND_SECS`] returns `None` unless
/// `force` (a UserPromptSubmit); else the entry is saved and `text` returns.
/// Test: `pending_dedupe_matches_python_goldens` (`unread`, `intake` cases).
///
/// # Errors
/// An entry that is not a dict, a `last` that is not a number.
pub fn throttle(
    state_path: &Path,
    key: &str,
    text: &str,
    force: bool,
    now: f64,
) -> Result<Option<String>, PyErr> {
    let mut state = load(state_path);
    let raw_prev = state.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone());
    if text.is_empty() {
        if raw_prev.as_ref().is_some_and(truthy) {
            pop(&mut state, key);
            save(state_path, &state);
        }
        return Ok(None);
    }
    if !force {
        let prev = entry(&state, key)?;
        if same(&prev, "fp", text) && recent(&prev, "last", now)? {
            return Ok(None);
        }
    }
    set(
        &mut state,
        key,
        PyValue::Dict(vec![
            ("fp".into(), PyValue::Str(text.to_owned())),
            ("last".into(), PyValue::Float(now)),
        ]),
    );
    save(state_path, &state);
    Ok(Some(text.to_owned()))
}

/// Why: only a prompt the owner typed records an owner signal, acks
/// reminders, or earns a `NAMES` line.
/// What: `owner_prompt(d)`: a UserPromptSubmit whose `str(prompt or "")`,
/// left-stripped, is non-empty, not [`non_owner`], and does not start with
/// `<`, `/`, [`SELF_CLEAR_RESUME`] or [`DAILY_RECONCILE`]; no line of it starts
/// with [`SECONDARY_USER`] (#13886).
/// Test: `owner_prompt_matches_python_goldens`,
/// `a_secondary_user_prompt_gives_no_owner_signal_or_names`.
pub(crate) fn owner_prompt(d: &PyValue) -> bool {
    if !is_str(get(d, "hook_event_name"), "UserPromptSubmit") {
        return false;
    }
    let p = match get(d, "prompt") {
        Some(v) if truthy(v) => py_str(v),
        _ => String::new(),
    };
    let p = lstrip(&p);
    !p.is_empty()
        && !non_owner(p)
        && !marked(p) // #13871: a secondary user is not the owner.
        && !["<", "/", SELF_CLEAR_RESUME, DAILY_RECONCILE]
            .iter()
            .any(|s| p.starts_with(s))
}

/// [`decide`] over the items as JSON text (a list), for callers outside the crate;
/// `queued` names the ids parked in a running questions session (#12294).
/// Test: `pending_dedupe_matches_python_goldens`.
///
/// # Errors
/// As [`decide`]; items that are not a JSON list are a `ValueError`.
pub fn decide_json(
    items: &str,
    state_path: &Path,
    session: &str,
    now: f64,
    user_state: &str,
    state_reason: &str,
    queued: &dyn Fn() -> Result<Vec<String>, PyErr>,
) -> Result<Option<String>, PyErr> {
    match loads(items) {
        Ok(PyValue::List(items)) => decide(
            &items,
            state_path,
            session,
            now,
            user_state,
            state_reason,
            queued,
        ),
        _ => Err(PyErr::new("ValueError", "items are not a JSON list")),
    }
}

/// [`owner_prompt`] over the hook input as JSON text; text that is not a JSON object is false.
/// Test: `owner_prompt_matches_python_goldens`.
pub fn owner_prompt_json(d: &str) -> bool {
    loads(d).is_ok_and(|d| matches!(d, PyValue::Dict(_)) && owner_prompt(&d))
}
