//! `task_steer.py`: steering entries on a task's dashboard item.
//!
//! Why: the card's Steering log must show every change of direction without
//! anyone typing it: relays, IL applies and owner answers append to it.
//! What: [`find_task`], [`entry`], [`plan_append`] (skip a repeat of the
//! newest entry), [`plan_answers`] and [`plan_sweep`] (each new answer on a
//! D/A item that names a task becomes a steering entry, and the answered
//! item is stamped `steer_logged_at` once). The planned updates are
//! [`Write`]s; [`record_writes`] appends them to
//! `<shadow>/dashboard-writes.jsonl` only (#12293): no store is updated
//! until the poller flip. The owner's label in "<label> answered" is an input.
//! Departure: the script re-listed the store after each write; the sweep
//! here applies each planned write to its in-memory item list instead, so a
//! later plan sees it the same way.
//! Test: `steer_matches_python`, `steer_writes_only_the_shadow_log`.
// #12293: W3d2 tasks part 2.

use super::drive_io::{append_dash_lines, ascii};
use super::shadow::ShadowRoot;
use crate::il::json::{Json, obj};

/// Dashboard task statuses that take a steering entry.
pub const OPEN: [&str; 5] = ["open", "running", "parked", "answered", "brief_pending"];
/// The longest steering text kept (#12471: the script's 1300).
pub const TEXT_MAX: usize = 1300;
const ANSWER_KINDS: [&str; 4] = ["decision", "question", "action", "blocker"];

/// One dashboard item as `dashboard-db.py list items` prints it.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    /// `T93`.
    pub id: String,
    /// The stored version (`--if-version`).
    pub version: i64,
    /// The data object.
    pub data: Json,
}

/// One planned `dashboard-db.py update items <id> --json <patch> --if-version <v>`.
#[derive(Debug, Clone, PartialEq)]
pub struct Write {
    /// The item.
    pub id: String,
    /// The version the patch is pinned to.
    pub if_version: i64,
    /// The fields written.
    pub patch: Json,
}

fn s_of(v: Option<&Json>) -> Option<&str> {
    v.and_then(Json::as_str)
}

/// `find_task(items, ref)`: the open dashboard task whose id, `il` or `task` is `ref`.
pub fn find_task<'a>(items: &'a [Item], r: &str) -> Option<&'a Item> {
    items.iter().find(|it| {
        let d = &it.data;
        d.s("kind") == "task"
            && s_of(d.get("status")).is_some_and(|s| OPEN.contains(&s))
            && (it.id == r || s_of(d.get("il")) == Some(r) || s_of(d.get("task")) == Some(r))
    })
}

/// `entry(text, by)` at `now` (`%Y-%m-%dT%H:%M:%SZ`): whitespace collapsed, [`TEXT_MAX`] characters.
pub fn entry(text: &str, by: &str, now: &str) -> Json {
    let flat: String = text
        .split(crate::pystr::is_space)
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(TEXT_MAX)
        .collect();
    obj([
        ("text", flat.into()),
        ("at", now.into()),
        ("by", by.into()),
        ("relayed_at", now.into()),
        ("auto", Json::Bool(true)),
    ])
}

/// Why: a steering hook must never log the same direction twice in a row.
/// What: `plan_append`: `None` with no open task for `r`, a blank text, or
/// a newest entry (by `at`) saying the same; else the item's
/// `steer_requests` plus the entry, and `updated`.
/// Test: `steer_matches_python`.
pub fn plan_append(items: &[Item], r: &str, text: &str, by: &str, now: &str) -> Option<Write> {
    let it = find_task(items, r)?;
    if crate::pystr::strip(text).is_empty() {
        return None;
    }
    let cur: Vec<Json> = it
        .data
        .get("steer_requests")
        .filter(|v| v.truthy())
        .and_then(Json::as_arr)
        .unwrap_or_default()
        .iter()
        .filter(|x| matches!(x, Json::Obj(_)))
        .cloned()
        .collect();
    let e = entry(text, by, now);
    let at = |x: &Json| {
        x.get("at")
            .filter(|v| v.truthy())
            .map_or_else(String::new, Json::py_str)
    };
    let mut by_at: Vec<&Json> = cur.iter().collect();
    by_at.sort_by_key(|x| at(x));
    if let Some(newest) = by_at.last()
        && newest.get("text") == e.get("text")
    {
        return None;
    }
    let mut all = cur.clone();
    all.push(e);
    Some(Write {
        id: it.id.clone(),
        if_version: it.version,
        patch: obj([("steer_requests", Json::Arr(all)), ("updated", now.into())]),
    })
}

/// One answered item to log: `(id, version, task ref, text)`.
pub type Answer = (String, i64, String, String);

/// `plan_answers(items)`: answered D/A items that name a task and were not
/// yet logged, as "`<owner>` answered `<id>`: `<answer>`".
pub fn plan_answers(items: &[Item], owner: &str) -> Vec<Answer> {
    let mut out = Vec::new();
    for it in items {
        let d = &it.data;
        let task = d.get("task").filter(|t| t.truthy());
        let logged = d.get("steer_logged_at").is_some_and(Json::truthy);
        if !s_of(d.get("kind")).is_some_and(|k| ANSWER_KINDS.contains(&k)) || logged {
            continue;
        }
        let Some(task) = task else { continue };
        let raw = d
            .get("answer")
            .filter(|a| a.truthy())
            .map_or_else(String::new, Json::py_str);
        let ans = crate::pystr::strip(&raw);
        if ans.is_empty() && !d.get("answered_at").is_some_and(Json::truthy) {
            continue;
        }
        let shown = if ans.is_empty() { "(no text)" } else { ans };
        out.push((
            it.id.clone(),
            it.version,
            task.py_str(),
            format!("{owner} answered {}: {shown}", it.id),
        ));
    }
    out
}

/// What a sweep planned.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Sweep {
    /// The updates, in order.
    pub writes: Vec<Write>,
    /// What a dry run prints.
    pub printed: Vec<String>,
    /// Answers logged (or that would be).
    pub logged: usize,
}

fn apply(items: &mut [Item], w: &Write) {
    if let Some(it) = items.iter_mut().find(|i| i.id == w.id) {
        for (k, v) in w.patch.entries() {
            it.data.set(k, v.clone());
        }
        it.version += 1;
    }
}

/// Why: each owner answer that names a task lands on that task's log once.
/// What: `sweep_answers(items)` with the store replaced by `items`: per
/// answer whose task is open, the steering append (by `owner`) and, when it
/// was planned, the `steer_logged_at` stamp pinned to the answered item's
/// listed version. Dry: one "would log" line each, nothing planned.
/// Test: `steer_matches_python`.
pub fn plan_sweep(items: &[Item], owner: &str, now: &str, dry_run: bool) -> Sweep {
    let mut store = items.to_vec();
    let mut out = Sweep::default();
    for (iid, ver, r, text) in plan_answers(items, owner) {
        if find_task(items, &r).is_none() {
            continue;
        }
        if dry_run {
            let head: String = text.chars().take(80).collect();
            out.printed
                .push(format!("would log steering on {r}: {head}"));
            out.logged += 1;
            continue;
        }
        if let Some(w) = plan_append(&store, &r, &text, owner, now) {
            apply(&mut store, &w);
            out.writes.push(w);
            let stamp = Write {
                id: iid,
                if_version: ver,
                patch: obj([("steer_logged_at", now.into())]),
            };
            apply(&mut store, &stamp);
            out.writes.push(stamp);
            out.logged += 1;
        }
    }
    out
}

/// `{"coll": "items", "id", "if_version", "data"}`, compact, ASCII.
pub fn write_line(w: &Write) -> String {
    ascii(
        &obj([
            ("coll", "items".into()),
            ("id", w.id.as_str().into()),
            ("if_version", Json::Int(w.if_version)),
            ("data", w.patch.clone()),
        ])
        .dump(),
    )
}

/// Appends the planned writes to `<shadow>/dashboard-writes.jsonl`.
///
/// # Errors
/// The append failure.
pub fn record_writes(shadow: &ShadowRoot, writes: &[Write]) -> Result<(), String> {
    let lines: Vec<String> = writes.iter().map(write_line).collect();
    append_dash_lines(shadow, &lines)
}
