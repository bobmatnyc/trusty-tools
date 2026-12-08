//! `park-archive` and `park-restore`: parked tasks moved out of `state.json`
//! into `parked.json` beside it, and back.
//!
//! Why: parked tasks were most of a large ledger, so `datg.py` moves them
//! to a side file; the Rust writer must make the same moves with the same
//! bytes while a Python writer remains (#12294).
//! What: a port of `datg.py` at the freeze `57cb71a473`: [`read_parked`]
//! (strict for the write verbs, an empty list otherwise), [`reserved_ids`]
//! (the ids `Ledger::locked` keeps any new id off), and
//! [`Ledger::park_archive`] / [`Ledger::park_restore`]. Archive writes
//! `parked.json` then `state.json`; restore writes `state.json` then
//! `parked.json`. A stop between the two leaves the task in both files, and
//! the next archive or restore of it repairs that as the Python does.
//! Departures are the ones the rest of `il/` already makes: the lock wait is
//! bounded at 10 s, `state.json` is schema-checked before it is written, and
//! each replace fsyncs the directory.
//! Parity note: `scripts/datg_store.py` needs no port. `datg.py` takes only
//! its two size bars (`size.rs`); `meta_il.py` uses its older `Locked` on
//! purpose, which reserves no parked id (`crate::metail`).
//! Test: `tests/il_park_parity.rs`, `read_parked_is_strict_or_empty`.

use super::error::{IlError, IlResult, invalid};
use super::json::{Json, obj};
use super::ledger::{Fault, Ledger};
use super::ops::{Ctx, ev};
use super::prune::prune_reminders;
use super::remind;
use super::store::{Paths, atomic_write, size_of};
use crate::pystr::py_repr;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// `PARKED_FILE`: the side file beside `state.json`.
pub const PARKED_FILE: &str = "parked.json";

/// `parked_path`: `<state dir>/parked.json`.
pub fn parked_path(paths: &Paths) -> PathBuf {
    paths.dir.join(PARKED_FILE)
}

/// Python's text for an `OSError` from `open()`: `[Errno N] <strerror>: '<path>'`.
pub(super) fn os_error(e: &std::io::Error, path: &Path) -> String {
    let text = e.to_string();
    let msg = text.split(" (os error").next().unwrap_or(&text);
    match e.raw_os_error() {
        Some(n) => format!(
            "[Errno {n}] {msg}: {}",
            py_repr(&path.display().to_string())
        ),
        None => text,
    }
}

/// The `TypeError` text of `doc["tasks"]` on a document that is not an object.
fn type_error(doc: &Json) -> String {
    let name = match doc {
        Json::Arr(_) => return "list indices must be integers or slices, not str".to_owned(),
        Json::Str(_) => return "string indices must be integers, not 'str'".to_owned(),
        Json::Int(_) => "int",
        Json::Float(_) => "float",
        Json::Bool(_) => "bool",
        Json::Null | Json::Obj(_) => "NoneType",
    };
    format!("'{name}' object is not subscriptable")
}

/// An object with a non-empty string `id`.
fn has_id(t: &Json) -> bool {
    matches!(t, Json::Obj(_)) && matches!(t.get("id"), Some(Json::Str(s)) if !s.is_empty())
}

/// The tasks of `parked.json`, or the text of the exception `read_parked` catches.
fn parse_parked(paths: &Paths) -> Result<Vec<Json>, String> {
    let path = parked_path(paths);
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(os_error(&e, &path)),
    };
    let text = String::from_utf8(bytes).map_err(|e| e.to_string())?;
    let doc = Json::parse(&text)?;
    let tasks = match &doc {
        Json::Obj(_) => doc.get("tasks").ok_or_else(|| "'tasks'".to_owned())?,
        other => return Err(type_error(other)),
    };
    match tasks {
        Json::Arr(list) if list.iter().all(has_id) => Ok(list.clone()),
        _ => Err("tasks must be a list of objects with a string id".to_owned()),
    }
}

/// Why: the write verbs must refuse a side file they cannot read, while the
/// digest and the id reservation must not fail on one (`datg.py` `read_parked`).
/// What: the `tasks` of `parked.json` in file order; `[]` when the file is
/// absent. A malformed file is `Corrupt` when `strict`, `[]` otherwise.
/// Test: `read_parked_is_strict_or_empty`, the `corrupt-*` goldens.
///
/// # Errors
/// `Corrupt` (`parked.json malformed (<why>); refusing to write`) when `strict`.
pub fn read_parked(paths: &Paths, strict: bool) -> IlResult<Vec<Json>> {
    match parse_parked(paths) {
        Ok(tasks) => Ok(tasks),
        Err(why) if strict => Err(IlError::Corrupt(format!(
            "{PARKED_FILE} malformed ({why}); refusing to write"
        ))),
        Err(_) => Ok(Vec::new()),
    }
}

/// `read_parked(project, strict=False)`: the parked tasks, `[]` for a bad file.
pub fn read_parked_lenient(paths: &Paths) -> Vec<Json> {
    parse_parked(paths).unwrap_or_default()
}

/// The ids `parked.json` holds (`Locked.__enter__`'s `reserved`).
pub fn reserved_ids(paths: &Paths) -> HashSet<String> {
    read_parked_lenient(paths)
        .iter()
        .map(|t| t.s("id").to_owned())
        .collect()
}

/// Python `a == b` for JSON: dicts compare as maps, `1 == 1.0 == True`.
// #12301: shared with the fleet-poll-ledger port's changed-state check.
pub(crate) fn py_eq(a: &Json, b: &Json) -> bool {
    let num = |v: &Json| match v {
        Json::Int(n) => Some(*n as f64),
        Json::Float(f) => Some(*f),
        Json::Bool(b) => Some(f64::from(u8::from(*b))),
        _ => None,
    };
    match (a, b) {
        (Json::Obj(x), Json::Obj(y)) => {
            x.len() == y.len() && x.iter().all(|(k, v)| b.get(k).is_some_and(|w| py_eq(v, w)))
        }
        (Json::Arr(x), Json::Arr(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(v, w)| py_eq(v, w))
        }
        (Json::Int(x), Json::Int(y)) => x == y,
        _ => match (num(a), num(b)) {
            (Some(x), Some(y)) => x == y,
            _ => a == b,
        },
    }
}

/// The named ids, each refused unless it is a parked task with no live reminder.
fn named(st: &Json, ids: &[String]) -> IlResult<Vec<Json>> {
    let mut seen = HashSet::new();
    let mut chosen = Vec::new();
    for i in ids {
        // `dict.fromkeys(ids)`: each id once, first place kept.
        if !seen.insert(i.as_str()) {
            continue;
        }
        // `by_id` is a dict: the last task with the id wins.
        let found = st
            .arr("tasks")
            .iter()
            .rev()
            .find(|t| t.get("id").and_then(Json::as_str) == Some(i.as_str()));
        let Some(t) = found else {
            return invalid(format!("unknown task {i} (not in state.json)"));
        };
        if t.s("status") != "parked" {
            let status = t
                .get("status")
                .map_or_else(|| "None".to_owned(), Json::py_str);
            return invalid(format!(
                "{i} is {status}, not parked; refusing to archive it"
            ));
        }
        if !remind::live(t).is_empty() {
            return invalid(format!(
                "{i} has a live reminder; finish it first (remind-done)"
            ));
        }
        chosen.push(t.clone());
    }
    Ok(chosen)
}

/// Every parked task: those to move, and the ids kept back by a live reminder.
fn all_parked(st: &Json) -> (Vec<Json>, Vec<String>) {
    let (live, idle): (Vec<&Json>, Vec<&Json>) = st
        .arr("tasks")
        .iter()
        .filter(|t| t.s("status") == "parked")
        .partition(|t| !remind::live(t).is_empty());
    (
        idle.into_iter().cloned().collect(),
        live.iter().map(|t| t.s("id").to_owned()).collect(),
    )
}

impl Ledger {
    /// `_write_parked`: replaces `parked.json` with `{"v":1,"tasks":[..]}` and a newline.
    fn write_parked(&self, tasks: Vec<Json>) -> IlResult<()> {
        let doc = obj([("v", 1.into()), ("tasks", Json::Arr(tasks))]);
        let text = format!("{}\n", doc.dump());
        atomic_write(
            &parked_path(&self.paths),
            text.as_bytes(),
            self.fail(Fault::Parked),
        )
    }

    /// Why: `datg.py park-archive [--id ID ..] [--dry-run]` shrinks `state.json`
    /// by moving parked tasks out whole (#12294).
    /// What: under the lock, every parked task without a live reminder (or each
    /// named id, deduplicated in order; an unknown, unparked or reminded one
    /// refuses and nothing moves) is appended to `parked.json` after the side
    /// file's other tasks, then removed from `state.json` in one commit with the
    /// log line `<code>-park update "parked N to parked.json, M done reminders
    /// archived"`. Done reminders over 24 h old go to `archive.jsonl` in that
    /// same commit (#12294, 2b2096bf06); "nothing to archive" only when neither
    /// a task nor a reminder moves.
    /// Test: `il_park_goldens_replay_against_the_port` (`archive-*`, `crash-*`, `reminders-*`),
    /// `park_archive_reminder_write_failure_keeps_state`.
    ///
    /// # Errors
    /// `Invalid` for a refused id; `Corrupt` for a malformed state or side
    /// file; the lock and commit errors. A failure after the `parked.json`
    /// write leaves the tasks in both files.
    pub fn park_archive(&self, ctx: &Ctx, ids: &[String], dry_run: bool) -> IlResult<String> {
        let _held = self.locked()?;
        let mut st = self.load_for_write()?;
        let side = read_parked(&self.paths, true)?;
        let (chosen, skipped) = if ids.is_empty() {
            all_parked(&st)
        } else {
            (named(&st, ids)?, Vec::new())
        };
        // #12294: done reminders over 24 h leave state.json in the same commit. Python prunes the
        // same task objects it moves, so a moved task carries its pruned reminders and `remind_n`.
        let rem = prune_reminders(&mut st, ctx.clock.now_unix());
        let names: Vec<String> = chosen.iter().map(|t| t.s("id").to_owned()).collect();
        let chosen: Vec<Json> = names
            .iter()
            .filter_map(|n| {
                st.arr("tasks")
                    .iter()
                    .rev()
                    .find(|t| t.s("id") == n.as_str())
                    .cloned()
            })
            .collect();
        let note = if skipped.is_empty() {
            String::new()
        } else {
            format!(
                "; skipped {} with a live reminder: {}",
                skipped.len(),
                skipped.join(", ")
            )
        };
        if chosen.is_empty() && rem.is_empty() {
            return Ok(format!("nothing to archive{note}"));
        }
        let rnote = if rem.is_empty() {
            String::new()
        } else {
            format!("; {} done reminders to archive.jsonl", rem.len())
        };
        if dry_run {
            return Ok(format!(
                "dry-run: would archive {}: {}{note}{rnote}",
                names.len(),
                names.join(", ")
            ));
        }
        let before = size_of(&self.paths.state);
        let gone: HashSet<&str> = names.iter().map(String::as_str).collect();
        if !names.is_empty() {
            let mut kept: Vec<Json> = side
                .into_iter()
                .filter(|t| !gone.contains(t.s("id")))
                .collect();
            kept.extend(chosen);
            self.write_parked(kept)?;
            if let Some(tasks) = st.arr_mut("tasks") {
                tasks.retain(|t| !gone.contains(t.s("id")));
            }
        }
        let code = st.s("code").to_owned();
        let e = ev(
            &format!("{code}-park"),
            "update",
            format!(
                "parked {} to {PARKED_FILE}, {} done reminders archived",
                names.len(),
                rem.len()
            ),
        );
        self.commit(ctx, &mut st, &[e], rem, "")?;
        Ok(format!(
            "archived {} parked tasks to {}; state.json {before} -> {} B{note}{rnote}",
            names.len(),
            parked_path(&self.paths).display(),
            size_of(&self.paths.state)
        ))
    }

    /// Why: `datg.py park-restore ID` brings one archived task back as it was (#12294).
    /// What: under the lock, takes `ID` out of `parked.json`; when no live
    /// goal, item or task holds the id, appends the task unchanged (status and
    /// all, no WIP check) to `tasks` and commits with the log line
    /// `ID update "restored from parked.json"`, then rewrites `parked.json`
    /// without it. A live copy equal to it (a stop between the two writes) is
    /// left alone and only `parked.json` is rewritten.
    /// Test: `il_park_goldens_replay_against_the_port` (`restore-*`, `crash-*`).
    ///
    /// # Errors
    /// `Invalid` when the id is not parked or a different object holds it;
    /// `Corrupt` for a malformed state or side file; the lock and commit errors.
    pub fn park_restore(&self, ctx: &Ctx, task_id: &str) -> IlResult<String> {
        let _held = self.locked()?;
        let mut st = self.load_for_write()?;
        let side = read_parked(&self.paths, true)?;
        let Some(hit) = side.iter().find(|t| t.s("id") == task_id).cloned() else {
            return invalid(format!("{task_id} not in {PARKED_FILE}"));
        };
        let rest: Vec<Json> = side.into_iter().filter(|t| t.s("id") != task_id).collect();
        let live = ["goals", "items", "tasks"]
            .iter()
            .flat_map(|k| st.arr(k).iter())
            .find(|o| o.get("id").and_then(Json::as_str) == Some(task_id))
            .cloned();
        if live.as_ref().is_some_and(|l| !py_eq(l, &hit)) {
            return invalid(format!(
                "id collision: {task_id} exists in state.json and differs from the archived task; park-archive repairs a task present in both files"
            ));
        }
        let before = size_of(&self.paths.state);
        if live.is_none() {
            st.arr_or_insert("tasks").push(hit);
            let e = ev(task_id, "update", format!("restored from {PARKED_FILE}"));
            self.commit(ctx, &mut st, &[e], Vec::new(), "")?;
        }
        self.write_parked(rest)?;
        Ok(format!(
            "restored {task_id}; state.json {before} -> {} B",
            size_of(&self.paths.state)
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: Option<&str>) -> (tempfile::TempDir, Paths) {
        let t = tempfile::tempdir().expect("tempdir");
        let p = Paths::at(t.path().to_path_buf());
        if let Some(text) = text {
            std::fs::write(parked_path(&p), text).expect("write");
        }
        (t, p)
    }

    /// The strict read refuses what the lenient read takes as empty (#12294).
    #[test]
    fn read_parked_is_strict_or_empty() {
        let (_t, p) = at(None);
        assert!(read_parked(&p, true).expect("absent").is_empty());
        let (_t, p) = at(Some("{\"v\":1,\"tasks\":[{\"id\":\"zq-T01\"}]}\n"));
        assert_eq!(read_parked(&p, true).expect("good").len(), 1);
        assert_eq!(reserved_ids(&p), HashSet::from(["zq-T01".to_owned()]));
        for (text, why) in [
            ("{\"v\":1}", "'tasks'"),
            ("[1]", "list indices must be integers or slices, not str"),
            ("null", "'NoneType' object is not subscriptable"),
            (
                "{\"tasks\":[{\"id\":\"\"}]}",
                "tasks must be a list of objects with a string id",
            ),
            (
                "{\"tasks\":{}}",
                "tasks must be a list of objects with a string id",
            ),
        ] {
            let (_t, p) = at(Some(text));
            let err = read_parked(&p, true).expect_err(text).to_string();
            assert_eq!(
                err,
                format!("parked.json malformed ({why}); refusing to write")
            );
            assert!(read_parked(&p, false).expect(text).is_empty());
            assert!(reserved_ids(&p).is_empty());
        }
        let (_t, p) = at(Some("{not json"));
        assert!(read_parked(&p, true).is_err());
        assert!(read_parked_lenient(&p).is_empty());
    }

    #[test]
    fn py_eq_ignores_key_order_and_number_kind() {
        let a = Json::parse("{\"a\":1,\"b\":[true]}").expect("a");
        let b = Json::parse("{\"b\":[1.0],\"a\":1}").expect("b");
        assert!(py_eq(&a, &b));
        assert!(!py_eq(&a, &Json::parse("{\"a\":2,\"b\":[1]}").expect("c")));
    }
}
