//! G3 delivery displacement and G-5 delivery states (`datg_guards.py`, #12298).
//!
//! Why: checker and repair work can take every running slot, ready work can
//! sit idle (#10800 G3), and a close can claim a delivery its outcome does not
//! prove (#10960 G-5).
//! What: [`delivery_flags`] reports idle ready work, repair displacing
//! delivery and a repair loop; [`delivery_gaps`] caps each claimed delivery
//! state by the evidence in the outcome and flags the difference.
//! Test: `guards_golden_replays_against_the_port` (the `idle-`, `repair-`, `goal-` and `delivery-` cases).

use std::cmp::Ordering;

use super::{
    IDLE_MIN, PyResult, REPAIR_LOOP, dget, err, hashable, index, iter_of, join_ids, py_eq, re_text,
    repr_of,
};
use super::{rx, str_of, text_of, truthy, type_of};
use crate::il::ids::parse_id;
use crate::il::json::Json;
use crate::il::log::Rec;
use crate::pystr::strip;

/// `datg_task.DELIVERY`, lowest first (DOC-87 section 9.5).
pub const DELIVERY: [&str; 4] = ["prepared", "sent", "delivered", "acknowledged"];

fn rank(state: &str) -> usize {
    DELIVERY.iter().position(|s| *s == state).unwrap_or(0)
}

/// `delivery_state(outcome)`: the highest state the outcome has evidence for, else `prepared`.
///
/// # Errors
/// `TypeError` for a truthy non-str outcome.
pub fn delivery_state(outcome: Option<&Json>) -> PyResult<&'static str> {
    Ok(rx::state_evidence(&re_text(outcome)?).unwrap_or(DELIVERY[0]))
}

/// `_state(v)`: a known delivery state, stripped and lowercased; `None` for anything else.
fn state_of(v: Option<&Json>) -> Option<&'static str> {
    let Some(Json::Str(s)) = v else {
        return None;
    };
    let low = strip(s).to_lowercase();
    DELIVERY.iter().copied().find(|d| *d == low)
}

/// One task's G-5 messages; sets its `delivery`. Raises only from [`delivery_state`].
fn check(o: &mut Json) -> PyResult<Vec<String>> {
    let mut ev = delivery_state(o.get("outcome"))?;
    let claim = state_of(o.get("delivery"));
    let mut out = Vec::new();
    match (o.get("delivery"), claim) {
        (Some(v), None) => {
            out.push(format!(
                "state {} is not a delivery state ({}); recorded prepared.",
                repr_of(v),
                DELIVERY.join(", ")
            ));
            ev = DELIVERY[0];
        }
        (_, Some(c)) if rank(c) > rank(ev) => out.push(format!(
            "claims {c} but the outcome evidence supports {ev}; recorded {ev}. Cite the evidence (message id = \
             sent, pane capture = delivered, reply ref = acknowledged)."
        )),
        (_, Some(c)) => ev = c,
        (None, None) => {}
    }
    o.set("delivery", ev);
    match (o.get("needs"), state_of(o.get("needs"))) {
        (Some(v), None) => out.push(format!(
            "needs {} is not a delivery state; delivery not confirmed.",
            repr_of(v)
        )),
        (_, Some(need)) if rank(ev) < rank(need) => out.push(format!(
            "closed done at {ev}; the request needs {need} (DOC-87 9.5: it stays open once enforced)."
        )),
        _ => {}
    }
    Ok(out)
}

/// Why: G-5, a close records the delivery its outcome proves, never more (#10960).
/// What: `delivery_gaps(closed)`: for each `("task", obj)` carrying `delivery` or `needs`, sets
/// `obj["delivery"]` to the claim capped by [`delivery_state`] and returns `(id, FLAG line)` for a
/// claim above its evidence, a state below `needs` and an unknown value; a check that raises
/// records `prepared` and one `delivery not checked` line. Never fails.
/// Test: `guards_golden_replays_against_the_port` (`delivery-gaps`).
pub fn delivery_gaps(closed: &mut [(String, Json)]) -> Vec<(Json, String)> {
    let mut out = Vec::new();
    for (kind, o) in closed.iter_mut() {
        // #12298: a non-dict closed object is skipped; Python's `in` would test its text or items.
        if kind != "task" || !(o.get("delivery").is_some() || o.get("needs").is_some()) {
            continue;
        }
        let tid = o.get("id").cloned().unwrap_or(Json::Null);
        let msgs = check(o).unwrap_or_else(|e| {
            o.set("delivery", DELIVERY[0]);
            vec![format!("delivery not checked ({e}); recorded prepared.")]
        });
        let shown = str_of(&tid);
        out.extend(
            msgs.into_iter()
                .map(|m| (tid.clone(), format!("DATG FLAG delivery: {shown} {m}"))),
        );
    }
    out
}

/// `_is_task(id)`: `ID_RE` matches `str(id or "")` (its `$` also before one final newline) with kind `T`.
fn is_task(id: Option<&Json>) -> bool {
    let s = text_of(id);
    let s = s.strip_suffix('\n').unwrap_or(&s);
    parse_id(s).is_some_and(|(_, kind, _)| kind == 'T')
}

/// `_repair(title)`.
fn is_repair(title: Option<&Json>) -> bool {
    rx::repair(&text_of(title))
}

/// `sorted(active, key=lambda g: g["rank"])`: numbers with numbers, strings with strings.
// #12298: an incomparable pair raises with the types of the first adjacent pair that clash,
// later item first, as list.sort's first comparison does; longer mixed lists may name another pair.
fn sort_by_rank(active: Vec<&Json>) -> PyResult<Vec<&Json>> {
    let mut keyed = Vec::new();
    for g in active {
        keyed.push((index(g, "rank")?, g));
    }
    let class = |v: &Json| match v {
        Json::Int(_) | Json::Float(_) | Json::Bool(_) => 1,
        Json::Str(_) => 2,
        _ => 0,
    };
    for w in keyed.windows(2) {
        let (a, b) = (w[0].0, w[1].0);
        if class(a) == 0 || class(a) != class(b) {
            return err(
                "TypeError",
                format!(
                    "'<' not supported between instances of '{}' and '{}'",
                    type_of(b),
                    type_of(a)
                ),
            );
        }
    }
    let num = |v: &Json| match v {
        Json::Int(n) => *n as f64,
        Json::Float(f) => *f,
        Json::Bool(b) => f64::from(u8::from(*b)),
        _ => 0.0,
    };
    keyed.sort_by(|(a, _), (b, _)| match (a, b) {
        (Json::Str(x), Json::Str(y)) => x.cmp(y),
        _ => num(a).partial_cmp(&num(b)).unwrap_or(Ordering::Equal),
    });
    Ok(keyed.into_iter().map(|(_, g)| g).collect())
}

/// Why: G3, delivery must not wait behind checker work or sit idle unnoticed (#10800).
/// What: `delivery_flags(st, records, now)`: idle ready work (open cards under active goals,
/// none running, no `agents` or `hold`, an int `written_epoch` [`IDLE_MIN`] minutes or more
/// ago), repair displacing delivery (every running card is checker/repair work while the top
/// goal has open delivery cards), and a repair loop ([`REPAIR_LOOP`] or more task `done`
/// records in 24 h, all checker/repair). `records` is [`super::read_log`]'s output.
/// Test: `guards_golden_replays_against_the_port` (the `idle-`, `repair-` and `goal-` cases).
///
/// # Errors
/// What the Python raises: a goal without `rank`, ranks that do not compare, a non-dict
/// goal, task or session, a list id.
pub fn delivery_flags(st: &Json, records: &[Rec], now: f64) -> PyResult<Vec<String>> {
    let (empty, null) = (Json::Obj(Vec::new()), Json::Null);
    let ses = dget(st, "session")?
        .filter(|s| s.truthy())
        .unwrap_or(&empty);
    let goals = iter_of(dget(st, "goals")?)?;
    let mut active = Vec::new();
    for g in &goals {
        if matches!(dget(g, "status")?, Some(Json::Str(s)) if s == "active") {
            active.push(g);
        }
    }
    let active = sort_by_rank(active)?;
    let mut ids = Vec::new();
    for g in &active {
        let id = index(g, "id")?;
        hashable(id, "set element")?;
        ids.push(id);
    }
    let all_tasks = iter_of(dget(st, "tasks")?)?;
    let mut tasks = Vec::new();
    for t in &all_tasks {
        let goal = dget(t, "goal")?.unwrap_or(&null);
        hashable(goal, "set element")?;
        if ids.iter().any(|id| py_eq(id, goal)) {
            tasks.push(t);
        }
    }
    let status = |t: &Json, s: &str| matches!(t.get("status"), Some(Json::Str(x)) if x == s);
    let ready: Vec<&Json> = tasks
        .iter()
        .copied()
        .filter(|t| status(t, "open"))
        .collect();
    let running: Vec<&Json> = tasks
        .iter()
        .copied()
        .filter(|t| status(t, "running"))
        .collect();
    let mut flags = Vec::new();
    let written = match dget(ses, "written_epoch")? {
        Some(Json::Int(n)) => Some(*n),
        Some(Json::Bool(b)) => Some(i64::from(*b)),
        _ => None,
    };
    let idle = written.filter(|w| now - *w as f64 >= (IDLE_MIN * 60) as f64);
    if let Some(w) = idle
        && !ready.is_empty()
        && running.is_empty()
        && !truthy(dget(ses, "agents")?)
        && !truthy(ses.get("hold"))
    {
        flags.push(format!(
            "  FLAG idle ready work: {} ready, no card running and no agent recorded for {} min. Dispatch the \
             top card or record what it waits on.",
            join_ids(&ready[..ready.len().min(6)])?,
            ((now - w as f64) / 60.0).floor() as i64
        ));
    }
    let top = active.first().map(|g| index(g, "id")).transpose()?;
    let waiting: Vec<&Json> = ready
        .iter()
        .copied()
        .filter(|t| {
            top.is_some_and(|id| py_eq(t.get("goal").unwrap_or(&null), id))
                && !is_repair(t.get("title"))
        })
        .collect();
    if !running.is_empty()
        && !waiting.is_empty()
        && running.iter().all(|t| is_repair(t.get("title")))
    {
        flags.push(format!(
            "  FLAG repair displacing delivery: running {} are checker/repair work; delivery cards {} under {} \
             wait. Run one delivery card or record why it cannot run.",
            join_ids(&running[..running.len().min(6)])?,
            join_ids(&waiting[..waiting.len().min(6)])?,
            top.map_or_else(|| "None".to_owned(), str_of)
        ));
    }
    let since = now - 86_400.0;
    let done: Vec<&Json> = records
        .iter()
        .filter(|r| {
            r.kind == "done" && r.t.is_some_and(|t| t as f64 >= since) && is_task(r.rec.get("id"))
        })
        .map(|r| &r.rec)
        .collect();
    let fixes: Vec<&Json> = done
        .iter()
        .copied()
        .filter(|r| is_repair(r.get("note")))
        .collect();
    if fixes.len() >= REPAIR_LOOP && fixes.len() == done.len() {
        flags.push(format!(
            "  FLAG repair loop: {} checker/repair cards closed in 24 h ({}) and no delivery card. Pick the next \
             delivery card before another repair.",
            fixes.len(),
            join_ids(&fixes[fixes.len().saturating_sub(4)..])?
        ));
    }
    Ok(flags)
}
