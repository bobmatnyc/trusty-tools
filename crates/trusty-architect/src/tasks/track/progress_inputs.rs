//! The readers of `task_progress.run` (freeze 2b2096bf06): ticks, PM
//! figures, the change cursor and the `{"cursor", "last_run"}` state.
//!
//! Why: the points rule ([`super::points`]) needs a task's done steps and the
//! PM's own figures, and a full run must stop at once when nothing changed.
//! What: [`load_ticks`], [`pm_figures`], [`cursor_of`], [`load_state`],
//! [`save_state`] and the script's `_iso_epoch` / `_iso` ([`iso_epoch`],
//! [`iso`]). Directory listings are read in name order (the script takes
//! `os.listdir` order). All read only but [`save_state`], which writes the
//! trial store.
//! Test: `progress_run_goldens_replay_against_the_port` (tests/tasks_track_progress_run.rs).
// #12294: C1, the run path of the points rule.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::drive_io::dumps;
use super::iso::strptime_utc;
use super::points::Ticks;
use super::progress_run::ProgressRunError;
use super::shadow::ShadowRoot;
use super::track_events::try_max_eid;
use crate::il::Json;
use crate::poller::pyfmt::py_float_repr;
use crate::pystr::{is_digit, parse_digits};
use crate::sha1::sha1_hex;

/// `datg.ACTIVE`.
pub const ACTIVE: [&str; 2] = ["open", "running"];

/// Python's `type(v).__name__` for a JSON value.
pub(crate) fn py_type(v: &Json) -> &'static str {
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

/// `x in ("open", "running")` for a JSON value.
pub(crate) fn is_live(v: Option<&Json>) -> bool {
    v.and_then(Json::as_str)
        .is_some_and(|s| ACTIVE.contains(&s))
}

/// `_iso_epoch(s)`: `str(s)[:19]` read as `%Y-%m-%dT%H:%M:%S` UTC; a missing
/// value reads as `str(None)` and fails.
pub fn iso_epoch(v: Option<&Json>) -> Option<f64> {
    let text = v.map_or_else(|| "None".to_owned(), Json::py_str);
    let head: String = text.chars().take(19).collect();
    strptime_utc(&head, "%Y-%m-%dT%H:%M:%S")
}

/// `0001-01-01T00:00:00Z`, the first second `datetime` can hold.
const MIN_EPOCH: f64 = -62_135_596_800.0;
/// `9999-12-31T23:59:59Z`, the last second `datetime` can hold.
const MAX_EPOCH: f64 = 253_402_300_799.0;

/// Why: a pulse's `progress_at` must be a time the script could write; where
/// `datetime.fromtimestamp` raises, the run writes nothing (#12294).
/// What: `_iso(epoch)`: `datetime.fromtimestamp(epoch, utc)` (rounded to the
/// microsecond) as `%Y-%m-%dT%H:%M:%SZ`.
/// Test: `progress_run_goldens_replay_against_the_port`,
/// `progress_run_fails_closed_on_an_out_of_range_event_ts`.
///
/// # Errors
/// [`ProgressRunError::Value`] naming `epoch` when it is not finite or falls
/// outside the years 1 to 9999.
pub fn iso(epoch: f64) -> Result<String, ProgressRunError> {
    // #12294: the script raises here; a default string wrote a pulse and saved the cursor.
    let secs = ((epoch * 1e6).round_ties_even() / 1e6).floor();
    if !(MIN_EPOCH..=MAX_EPOCH).contains(&secs) {
        return Err(out_of_range(epoch));
    }
    chrono::DateTime::from_timestamp(secs as i64, 0)
        .map(|d| d.format("%Y-%m-%dT%H:%M:%SZ").to_string())
        .ok_or_else(|| out_of_range(epoch))
}

/// [`ProgressRunError::Value`] for an epoch [`iso`] cannot format.
fn out_of_range(epoch: f64) -> ProgressRunError {
    let shown = py_float_repr(epoch);
    ProgressRunError::Value(format!("timestamp out of range: {shown}"))
}

/// `json.load(open(path, encoding="utf-8"))`, `None` on `OSError` or `ValueError`.
fn read_json(path: &Path) -> Option<Json> {
    let bytes = std::fs::read(path).ok()?;
    Json::parse(std::str::from_utf8(&bytes).ok()?).ok()
}

/// `os.listdir(dir)` in name order; `None` on `OSError`.
fn list(dir: &Path) -> Option<Vec<String>> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    names.sort();
    Some(names)
}

/// `x.get(...)` on a value that must be a dict.
fn need_obj(v: &Json) -> Result<(), ProgressRunError> {
    match v {
        Json::Obj(_) => Ok(()),
        other => Err(ProgressRunError::Attribute(py_type(other), "get")),
    }
}

/// `{str(s["id"]): i + 1 for i, s in enumerate(item.get("steps") or [])}`
/// over the dicts with an id.
fn step_ids(item: &Json) -> Result<BTreeMap<String, usize>, ProgressRunError> {
    let mut ids = BTreeMap::new();
    match item.get("steps").filter(|v| v.truthy()) {
        None => {}
        Some(Json::Arr(steps)) => {
            for (i, s) in steps.iter().enumerate() {
                if let Some(id) = s.get("id").filter(|v| !matches!(v, Json::Null))
                    && matches!(s, Json::Obj(_))
                {
                    ids.insert(id.py_str(), i + 1);
                }
            }
        }
        // A dict iterates its keys and a str its characters: never a dict.
        Some(Json::Obj(_) | Json::Str(_)) => {}
        Some(other) => {
            return Err(ProgressRunError::Type(format!(
                "'{}' object is not iterable",
                py_type(other)
            )));
        }
    }
    Ok(ids)
}

/// `re.fullmatch(r"s?(\d+)", key)`'s number.
fn key_number(key: &str) -> Option<u64> {
    let digits: Vec<char> = key.strip_prefix('s').unwrap_or(key).chars().collect();
    if digits.is_empty() || !digits.iter().all(|c| is_digit(*c)) {
        return None;
    }
    parse_digits(&digits)
}

/// Why: the script hands a tick's `note or ""` to `EVIDENCE_RE.search`, which
/// raises on a non-string; the port must not count it as met (#12294).
/// What: a falsy note is `""`, a string is itself, anything else is the
/// script's `TypeError`. Stricter than the script, which raises only when it
/// reads that tick for a point of the task.
/// Test: `progress_run_fails_closed_on_a_non_string_tick_note`.
fn tick_note(note: Option<&Json>) -> Result<String, ProgressRunError> {
    match note.filter(|v| v.truthy()) {
        None => Ok(String::new()),
        Some(Json::Str(s)) => Ok(s.clone()),
        Some(other) => Err(ProgressRunError::Type(format!(
            "expected string or bytes-like object, got '{}'",
            py_type(other)
        ))),
    }
}

/// Why: a point is met by a done step only on the task's own item.
/// What: Python `load_ticks` (lines 120-147): for every `step_progress/*.json`
/// whose `items/<name>` is open or running and has `il` equal to `il_id`, the
/// done steps by point number (the step's 1-based place in `item.steps` by
/// id, else the key `N` / `sN`) as `(done_at epoch or 0.0, note or "")`.
/// An unreadable or malformed file is skipped; `{}` with no directory.
/// Test: `progress_run_goldens_replay_against_the_port`.
///
/// # Errors
/// What the script raises past its `except (OSError, ValueError)`: an item
/// or doc that is not an object, `steps` of the wrong type, a done step
/// whose note is not a string ([`tick_note`]).
pub fn load_ticks(root: &Path, il_id: &str) -> Result<Ticks, ProgressRunError> {
    let mut out = Ticks::new();
    let sp_dir = root.join("step_progress");
    let Some(names) = list(&sp_dir) else {
        return Ok(out);
    };
    for name in names.iter().filter(|n| n.ends_with(".json")) {
        let Some(item) = read_json(&root.join("items").join(name)) else {
            continue;
        };
        need_obj(&item)?;
        if item.get("il").and_then(Json::as_str) != Some(il_id) || !is_live(item.get("status")) {
            continue;
        }
        let Some(doc) = read_json(&sp_dir.join(name)) else {
            continue;
        };
        need_obj(&doc)?;
        let ids = step_ids(&item)?;
        let steps = match doc.get("steps").filter(|v| v.truthy()) {
            None => continue,
            Some(Json::Obj(steps)) => steps,
            Some(other) => return Err(ProgressRunError::Attribute(py_type(other), "items")),
        };
        for (key, st) in steps {
            let num = ids
                .get(key)
                .copied()
                .or_else(|| key_number(key).and_then(|n| usize::try_from(n).ok()));
            let Some(num) = num.filter(|n| *n != 0) else {
                continue;
            };
            if !matches!(st, Json::Obj(_)) || !st.get("done").is_some_and(Json::truthy) {
                continue;
            }
            let at = iso_epoch(st.get("done_at")).unwrap_or(0.0);
            out.insert(num, (at, tick_note(st.get("note"))?));
        }
    }
    Ok(out)
}

/// Why: an estimate never replaces what the PM reported (#12294).
/// What: Python `pm_figures` (lines 150-165): `{il id: progress}` of the open
/// or running dashboard items whose `progress` is an object. `{}` when the
/// items directory is absent; unreadable items are skipped.
/// Test: `progress_run_goldens_replay_against_the_port`.
pub fn pm_figures(root: &Path) -> BTreeMap<String, Json> {
    let mut out = BTreeMap::new();
    let dir = root.join("items");
    for name in list(&dir).unwrap_or_default() {
        let Some(item) = read_json(&dir.join(&name)) else {
            continue;
        };
        let (Some(il), Some(p @ Json::Obj(_))) = (item.get("il"), item.get("progress")) else {
            continue;
        };
        if let Some(il) = il.as_str().filter(|s| !s.is_empty())
            && is_live(item.get("status"))
        {
            out.insert(il.to_owned(), p.clone());
        }
    }
    out
}

/// Why: a full run whose inputs did not change exits before it reads events.
/// What: Python `cursor_of` (lines 168-176): `max_eid | int(step_progress
/// mtime) | sha1(json.dumps(sorted((id, done_when or "")), ensure_ascii=False))[:12]`.
/// `live` is `(id, done_when)` per live task.
/// Test: `progress_run_goldens_replay_against_the_port`,
/// `progress_run_fails_closed_on_a_bad_source`.
///
/// # Errors
/// [`try_max_eid`]'s failure: the run fails closed where the script read 0
/// (#12294, stated deviation).
pub fn cursor_of(db: &Path, root: &Path, live: &[(String, Json)]) -> Result<String, String> {
    let mt = std::fs::metadata(root.join("step_progress"))
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs());
    let mut pairs: Vec<(&String, Json)> = live
        .iter()
        .map(|(id, dw)| {
            let dw = if dw.truthy() {
                dw.clone()
            } else {
                Json::Str(String::new())
            };
            (id, dw)
        })
        .collect();
    pairs.sort_by(|a, b| {
        a.0.cmp(b.0).then_with(|| match (&a.1, &b.1) {
            (Json::Str(x), Json::Str(y)) => x.cmp(y),
            _ => std::cmp::Ordering::Equal,
        })
    });
    let arr = Json::Arr(
        pairs
            .into_iter()
            .map(|(id, dw)| Json::Arr(vec![Json::Str(id.clone()), dw]))
            .collect(),
    );
    let hash: String = sha1_hex(arr.dump_spaced().as_bytes())
        .chars()
        .take(12)
        .collect();
    Ok(format!("{}|{mt}|{hash}", try_max_eid(db)?))
}

/// Python `load_state` (lines 179-184): the parsed file, `{}` when it is
/// absent, unreadable or not JSON.
pub fn load_state(path: &Path) -> Json {
    read_json(path).unwrap_or(Json::Obj(Vec::new()))
}

/// Python `save_state({"cursor": cursor, "last_run": now})` (lines 187-192)
/// into the trial store: `json.dump` bytes to a temp file, then a rename.
///
/// # Errors
/// [`ProgressRunError::Os`] for the failed step.
pub fn save_state(shadow: &ShadowRoot, cursor: &str, now: f64) -> Result<(), ProgressRunError> {
    let path = shadow.progress_state();
    let os = |e: std::io::Error| ProgressRunError::Os(e.to_string());
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(os)?;
    }
    let tmp = PathBuf::from(format!("{}.{}.tmp", path.display(), std::process::id()));
    let text = format!(
        "{{\"cursor\": {}, \"last_run\": {}}}",
        dumps(&Json::Str(cursor.to_owned())),
        py_float_repr(now)
    );
    std::fs::write(&tmp, text).map_err(os)?;
    std::fs::rename(&tmp, &path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        os(e)
    })
}
