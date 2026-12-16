//! #12301 wire-3d: a shadow cycle's live reads for the per-step parity.
//!
//! Why: `poll-state.json` is one snapshot the live poller overwrites each
//! cycle, and Python's shadow `factory-check.json` is overwritten each
//! shadow cycle, so neither can be compared per cycle after the fact. The
//! shadow cycle reads both once, right after its Python remainder, and logs
//! them as one `ledger-live:` line.
//! What: [`live_trace`] reads the three `SHIM_STATE_KEYS` of
//! `<read inbox>/poll-state.json` (the live inbox in a shadow run) with
//! the file's mtime, which the parity uses to drop a stale state, and
//! `ts` and `overdue` of `<shadow dir>/factory-check.json` (where the
//! remainder's `--shadow` writes it). Each read only; a file that is
//! missing, unreadable, not JSON or of the wrong shape is an error string
//! in the trace, never an empty value that could read as a match.
//! Test: `live_trace_reads_the_live_state_and_the_factory_check`,
//! `live_trace_missing_files_are_errors`, `live_trace_bad_shapes_are_errors`,
//! `shadow_cycle_logs_the_state_and_live_lines`.

use std::path::Path;

use serde_json::{Map, Value};

use super::ledger_shim::SHIM_STATE_KEYS;
use super::ledger_trace::{LiveTrace, PyFactory};

/// The live poll state's file name in the read inbox.
pub const LIVE_STATE: &str = "poll-state.json";
/// Python's shadow factory stamp in the shadow dir.
pub const FACTORY_CHECK: &str = "factory-check.json";

/// Seconds as whole milliseconds.
pub fn millis(t: f64) -> i64 {
    (t * 1000.0).round() as i64
}

/// The file's JSON object; an error string for anything else.
fn read_object(path: &Path) -> Result<Map<String, Value>, String> {
    let text = std::fs::read_to_string(path).map_err(|e| {
        let what = if e.kind() == std::io::ErrorKind::NotFound {
            "missing".to_owned()
        } else {
            format!("unreadable: {e}")
        };
        format!("{}: {what}", path.display())
    })?;
    match serde_json::from_str::<Value>(&text) {
        Ok(Value::Object(m)) => Ok(m),
        Ok(_) => Err(format!("{}: not a JSON object", path.display())),
        Err(e) => Err(format!("{}: not JSON: {e}", path.display())),
    }
}

/// The file's mtime in Unix milliseconds; `None` when it cannot be read.
fn mtime_ms(path: &Path) -> Option<i64> {
    let at = std::fs::metadata(path).and_then(|m| m.modified()).ok()?;
    let since = at.duration_since(std::time::UNIX_EPOCH).ok()?;
    i64::try_from(since.as_millis()).ok()
}

/// The `SHIM_STATE_KEYS` `full` has, in that order.
pub fn shim_keys(full: &Map<String, Value>) -> Map<String, Value> {
    SHIM_STATE_KEYS
        .iter()
        .filter_map(|k| full.get(*k).map(|v| ((*k).to_owned(), v.clone())))
        .collect()
}

/// `ts` and `overdue` of a `factory-check.json` object.
fn factory(path: &Path, doc: &Map<String, Value>) -> Result<PyFactory, String> {
    let bad = |what: &str| format!("{}: {what}", path.display());
    let ts = doc
        .get("ts")
        .and_then(Value::as_f64)
        .ok_or_else(|| bad("no numeric ts"))?;
    let rows = doc
        .get("overdue")
        .and_then(Value::as_array)
        .ok_or_else(|| bad("no overdue list"))?;
    let overdue = rows
        .iter()
        .map(|s| s.as_str().map(str::to_owned))
        .collect::<Option<Vec<_>>>()
        .ok_or_else(|| bad("an overdue entry is not a string"))?;
    Ok(PyFactory {
        ts_ms: millis(ts),
        overdue,
    })
}

/// Why: the live side of the per-step parity, read in a shadow cycle only.
/// What: see the module docs; `now` is the cycle's.
/// Test: `live_trace_reads_the_live_state_and_the_factory_check`,
/// `live_trace_missing_files_are_errors`, `live_trace_bad_shapes_are_errors`.
pub fn live_trace(read_inbox: &Path, shadow_dir: &Path, now: f64) -> LiveTrace {
    let state_path = read_inbox.join(LIVE_STATE);
    let state = read_object(&state_path).map(|m| shim_keys(&m));
    let path = shadow_dir.join(FACTORY_CHECK);
    let check = read_object(&path).and_then(|m| factory(&path, &m));
    LiveTrace {
        now_ms: millis(now),
        state_error: state.as_ref().err().cloned(),
        state: state.ok(),
        state_mtime_ms: mtime_ms(&state_path),
        factory_error: check.as_ref().err().cloned(),
        factory: check.ok(),
    }
}
