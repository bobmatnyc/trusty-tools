//! `model_cases.tick` (ruling 6 of #12599 PR 5: port it in Stage 2).
//!
//! Why: the pending-answers hook starts the unattended model-comparison
//! collection at most once per 10 minutes; once the hook is the router, the
//! router must start it, or the collection stops.
//! What: [`tick`] is the script's `tick(now)`: nothing when
//! `MODEL_CASES_TICK=off`; else it reads `<dir>/tick.json` (unreadable or
//! not JSON reads as no last run), returns when the last run is under
//! [`TICK_SECS`] old, writes `{"last": now}`, opens `<dir>/tick.log` for
//! append and hands it to the spawn (the detached `model_cases.py run-tick`,
//! which stays Python). `<dir>` is `$MODEL_COMPARE_DIR` or
//! `<checkout>/local/model-compare`. It never raises: an error is the stderr
//! line `model_cases tick not started: <repr>` and no spawn; an `OSError`'s
//! repr is `Class(errno, 'strerror')`, as Python prints it.
//! Test: `the_tick_runs_once_per_window_and_spawns_detached`,
//! `a_tick_that_cannot_write_reports_and_spawns_nothing`.

use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};

use crate::hooks::py::{no_get, py_float};
use crate::pyjson_load::{PyValue, loads};
use crate::pyval::{dumps, get, truthy};

/// `TICK_SECS`: the least time between two started runs.
pub const TICK_SECS: f64 = 600.0;

/// `DIR`: `$MODEL_COMPARE_DIR` (when non-empty) or `<checkout>/local/model-compare`.
pub fn dir(checkout: &Path, env: &dyn Fn(&str) -> Option<String>) -> PathBuf {
    env("MODEL_COMPARE_DIR")
        .filter(|d| !d.is_empty())
        .map_or_else(
            || checkout.join("local").join("model-compare"),
            PathBuf::from,
        )
}

/// `repr(e)` of the `OSError` raised on `path`.
fn os_err(path: &Path, e: &std::io::Error) -> String {
    crate::secondary::pyerr::PyErr::os(e, &path.to_string_lossy()).repr
}

/// `float((jl_read_one_any(sp) or {}).get("last", 0))`; `Err` is the repr.
fn last(path: &Path) -> Result<f64, String> {
    let doc = std::fs::read(path)
        .ok()
        .and_then(|b| String::from_utf8(b).ok())
        .and_then(|t| loads(&t).ok())
        .filter(truthy);
    match doc {
        None => Ok(0.0),
        Some(d @ PyValue::Dict(_)) => get(&d, "last").map_or(Ok(0.0), py_float),
        Some(other) => Err(no_get(&other)),
    }
    .map_err(|e| e.repr())
}

fn start(
    dir: &Path,
    now: f64,
    spawn: &dyn Fn(File) -> std::io::Result<()>,
) -> Result<bool, String> {
    let state = dir.join("tick.json");
    if now - last(&state)? < TICK_SECS {
        return Ok(false);
    }
    std::fs::create_dir_all(dir).map_err(|e| os_err(dir, &e))?;
    let doc = PyValue::Dict(vec![("last".into(), PyValue::Float(now))]);
    std::fs::write(&state, dumps(&doc, None, true)).map_err(|e| os_err(&state, &e))?;
    let log = dir.join("tick.log");
    let f = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log)
        .map_err(|e| os_err(&log, &e))?;
    spawn(f).map_err(|e| os_err(Path::new(super::live_writes::PYTHON), &e))?;
    Ok(true)
}

/// Why: see the module doc.
/// What: `tick(now)`; `Ok(true)` when the run was started, `Ok(false)` when
/// it was not due or is off, `Err(line)` with the stderr line the script
/// writes when anything failed (nothing is spawned then).
/// Test: `the_tick_runs_once_per_window_and_spawns_detached`,
/// `a_tick_that_cannot_write_reports_and_spawns_nothing`.
///
/// # Errors
/// The `model_cases tick not started: ...` line.
pub fn tick(
    dir: &Path,
    now: f64,
    env: &dyn Fn(&str) -> Option<String>,
    spawn: &dyn Fn(File) -> std::io::Result<()>,
) -> Result<bool, String> {
    if env("MODEL_CASES_TICK").as_deref() == Some("off") {
        return Ok(false);
    }
    start(dir, now, spawn).map_err(|e| format!("model_cases tick not started: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn no_env(_: &str) -> Option<String> {
        None
    }

    #[test]
    fn the_tick_runs_once_per_window_and_spawns_detached() {
        let d = tempfile::tempdir().expect("tmp");
        let dir = d.path().join("local/model-compare");
        let spawned = Cell::new(0);
        let spawn = |_: File| {
            spawned.set(spawned.get() + 1);
            Ok(())
        };
        assert_eq!(tick(&dir, 1_795_000_900.5, &no_env, &spawn), Ok(true));
        assert_eq!(
            std::fs::read_to_string(dir.join("tick.json")).expect("state"),
            "{\"last\": 1795000900.5}"
        );
        assert!(dir.join("tick.log").is_file());
        // Under ten minutes later: not due; at ten minutes: due again.
        assert_eq!(tick(&dir, 1_795_001_400.0, &no_env, &spawn), Ok(false));
        assert_eq!(tick(&dir, 1_795_001_500.5, &no_env, &spawn), Ok(true));
        assert_eq!(spawned.get(), 2);
        let off = |k: &str| (k == "MODEL_CASES_TICK").then(|| "off".to_owned());
        assert_eq!(tick(&dir, 1_795_009_999.0, &off, &spawn), Ok(false));
        assert_eq!(spawned.get(), 2);
    }

    #[test]
    fn a_tick_that_cannot_write_reports_and_spawns_nothing() {
        let d = tempfile::tempdir().expect("tmp");
        // `local` is a file, so the directory cannot be made.
        std::fs::write(d.path().join("local"), "x").expect("file");
        let dir = d.path().join("local/model-compare");
        let spawned = Cell::new(false);
        let spawn = |_: File| {
            spawned.set(true);
            Ok(())
        };
        let err = tick(&dir, 1.0e9, &no_env, &spawn).expect_err("refused");
        assert_eq!(
            err,
            "model_cases tick not started: NotADirectoryError(20, 'Not a directory')"
        );
        assert!(!spawned.get());
        // A state file that is JSON but not an object: AttributeError, no spawn.
        let ok = d.path().join("ok");
        std::fs::create_dir_all(&ok).expect("dir");
        std::fs::write(ok.join("tick.json"), "[1]").expect("state");
        let err = tick(&ok, 1.0e9, &no_env, &spawn).expect_err("refused");
        assert_eq!(
            err,
            "model_cases tick not started: AttributeError(\"'list' object has no attribute 'get'\")"
        );
        assert!(!spawned.get());
    }
}
