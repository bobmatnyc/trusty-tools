//! #12301: factory cues the Python poller may have typed without a record.
//!
//! Why: the script saves `factory-send.json` at the end of its pass. A poller
//! stopped inside a pass, or a pass that ends in a relay's timeout, leaves a
//! typed cue without a record, and the next sender types it again.
//! What: the script writes `factory-actions/<session>.md` directly before each
//! relay and never at another time, so that file's time is the time of the
//! last attempt. A recorded attempt has `last`, the start of its pass, less
//! than [`CYCLE_S`] before it; the script starts no other attempt in that
//! time. [`hold`] marks every open cue whose last attempt is not recorded as
//! used up: `sends` at the cap and `status: unknown`. The Rust sender then
//! raises its one `factory_send_unknown` alert. `alerted` stays false, so the
//! script raises its `factory_send_maxed` alert if it is the one that runs
//! next. A cue with no attempt for its due time keeps its record and stays due.
//! An attempt the relay refused is held too: no file proves that answer for
//! this attempt and not for an earlier one.
//! Nothing here reads the clock, so a cue that falls due during a cutover is
//! judged as any other.
//! Test: `tests/sched_cutover_unrecorded.rs`.

use std::path::Path;
use std::time::UNIX_EPOCH;

use super::drive_io::{atomic_write, dumps, read_state};
use super::factory::{epoch, is_factory};
use super::factory_send::{
    CYCLE_S, MAX_SENDS, SendPaths, UNKNOWN, actions_path, record_of, use_up,
};
use super::steer::Item;
use crate::il::json::Json;

/// `factory-send.json`; absent is an empty object.
///
/// # Errors
/// It cannot be read, does not parse or is not an object.
pub fn send_state(path: &Path) -> Result<Json, String> {
    match read_state(path)? {
        Some(s @ Json::Obj(_)) => Ok(s),
        Some(_) => Err(format!("{}: not an object", path.display())),
        None => Ok(Json::Obj(Vec::new())),
    }
}

/// When the script last wrote the actions file at `path`; `None` when never.
///
/// # Errors
/// The time cannot be read, or the file could not have been written: the
/// script types the cue anyway then and leaves no trace of it.
fn attempted_at(path: &Path) -> Result<Option<f64>, String> {
    let err = |e: std::io::Error| format!("{}: {e}", path.display());
    match std::fs::metadata(path) {
        Ok(meta) => {
            // Opened to prove it can be written; its time does not change.
            std::fs::OpenOptions::new()
                .append(true)
                .open(path)
                .map_err(err)?;
            let at = meta.modified().map_err(err)?;
            let since = at
                .duration_since(UNIX_EPOCH)
                .map_err(|e| err(std::io::Error::other(e)))?;
            Ok(Some(since.as_secs_f64()))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let dir = path.parent().unwrap_or(Path::new("."));
            let probe = dir.join(format!(".probe-{}", std::process::id()));
            std::fs::create_dir_all(dir)
                .and_then(|()| std::fs::write(&probe, ""))
                .and_then(|()| std::fs::remove_file(&probe))
                .map_err(err)?;
            Ok(None)
        }
        Err(e) => Err(err(e)),
    }
}

/// Why: see the module docs.
/// What: marks the cues of `items` with an unrecorded attempt in `state` and
/// returns their sessions. It writes no record; [`save`] does.
/// Postcondition: a record changes only for a returned session.
/// Test: `cutover_holds_a_cue_typed_without_a_record`,
/// `recorded_and_untouched_cues_stay_as_they_are`.
///
/// # Errors
/// A malformed factory item or record, or an attempt's time is not readable.
pub fn hold(items: &[Item], state: &mut Json, paths: &SendPaths) -> Result<Vec<String>, String> {
    let mut held = Vec::new();
    for doc in items.iter().filter(|d| is_factory(&d.data)) {
        let f = doc.data.get("factory").unwrap_or(&Json::Null);
        let name = f
            .get("session")
            .map(Json::py_str)
            .ok_or_else(|| format!("KeyError: {} factory has no \"session\"", doc.id))?;
        let at = attempted_at(&actions_path(&paths.actions, &name)?)?;
        let mut rec = record_of(state, &name, f.get("next_due").unwrap_or(&Json::Null))?;
        if rec.unknown || rec.sends >= MAX_SENDS as f64 {
            continue;
        }
        // An older attempt belongs to the due time of an earlier run.
        let ran = f.get("last_run_at").is_some_and(Json::truthy);
        let due = epoch(f.get("next_due"));
        let this_due = |at: f64| !ran || due.is_some_and(|d| at >= d);
        let Some(at) = at.filter(|at| this_due(*at) && *at >= rec.last + CYCLE_S) else {
            continue;
        };
        use_up(&mut rec.json, UNKNOWN);
        rec.json.set("last", Json::Float(at));
        rec.json.set("alerted", Json::Bool(false));
        state.set(&name, rec.json);
        held.push(name);
    }
    Ok(held)
}

/// Writes `state` as the send state.
///
/// # Errors
/// The write fails; the file is as before.
pub fn save(state: &Json, paths: &SendPaths) -> Result<(), String> {
    atomic_write(&paths.state, &dumps(state))
}
