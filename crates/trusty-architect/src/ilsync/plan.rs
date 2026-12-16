//! The planners of `il_dashboard_sync.py`: what each run writes, from the IL and the dashboard items (#12294 W3e-3).
//!
//! Why: the decisions are pure over two JSON lists, so they are tested
//! without a store; only the archive lookups reach outside, through the
//! `archived` callback (the script's `archived_task` / `archived_item`).
//! What: one function per script planner, in its order and with its key
//! rules (an item's `il`, else its `task`, names its IL task; #12294: the
//! mirror, reminder and progress plans read `il` only). Items are the
//! `{id, version, data}` objects `dashboard-db list items` prints.
//! Test: `tests/ilsync_ported.rs`, `tests/ilsync_parity.rs`.

use std::collections::HashSet;

use super::{
    CLOSED_DASH, Crash, Live, OPEN, OPEN_OR_PARKED, data, id_of, is_in, iso_epoch, live_tasks,
    own_il, py_eq, py_eq_opt, py_int, ref_of, sv, truthy, ver_of,
};
use crate::il::Json;
use crate::il::json::obj;
use crate::pystr::strip;
use crate::tasks::track::pm_event::pm_held;

/// `(item id, version, IL entry)`: a dashboard item to mark done.
pub type Close = (String, i64, Json);

/// The archive lookup: the archived IL entry for an id, or `None`.
pub type Archived<'a> = dyn FnMut(&str) -> Option<Json> + 'a;

fn title_of(d: &Json) -> String {
    match d.get("title").filter(|v| v.truthy()) {
        Some(v) => strip(&v.py_str()).to_owned(),
        None => String::new(),
    }
}

/// Why: every open IL task gets one open T item; a closed IL task closes its item.
/// What: `plan(il, items, il_project)`: `(creates, closes)`. An open T item
/// whose IL task is done, live or archived, is closed; every live
/// open, running or parked task with no open item is created (a parked one
/// is created parked).
/// Test: `test_plan`, `test_parked_overflow_task_gets_a_parked_item_once`,
/// `test_done_dashboard_item_does_not_count_as_open`.
///
/// # Errors
/// An item without a usable version.
pub fn plan(
    il: &Json,
    items: &[Json],
    archived: &mut Archived<'_>,
    prefix: &str,
) -> Result<(Vec<Json>, Vec<Close>), Crash> {
    let live = live_tasks(il, prefix);
    let tp = format!("{prefix}T");
    let mut open_by_il = HashSet::new();
    let mut closes = Vec::new();
    for it in items {
        let d = data(it);
        let Some(ilid) = ref_of(d).filter(|s| !s.is_empty()) else {
            continue;
        };
        if sv(d, "kind") != Some("task") || !is_in(d, "status", &OPEN) || !ilid.starts_with(&tp) {
            continue;
        }
        let t = match live.get(ilid).filter(|t| t.truthy()) {
            Some(t) => Some(t.clone()),
            None => archived(ilid),
        };
        if t.as_ref().is_some_and(|t| sv(t, "status") == Some("done")) {
            closes.push((id_of(it), ver_of(it)?, t.unwrap_or(Json::Null)));
        } else if live.contains(ilid) {
            open_by_il.insert(ilid.to_owned());
        }
    }
    let creates = live
        .values()
        .filter(|t| {
            is_in(t, "status", &OPEN_OR_PARKED) && !open_by_il.contains(sv(t, "id").unwrap_or(""))
        })
        .cloned()
        .collect();
    Ok((creates, closes))
}

/// A same-titled ask closed within this many seconds is the same ask.
pub const TITLE_WINDOW_S: f64 = 24.0 * 3600.0;

/// `recent_close(d, now)`: created, answered, relayed, done or updated within [`TITLE_WINDOW_S`] of `now`.
pub fn recent_close(d: &Json, now: f64) -> bool {
    ["created", "answered_at", "relayed_at", "done_at", "updated"]
        .iter()
        .filter_map(|k| sv(d, k).filter(|v| !v.is_empty()))
        .filter_map(crate::ctxwatch::parse_iso)
        .any(|t| (now - t).abs() <= TITLE_WINDOW_S)
}

/// Why: an open IL question or action gets one dashboard item, unless one exists by link or
/// title, or the owner already answered the same question on a card since pruned.
/// What: `plan_items(il, items, il_project, now, cards)`: `(creates, closes)`; a
/// closed item still counts by its `il`, and a recently closed one by its title;
/// an item whose [`super::prior::find_prior`] card in `cards` has an answer is not created.
/// Test: `test_creates_skip_linked_titled_and_closed`, `test_existing_il_link_is_not_recreated`,
/// `test_answered_prior_card_blocks_the_create`, `test_same_id_is_not_the_same_question`.
///
/// # Errors
/// An item without a usable version.
pub fn plan_items(
    il: &Json,
    items: &[Json],
    archived: &mut Archived<'_>,
    prefix: &str,
    now: f64,
    cards: &[Json],
) -> Result<(Vec<Json>, Vec<Close>), Crash> {
    let (pd, pa) = (format!("{prefix}D"), format!("{prefix}A"));
    let live = Live::new(il.arr("items"), &[pd.clone(), pa.clone()]);
    let mut by_il: HashSet<String> = HashSet::new();
    let mut titles: HashSet<String> = HashSet::new();
    let mut closes = Vec::new();
    let dash_of = |id: &str| {
        live.values()
            .filter(|i| sv(i, "dash") == Some(id) && truthy(i, "dash"))
            .last()
    };
    for it in items {
        let d = data(it);
        let is_task = sv(d, "kind") == Some("task");
        if !is_task && !is_in(d, "status", &OPEN) {
            // a closed item is still the dashboard side of its IL item, or of a recent same-titled ask.
            if !is_in(d, "status", &["cancelled", "wont_do"])
                && let Some(x) = sv(d, "il").filter(|x| live.contains(x))
            {
                by_il.insert(x.to_owned());
            }
            if recent_close(d, now) {
                titles.insert(title_of(d));
            }
        }
        if !is_in(d, "status", &OPEN) {
            continue;
        }
        let ilid = sv(d, "il").filter(|_| truthy(d, "il"));
        let linked = if is_task {
            None
        } else if truthy(d, "il") {
            ilid.and_then(|x| live.get(x))
        } else {
            dash_of(&id_of(it))
        };
        if !is_task {
            titles.insert(title_of(d));
        }
        let Some(linked) = linked else {
            if let Some(x) = ilid.filter(|x| !is_task && (x.starts_with(&pd) || x.starts_with(&pa)))
                && let Some(arch) = archived(x)
                && sv(&arch, "status") == Some("done")
            {
                closes.push((id_of(it), ver_of(it)?, arch));
            }
            continue;
        };
        by_il.insert(sv(linked, "id").unwrap_or("").to_owned());
        if sv(linked, "status") == Some("done") {
            closes.push((id_of(it), ver_of(it)?, linked.clone()));
        }
    }
    let creates = live
        .values()
        .filter(|i| {
            sv(i, "status") == Some("open")
                && !truthy(i, "dash")
                && !by_il.contains(sv(i, "id").unwrap_or(""))
                && !titles.contains(&title_of(i))
                // See 7f06bcbfe9: a question answered on a pruned card is not asked again.
                && !super::prior::answered(i, cards)
        })
        .cloned()
        .collect();
    Ok((creates, closes))
}

/// Why: the owner's answer on the page closes the IL question it mirrors.
/// What: `plan_il_closes(il, items)`: `(IL item, dashboard item)` for an
/// open IL D/A whose `dash` item is done or answered.
/// Test: `test_il_closes_follow_done_or_answered_dash_only`.
pub fn plan_il_closes(il: &Json, items: &[Json], prefix: &str) -> Vec<(Json, Json)> {
    let (pd, pa) = (format!("{prefix}D"), format!("{prefix}A"));
    let mut out = Vec::new();
    for i in il.arr("items") {
        let id = sv(i, "id").unwrap_or("");
        if !(id.starts_with(&pd) || id.starts_with(&pa))
            || sv(i, "status") != Some("open")
            || !truthy(i, "dash")
        {
            continue;
        }
        let want = i.get("dash");
        let found = items.iter().rev().find(|it| py_eq_opt(it.get("id"), want));
        if let Some(it) = found
            && is_in(data(it), "status", &CLOSED_DASH)
        {
            out.push((i.clone(), it.clone()));
        }
    }
    out
}

/// `il_outcome(it)`: `dashboard <id> <status>: <answer>`, at most 400 characters.
pub fn il_outcome(it: &Json) -> String {
    let d = data(it);
    let ans = ["answer", "outcome", "answer_note", "status_note"]
        .iter()
        .find_map(|k| d.get(k).filter(|v| v.truthy()))
        .map_or_else(String::new, Json::py_str);
    let status = d
        .get("status")
        .map_or_else(|| "None".to_owned(), Json::py_str);
    super::cut(
        &format!("dashboard {} {status}: {}", id_of(it), strip(&ans)),
        400,
    )
}

/// The `(item, data, IL task)` of each task item in `statuses` whose IL task,
/// named by `key` ([`ref_of`] or [`own_il`]), is live.
fn task_pairs<'a>(
    live: &Live<'a>,
    items: &'a [Json],
    statuses: &[&str],
    key: fn(&Json) -> Option<&str>,
) -> Vec<(&'a Json, &'a Json, &'a Json)> {
    items
        .iter()
        .filter_map(|it| {
            let d = data(it);
            let t = key(d).and_then(|r| live.get(r))?;
            (sv(d, "kind") == Some("task") && is_in(d, "status", statuses)).then_some((it, d, t))
        })
        .collect()
}

/// Why: an open task item shows its IL task's next reminder.
/// What: `plan_reminders(il, items)`: `(id, version, value or None)` where
/// the item's `reminder` differs from `il_remind.dashboard_field(task)`; an
/// open task item whose own `il` names no live task wants `None`.
/// Test: `ilsync_goldens_replay_against_the_port` (`full-sync`, `task-link-is-not-identity`).
///
/// # Errors
/// A reminder the script cannot read.
pub fn plan_reminders(
    il: &Json,
    items: &[Json],
    prefix: &str,
) -> Result<Vec<(String, i64, Option<Json>)>, Crash> {
    let live = live_tasks(il, prefix);
    let mut out = Vec::new();
    // #12294: own `il` only: an item filed under a parent via `task` gets no copy.
    for it in items {
        let d = data(it);
        if sv(d, "kind") != Some("task") || !is_in(d, "status", &OPEN) {
            continue;
        }
        let want = match own_il(d).and_then(|r| live.get(r)) {
            Some(t) => super::docs::reminder_field(t)?,
            None => None,
        };
        let have = d.get("reminder").filter(|v| v.truthy());
        if !py_eq_opt(have, want.as_ref()) {
            out.push((id_of(it), ver_of(it)?, want));
        }
    }
    Ok(out)
}

/// One progress write: `(id, version, progress, progress_at)`.
pub type ProgressWrite = (String, i64, Json, Json);

/// Why: a newer IL progress reaches the item; a later manual edit is never overwritten.
/// What: `plan_progress(il, items)`: the IL task's pct (and note) when its
/// `progress_at` is newer than the item's. The run uses [`plan_mirror`].
/// Test: `test_il_progress_updates_existing_item_with_note`,
/// `test_older_il_value_does_not_overwrite_newer_manual_edit`.
///
/// # Errors
/// A pct that is not a number.
pub fn plan_progress(il: &Json, items: &[Json], prefix: &str) -> Result<Vec<ProgressWrite>, Crash> {
    let live = live_tasks(il, prefix);
    let mut out = Vec::new();
    // #12294: own `il` only.
    for (it, d, t) in task_pairs(&live, items, &OPEN, own_il) {
        let Some(pct) = t.opt("pct") else { continue };
        let (want, have) = (
            iso_epoch(t.get("progress_at")),
            iso_epoch(d.get("progress_at")),
        );
        let Some(want) = want else { continue };
        if have.is_some_and(|h| h >= want) {
            continue;
        }
        let mut prog = match d.get("progress") {
            Some(p @ Json::Obj(_)) => p.clone(),
            _ => Json::Obj(Vec::new()),
        };
        prog.set("pct", Json::Int(py_int(pct)?));
        if let Some(note) = t.get("progress_note").filter(|v| v.truthy()) {
            prog.set("note", note.clone());
        }
        let at = t.get("progress_at").cloned().unwrap_or(Json::Null);
        out.push((id_of(it), ver_of(it)?, prog, at));
    }
    Ok(out)
}

/// A `parked.by` written by the Architect or this sync, not by the owner.
pub const SYNC_PARKERS: [&str; 2] = ["architect", "il-sync"];

/// `page_parked(d)`: the page's isParked rule (status open plus a parked
/// object with `until`, or choice indefinite, clarify or stale).
pub fn page_parked(d: &Json) -> bool {
    let Some(pk) = d.get("parked").filter(|v| v.truthy()) else {
        return false;
    };
    sv(d, "status") == Some("open")
        && (!matches!(pk, Json::Obj(_))
            || truthy(pk, "until")
            || is_in(pk, "choice", &["clarify", "stale", "indefinite"]))
}

/// `park_body(note, now)`: status stays open, `parked` carries the park.
pub fn park_body(note: &str, now: &str) -> Json {
    obj([
        ("status", "open".into()),
        (
            "parked",
            obj([
                ("until", Json::Null),
                ("choice", "indefinite".into()),
                ("reason", note.into()),
                ("at", now.into()),
                ("by", "architect".into()),
            ]),
        ),
        ("parked_until", Json::Null),
    ])
}

/// What [`plan_parking`] planned.
#[derive(Debug, Default, PartialEq)]
pub struct Parking {
    /// `(id, version, reason)`: park the item (its IL task is parked).
    pub parks: Vec<(String, i64, String)>,
    /// `(id, version)`: unpark the item (its IL task is open again).
    pub reopens: Vec<(String, i64)>,
    /// `(id, title)`: open T items with no known IL task (reported only).
    pub unlinked: Vec<(String, String)>,
    /// `(IL id, item id)`: the owner parked the item, so the IL task parks.
    pub il_parks: Vec<(String, String)>,
}

/// Why: the park state follows the IL, except an owner park on the page, which the IL follows.
/// What: `plan_parking(il, items, closes)`; see [`Parking`].
/// Test: `test_plan_parking`.
///
/// # Errors
/// An item without a usable version.
pub fn plan_parking(
    il: &Json,
    items: &[Json],
    closes: &[Close],
    prefix: &str,
) -> Result<Parking, Crash> {
    let live = live_tasks(il, prefix);
    let closing: HashSet<&str> = closes.iter().map(|c| c.0.as_str()).collect();
    let mut out = Parking::default();
    for it in items {
        let d = data(it);
        if sv(d, "kind") != Some("task") || !is_in(d, "status", &OPEN_OR_PARKED) {
            continue;
        }
        let Some(t) = ref_of(d).and_then(|r| live.get(r)) else {
            if !closing.contains(id_of(it).as_str()) && is_in(d, "status", &OPEN) {
                let title = d
                    .get("title")
                    .filter(|v| v.truthy())
                    .map_or_else(String::new, Json::py_str);
                out.unlinked.push((id_of(it), title));
            }
            continue;
        };
        let parked = page_parked(d);
        if sv(t, "status") == Some("parked") && !parked {
            let why = if truthy(t, "overflow") {
                "overflow"
            } else {
                ""
            };
            out.parks.push((id_of(it), ver_of(it)?, why.to_owned()));
        } else if is_in(t, "status", &OPEN) && sv(d, "status") == Some("parked") {
            out.reopens.push((id_of(it), ver_of(it)?));
        } else if is_in(t, "status", &OPEN) && parked {
            let pk = d.get("parked").unwrap_or(&Json::Null);
            if matches!(pk, Json::Obj(_)) && is_in(pk, "by", &SYNC_PARKERS) {
                out.reopens.push((id_of(it), ver_of(it)?));
            } else {
                out.il_parks
                    .push((sv(t, "id").unwrap_or("").to_owned(), id_of(it)));
            }
        }
    }
    Ok(out)
}

/// `datg._valid_priority(v)`: an int 1-5, never a bool.
pub fn valid_priority(v: Option<&Json>) -> bool {
    matches!(v, Some(Json::Int(n)) if (1..=5).contains(n))
}

/// `(backs, mirrors)`: `(id, version, IL id, n)` and `(id, version, n)`.
pub type Priorities = (Vec<(String, i64, String, Json)>, Vec<(String, i64, i64)>);

/// Why: the owner's priority on the page wins; otherwise the item shows the IL's.
/// What: `plan_priority(il, items)`: a back-write for an owner-set
/// priority the IL task does not hold, else a mirror where the item differs
/// from `datg.task_priority`.
/// Test: `ilsync_goldens_replay_against_the_port` (`full-sync`).
///
/// # Errors
/// An item without a usable version.
pub fn plan_priority(il: &Json, items: &[Json], prefix: &str) -> Result<Priorities, Crash> {
    let live = live_tasks(il, prefix);
    let (mut backs, mut mirrors) = (Vec::new(), Vec::new());
    for (it, d, t) in task_pairs(&live, items, &OPEN_OR_PARKED, ref_of) {
        let have = d.get("priority");
        if sv(d, "priority_by") == Some("owner") && valid_priority(have) {
            if !py_eq_opt(t.get("priority"), have) {
                let n = have.cloned().unwrap_or(Json::Null);
                backs.push((
                    id_of(it),
                    ver_of(it)?,
                    sv(t, "id").unwrap_or("").to_owned(),
                    n,
                ));
            }
            continue;
        }
        let want = crate::il::wip::task_priority(il, t);
        if !py_eq_opt(have, Some(&Json::Int(want))) {
            mirrors.push((id_of(it), ver_of(it)?, want));
        }
    }
    Ok((backs, mirrors))
}

/// One overwritten hand edit: `(field, item value, IL value)`.
pub type Over = (String, Json, Json);
/// One mirror write: `(id, version, body, overwritten)`.
pub type Mirror = (String, i64, Json, Vec<Over>);

/// `have not in (None, "", 0)`: a value worth reporting as a hand edit.
fn edited(have: Option<&Json>) -> bool {
    !matches!(have, None | Some(Json::Null))
        && !have.is_some_and(|h| py_eq(h, &Json::Str(String::new())) || py_eq(h, &Json::Int(0)))
}

/// Why: the IL is the only writer of an item's pct, progress note, remaining and token numbers.
/// What: `plan_mirror(il, items)`: per open task item that differs, the
/// body that makes it match; a differing non-empty item value is listed as
/// overwritten. An item that already matches yields nothing.
/// Test: `test_mirror_copies_pct_note_remaining_tokens_and_is_idempotent`,
/// `test_hand_edit_is_overwritten_even_when_newer`, `test_closed_or_unlinked_items_are_left_alone`.
///
/// # Errors
/// A pct or token number that is not a number, or an item without a usable version.
pub fn plan_mirror(il: &Json, items: &[Json], prefix: &str) -> Result<Vec<Mirror>, Crash> {
    plan_mirror_with_pm(il, items, prefix, false)
}

/// Why: a PM-event figure on the item is newer than, or above, the IL
/// estimate; the estimate must not replace it (freeze 2b2096bf06).
/// What: [`plan_mirror`] where, unless `override_pm` (`--override-pm`), an
/// item whose progress [`pm_held`] keeps its pct, basis, `estimated_at` and
/// `progress_at`; remaining and token numbers still mirror.
/// Test: `ilsync_goldens_replay_against_the_port` (`pm-figure-holds`).
///
/// # Errors
/// As [`plan_mirror`], and `int(pct)` raising inside [`pm_held`].
pub fn plan_mirror_with_pm(
    il: &Json,
    items: &[Json],
    prefix: &str,
    override_pm: bool,
) -> Result<Vec<Mirror>, Crash> {
    let live = live_tasks(il, prefix);
    let mut out = Vec::new();
    // #12294: own `il` only; a parent `task` link is never identity.
    for (it, d, t) in task_pairs(&live, items, &OPEN, own_il) {
        let orig = match d.get("progress") {
            Some(p @ Json::Obj(_)) => p.clone(),
            _ => Json::Obj(Vec::new()),
        };
        let mut prog = orig.clone();
        // #12294: a PM event newer than (or above) this IL estimate holds, unless --override-pm.
        let since = iso_epoch(t.get("progress_at"));
        let hold = !override_pm && pm_held(&orig, since, t.get("pct"))?;
        let mut body = Json::Obj(Vec::new());
        let mut over: Vec<Over> = Vec::new();
        let want = |field: &str, val: Json, into: &mut Json, over: &mut Vec<Over>| {
            let have = into.get(field).cloned();
            if !py_eq_opt(have.as_ref(), Some(&val)) {
                into.set(field, val.clone());
                if edited(have.as_ref()) && val != Json::Null {
                    over.push((field.to_owned(), have.unwrap_or(Json::Null), val));
                }
            }
        };
        if let Some(pct) = t.opt("pct").filter(|_| !hold) {
            want("pct", Json::Int(py_int(pct)?), &mut prog, &mut over);
        }
        if let Some(note) = t.opt("progress_note").filter(|_| !hold) {
            want("basis", note.clone(), &mut prog, &mut over);
        }
        let at = t.get("progress_at").filter(|v| v.truthy());
        if let Some(at) = at
            && !hold
            && !py_eq_opt(prog.get("estimated_at"), Some(at))
        {
            prog.set("estimated_at", at.clone());
        }
        if !py_eq(&prog, &orig) {
            body.set("progress", prog);
            if let Some(at) = at
                && !hold
                && iso_epoch(d.get("progress_at")) != iso_epoch(Some(at))
            {
                body.set("progress_at", at.clone());
            }
        }
        if let Some(rem) = t.opt("remaining")
            && !py_eq_opt(d.get("remaining"), Some(rem))
        {
            let have = d.get("remaining");
            if !matches!(have, None | Some(Json::Null)) && have != Some(&Json::Str(String::new())) {
                over.push((
                    "remaining".into(),
                    have.cloned().unwrap_or(Json::Null),
                    rem.clone(),
                ));
            }
            body.set("remaining", rem.clone());
        }
        let mut tok = Json::Obj(Vec::new());
        for k in ["est_in", "est_out", "act_in", "act_out"] {
            if let Some(v) = t.opt(k) {
                tok.set(k, Json::Int(py_int(v)?));
            }
        }
        if !tok.entries().is_empty() {
            let models = t
                .get("act_models")
                .filter(|v| v.truthy())
                .cloned()
                .unwrap_or_else(|| "".into());
            tok.set("models", models);
            tok.set(
                "label",
                strip(&crate::il::digest::token_label(t)).to_owned(),
            );
            if !py_eq_opt(d.get("tokens"), Some(&tok)) {
                let have = d.get("tokens");
                if !matches!(have, None | Some(Json::Null))
                    && !have.is_some_and(|h| py_eq(h, &Json::Obj(Vec::new())))
                {
                    over.push((
                        "tokens".into(),
                        have.cloned().unwrap_or(Json::Null),
                        tok.clone(),
                    ));
                }
                body.set("tokens", tok);
            }
        }
        if !body.entries().is_empty() {
            out.push((id_of(it), ver_of(it)?, body, over));
        }
    }
    Ok(out)
}
