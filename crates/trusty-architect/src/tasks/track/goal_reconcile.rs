//! `goal_reconcile.py`: the daily goal reconciliation.
//!
//! Why: a goal document was touched only on create or re-rank, so its stale
//! chip showed record age, not whether work moved; the Architect reads one
//! line per active goal each day.
//! What: [`reconcile`] (one record per active goal, rank order), [`il_tasks`]
//! (open IL tasks mapped to a dashboard goal), [`improvement_status`] (the
//! curator consolidation and filing freshness), [`plan_notes`] (the
//! `--apply --note-file` updates) and the two writers [`sync_due_marker`]
//! and [`record_notes`], which write only under a [`ShadowRoot`] until the
//! poller flip (#12293): the marker goes to `<shadow>/consolidation-due.json`
//! and each goal update is a line in `<shadow>/dashboard-writes.jsonl`,
//! applied to no store. Live tmux sessions are an input.
//! Departure: a `ledger.jsonl` that cannot be read (other than absent) is an
//! error, as in the script; a non-UTF-8 byte there is one too.
//! Test: `goal_reconcile_matches_python`, `improvement_status_matches_python`,
//! `goal_notes_write_only_the_shadow_log`, `improvement_status_fails_on_an_unreadable_ledger`.
// #12293: W3d2 tasks part 2.

use std::collections::BTreeSet;
use std::path::Path;

use super::drive_io::{append_lines, ascii};
use super::shadow::ShadowRoot;
use crate::il::json::{Json, obj};
use crate::pystr::{is_digit, strip};
use crate::pystrptime::strptime;

/// `OPEN_ST`: IL task statuses [`il_tasks`] keeps.
pub const OPEN_ST: [&str; 5] = ["open", "running", "interactive", "hold", "parked"];
const DAY: f64 = 86400.0;

/// `_ts(v)`: `str(v)[:19]` as `%Y-%m-%dT%H:%M:%S`, else `[:16]` as `%H:%M`.
pub fn ts(v: Option<&Json>) -> Option<f64> {
    let s = v.map_or_else(|| "None".to_owned(), Json::py_str);
    let head = |n: usize| s.chars().take(n).collect::<String>();
    strptime(&head(19), "%Y-%m-%dT%H:%M:%S")
        .or_else(|| strptime(&head(16), "%Y-%m-%dT%H:%M"))
        .map(|(us, _)| us as f64 / 1e6)
}

/// `_iso(t)`.
pub fn iso(t: Option<f64>) -> Json {
    t.and_then(|t| chrono::DateTime::from_timestamp(t.floor() as i64, 0))
        .map_or(Json::Null, |d| {
            Json::Str(d.format("%Y-%m-%dT%H:%M:%SZ").to_string())
        })
}

/// `_rank(v)`: `int(v)`, or 10**6 when it does not convert.
pub fn rank(v: Option<&Json>) -> i64 {
    const NONE: i64 = 1_000_000;
    match v {
        Some(Json::Int(n)) => *n,
        Some(Json::Bool(b)) => i64::from(*b),
        Some(Json::Float(f)) if f.is_finite() => f.trunc() as i64,
        Some(Json::Str(s)) => int_text(s).unwrap_or(NONE),
        _ => NONE,
    }
}

/// `int(s)` for a decimal string: whitespace, a sign, digits with single `_`.
fn int_text(s: &str) -> Option<i64> {
    let t = strip(s);
    let (neg, body) = match t.chars().next() {
        Some('-') => (true, &t[1..]),
        Some('+') => (false, &t[1..]),
        _ => (false, t),
    };
    let cs: Vec<char> = body.chars().collect();
    if cs.is_empty() || cs[0] == '_' || cs[cs.len() - 1] == '_' {
        return None;
    }
    let mut n: i64 = 0;
    let mut prev_us = false;
    for c in cs {
        if c == '_' {
            if prev_us {
                return None;
            }
            prev_us = true;
            continue;
        }
        prev_us = false;
        let d = crate::pystr::digit_value(c)?;
        n = n.checked_mul(10)?.checked_add(i64::from(d))?;
    }
    Some(if neg { -n } else { n })
}

/// A dashboard document: its id and data.
#[derive(Debug, Clone, PartialEq)]
pub struct Doc {
    /// The id (`G01`, `T93`).
    pub id: String,
    /// The data object.
    pub data: Json,
}

/// Why: an IL task counts toward the dashboard goal it maps to.
/// What: `il_tasks` over a loaded ledger state: `(goal, task)` for each task
/// in [`OPEN_ST`]; the goal is the task's `maps`, else its IL goal's `maps`.
/// Test: `goal_reconcile_matches_python`.
///
/// # Errors
/// A `maps` that is not a string (the script caught the error and read no
/// IL; the caller prints that and uses `[]`).
pub fn il_tasks(state: &Json) -> Result<Vec<(String, Json)>, String> {
    let mut out = Vec::new();
    for t in state.arr("tasks") {
        if !OPEN_ST.contains(&t.s("status")) {
            continue;
        }
        let goal_id = t
            .get("goal")
            .map_or_else(String::new, Json::py_str)
            .split(',')
            .next()
            .unwrap_or_default()
            .to_owned();
        let maps = match t.get("maps").filter(|m| m.truthy()) {
            Some(m) => Some(m.clone()),
            None => state
                .arr("goals")
                .iter()
                .find(|g| g.get("id").map(Json::py_str).as_deref() == Some(goal_id.as_str()))
                .map(|g| g.get("maps").cloned().unwrap_or(Json::Null)),
        };
        let g = match maps.filter(Json::truthy) {
            None => String::new(),
            Some(Json::Str(s)) => strip(&s).to_owned(),
            Some(other) => {
                return Err(format!(
                    "'{}' object has no attribute 'strip'",
                    kind(&other)
                ));
            }
        };
        out.push((g, t.clone()));
    }
    Ok(out)
}

fn kind(v: &Json) -> &'static str {
    match v {
        Json::Null => "NoneType",
        Json::Bool(_) => "bool",
        Json::Int(_) => "int",
        Json::Float(_) => "float",
        Json::Str(_) => "str",
        Json::Arr(_) => "list",
        Json::Obj(_) => "dict",
    }
}

fn newest(v: &[Option<f64>]) -> Option<f64> {
    v.iter().flatten().copied().reduce(f64::max)
}

/// Why: one reconciliation line per active goal, from inputs only.
/// What: `reconcile(goals, items, il, live, now)`; see the script docstring
/// for every field and flag.
/// Test: `goal_reconcile_matches_python`.
pub fn reconcile(
    goals: &[Doc],
    items: &[Doc],
    il: &[(String, Json)],
    live: &BTreeSet<String>,
    now: f64,
) -> Vec<Json> {
    let mut sorted: Vec<&Doc> = goals.iter().collect();
    sorted
        .sort_by(|a, b| (rank(a.data.get("rank")), &a.id).cmp(&(rank(b.data.get("rank")), &b.id)));
    let mut out = Vec::new();
    for g in sorted {
        let (gd, gid) = (&g.data, g.id.as_str());
        if gd.get("lifecycle").and_then(Json::as_str) != Some("active") {
            continue;
        }
        let (mut opn, mut done, mut last) = (0_i64, 0_i64, None::<f64>);
        let mine: Vec<&Json> = items
            .iter()
            .map(|d| &d.data)
            .filter(|d| d.get("goal").and_then(Json::as_str) == Some(gid) && d.s("kind") == "task")
            .collect();
        for it in &mine {
            let st = it.get("status").and_then(Json::as_str);
            let nw = newest(&[ts(it.get("progress_at")), ts(it.get("updated"))]);
            if matches!(st, Some("open" | "running" | "interactive" | "hold")) {
                opn += 1;
            } else if st == Some("done") && nw.is_some_and(|n| now - n <= DAY) {
                done += 1;
            }
            if let Some(n) = nw
                && last.is_none_or(|l| n > l)
            {
                last = Some(n);
            }
        }
        for (mg, t) in il {
            if mg == gid {
                if t.get("status").and_then(Json::as_str) == Some("open") {
                    opn += 1;
                }
                if let Some(p) = ts(t.get("progress_at"))
                    && last.is_none_or(|l| p > l)
                {
                    last = Some(p);
                }
            }
        }
        let want: Vec<Json> = gd
            .get("sessions")
            .filter(|s| s.truthy())
            .and_then(Json::as_arr)
            .map(<[Json]>::to_vec)
            .unwrap_or_default();
        let is_live = |s: &Json| s.as_str().is_some_and(|s| live.contains(s));
        let live_s: Vec<Json> = want.iter().filter(|s| is_live(s)).cloned().collect();
        let idle: Vec<Json> = if opn == 0 {
            live_s
                .iter()
                .filter(|s| {
                    let name = s.py_str();
                    !mine.iter().any(|it| {
                        matches!(it.s("status"), "open" | "running")
                            && it
                                .get("session")
                                .map_or_else(String::new, Json::py_str)
                                .contains(&name)
                    })
                })
                .cloned()
                .collect()
        } else {
            Vec::new()
        };
        let mut flags: Vec<Json> = Vec::new();
        if opn == 0 && live_s.is_empty() {
            flags.push("no_work".into());
        }
        if last.is_none_or(|l| now - l > 3.0 * DAY) {
            flags.push("no_progress_72h".into());
        }
        let finish = gd
            .get("finish_line")
            .filter(|f| f.truthy())
            .map_or_else(String::new, Json::py_str);
        if gd.get("kind").and_then(Json::as_str) == Some("directed") && strip(&finish).is_empty() {
            flags.push("finish_line_missing".into());
        }
        if want.iter().any(|s| !is_live(s)) {
            flags.push("session_not_live".into());
        }
        out.push(obj([
            ("goal", gid.into()),
            ("rank", gd.get("rank").cloned().unwrap_or(Json::Null)),
            ("kind", gd.get("kind").cloned().unwrap_or(Json::Null)),
            ("open", Json::Int(opn)),
            ("done_24h", Json::Int(done)),
            ("last_progress_at", iso(last)),
            ("live_sessions", Json::Arr(live_s)),
            ("idle_sessions", Json::Arr(idle)),
            ("flags", Json::Arr(flags)),
        ]));
    }
    out
}

/// `json.dumps(r, separators=(",", ":"))` of one output line.
pub fn line(r: &Json) -> String {
    ascii(&r.dump())
}

/// `YYYY-MM-DD` of a `<date>-curator.md` name (`re.match` with `\d`).
fn run_date(name: &str) -> Option<&str> {
    let cs: Vec<char> = name.chars().collect();
    let shape = [4usize, 2, 2];
    let mut i = 0;
    for (n, len) in shape.iter().enumerate() {
        if n > 0 {
            if cs.get(i) != Some(&'-') {
                return None;
            }
            i += 1;
        }
        if !(0..*len).all(|k| cs.get(i + k).copied().is_some_and(is_digit)) {
            return None;
        }
        i += len;
    }
    let rest: String = cs[i..].iter().collect();
    (rest == "-curator.md").then(|| {
        let end = name.char_indices().nth(i).map_or(name.len(), |(b, _)| b);
        &name[..end]
    })
}

/// Why: the curator consolidation and the filing must stay fresh; the
/// script reads files only, never the network.
/// What: `improvement_status(imp_dir, now)`: the newest `runs/<date>-curator.md`,
/// the newest `filed` ledger event, the entries newer than a day past the
/// last run, and the two flags.
/// Test: `improvement_status_matches_python`, `improvement_status_fails_on_an_unreadable_ledger`.
///
/// # Errors
/// A ledger that exists but cannot be read or decoded (the script raised).
pub fn improvement_status(imp_dir: &Path, now: f64) -> Result<Json, String> {
    let mut last_run: Option<f64> = None;
    if let Ok(rd) = std::fs::read_dir(imp_dir.join("runs")) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue; // glob's `*` skips hidden names
            }
            if let Some(d) = run_date(&name) {
                let t = ts(Some(&Json::Str(format!("{d}T00:00:00"))));
                last_run = match (last_run, t) {
                    (Some(a), Some(b)) => Some(a.max(b)),
                    (a, b) => a.or(b),
                };
            }
        }
    }
    let (mut last_filed, mut new) = (None::<f64>, 0_i64);
    let path = imp_dir.join("ledger.jsonl");
    match std::fs::read(&path) {
        Ok(bytes) => {
            let text = String::from_utf8(bytes)
                .map_err(|e| format!("UnicodeDecodeError: {}: {e}", path.display()))?;
            for raw in text.split_inclusive('\n') {
                let Ok(e) = Json::parse(raw.trim_end_matches(['\n', '\r'])) else {
                    continue;
                };
                let t = if matches!(e, Json::Obj(_)) {
                    ts(e.get("ts"))
                } else {
                    None
                };
                let Some(t) = t else { continue };
                if e.get("event").and_then(Json::as_str) == Some("filed") {
                    last_filed = Some(last_filed.map_or(t, |l: f64| l.max(t)));
                } else if last_run.is_none_or(|r| t >= r + DAY) {
                    new += 1;
                }
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("{}: {e}", path.display())),
    }
    let mut flags: Vec<Json> = Vec::new();
    if last_run.is_none_or(|r| now - r > DAY) {
        flags.push("curator_consolidation_stale".into());
    }
    if last_filed.is_none_or(|f| now - f > 7.0 * DAY) {
        flags.push("no_filing_7d".into());
    }
    Ok(obj([
        ("last_consolidation", iso(last_run)),
        ("last_filed", iso(last_filed)),
        ("new_since", Json::Int(new)),
        ("flags", Json::Arr(flags)),
    ]))
}

/// Why: the Architect dispatches the curator when the marker exists.
/// What: `sync_due_marker`: writes `consolidation-due.json` (trial store)
/// when the consolidation is stale with new entries, else removes it.
/// Test: `improvement_status_matches_python`.
///
/// # Errors
/// The write or removal failure.
pub fn sync_due_marker(shadow: &ShadowRoot, st: &Json, now: f64) -> Result<bool, String> {
    let path = shadow.consolidation_due();
    let stale = st
        .arr("flags")
        .iter()
        .any(|f| f.as_str() == Some("curator_consolidation_stale"));
    let err = |e: std::io::Error| format!("{}: {e}", path.display());
    if stale && st.i("new_since").unwrap_or(0) > 0 {
        let marker = obj([
            ("due_at", iso(Some(now))),
            (
                "last_consolidation",
                st.get("last_consolidation").cloned().unwrap_or(Json::Null),
            ),
            (
                "new_since",
                st.get("new_since").cloned().unwrap_or(Json::Null),
            ),
        ]);
        std::fs::create_dir_all(shadow.dir()).map_err(err)?;
        std::fs::write(&path, format!("{}\n", ascii(&marker.dump_spaced()))).map_err(err)?;
        return Ok(true);
    }
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(false),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(err(e)),
    }
}

/// Why: `--apply --note-file` writes three fields per named goal, nothing else.
/// What: `apply_notes` up to the write: `[(goal id, data)]` with
/// `reconciled_at`, `reconcile_note` and `reconcile_flags`; a note is a
/// string or `{"note", "flags"}`.
/// Test: `goal_notes_write_only_the_shadow_log`.
///
/// # Errors
/// `goal_reconcile: <id> is not an active goal`, or a note of another type.
pub fn plan_notes(notes: &Json, recs: &[Json], now: f64) -> Result<Vec<(String, Json)>, String> {
    let mut out = Vec::new();
    for (gid, n) in notes.entries() {
        let Some(rec) = recs.iter().find(|r| r.s("goal") == gid) else {
            return Err(format!("goal_reconcile: {gid} is not an active goal"));
        };
        let own = rec.get("flags").cloned().unwrap_or(Json::Arr(Vec::new()));
        let (note, flags) = match n {
            Json::Str(_) => (n.clone(), own),
            Json::Obj(_) => (
                n.get("note").cloned().unwrap_or_else(|| "".into()),
                n.get("flags").cloned().unwrap_or(own),
            ),
            other => {
                return Err(format!(
                    "AttributeError: '{}' object has no attribute 'get'",
                    kind(other)
                ));
            }
        };
        let flags = match flags {
            Json::Arr(a) => Json::Arr(a),
            Json::Str(s) => Json::Arr(s.chars().map(|c| Json::Str(c.to_string())).collect()),
            Json::Obj(m) => Json::Arr(m.into_iter().map(|(k, _)| Json::Str(k)).collect()),
            other => {
                return Err(format!(
                    "TypeError: '{}' object is not iterable",
                    kind(&other)
                ));
            }
        };
        out.push((
            gid.clone(),
            obj([
                ("reconciled_at", iso(Some(now))),
                ("reconcile_note", note),
                ("reconcile_flags", flags),
            ]),
        ));
    }
    Ok(out)
}

/// Why: the goal updates are logged, applied to no store, until the flip.
/// What: one `{"coll": "goals", "id", "data"}` line per planned update in
/// `<shadow>/dashboard-writes.jsonl`; returns the ids written.
/// Test: `goal_notes_write_only_the_shadow_log`.
///
/// # Errors
/// The append failure.
pub fn record_notes(shadow: &ShadowRoot, plan: &[(String, Json)]) -> Result<Vec<String>, String> {
    let lines: Vec<String> = plan
        .iter()
        .map(|(gid, data)| {
            ascii(
                &obj([
                    ("coll", "goals".into()),
                    ("id", gid.as_str().into()),
                    ("data", data.clone()),
                ])
                .dump(),
            )
        })
        .collect();
    append_lines(&shadow.dashboard_writes(), &lines)?;
    Ok(plan.iter().map(|(g, _)| g.clone()).collect())
}
