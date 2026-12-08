//! The port of `il_dashboard_sync.py`: one-way sync from the Architect's Intent Ledger to dashboard items (#12294 W3e-3).
//!
//! Why: every IL task must show on the dashboard as one T item, an IL
//! question or action as one D or B item, and a closed IL entry must close
//! its item; the owner's park and priority on the page flow back to the IL.
//! What: [`plan`] holds the pure planners (tasks, decisions, IL closes,
//! reminders, priority, parking, the IL-to-item mirror), [`docs`] the item
//! documents, [`pm`] the opt-in PM-ledger sweep, [`run`] the run itself
//! (`main`: lock, token push, writes through the datg and dashboard-db
//! commands, the steering sweep) and [`cli`] the command line.
//!
//! Departures from the script, each marked `// #12294:` at its site:
//! - the child commands are `DATG_CMD` and `DASHBOARD_DB_CMD` (shell-split),
//!   by default the Rust ports `trusty-architect-il` and
//!   `trusty-architect-dashboard-db`; every child is bounded (300 s, the
//!   steering calls 60 s as the script's) and a timeout is a failed call;
//! - the owner's name in steering entries is `owner_name` of the Architect
//!   config (the script writes a literal name), the parked PM repos are the
//!   rig's `parked_projects`, and the default PM root is the config's
//!   `projects_root`; a config that does not load exits 1 before any write;
//! - a PM store whose log cannot be read is skipped and counted as an error
//!   (the script treats every item in it as old and mirrors it), and a PM
//!   store whose `show` output is not JSON is reported and counted as an
//!   error (the script skips it silently);
//! - the token push writes the IL in process through the crate's ledger,
//!   as the script's `datg.write_ops` does, and a push-state file that does
//!   not load fails the push (the script reads it as `{}` and re-pushes);
//! - an exception the script would raise ends the run with
//!   `<Class>: <message>` on stderr and exit 1 (the script prints a traceback).
//!
//! Test: `tests/ilsync_parity.rs` (the frozen script's goldens),
//! `tests/ilsync_ported.rs` (the script's own tests) and
//! `tests/ilsync_fail_closed.rs`.

pub mod cli;
pub mod docs;
mod mirror; // #12294: run_mirror and --only, out of sync.rs
mod owner_uncut; // #12294: owner_item_check.uncut and the PM-doc alerts (2b2096bf06)
pub mod plan;
pub mod pm;
mod pm_event; // #12294: pm_event.pm_held only
pub mod run;
mod steering; // #12294: moved out of sync.rs, which sat at the line cap
pub mod sync;

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::il::Json;
pub use crate::ilcron::Crash;

/// Task statuses that count as open (`OPEN`).
pub const OPEN: [&str; 2] = ["open", "running"];
/// [`OPEN`] plus `parked`.
pub const OPEN_OR_PARKED: [&str; 3] = ["open", "running", "parked"];
/// Dashboard statuses that close an IL D/A item (`CLOSED_DASH`).
pub const CLOSED_DASH: [&str; 2] = ["done", "answered"];
/// The binary's IL id prefix: the default of the script's `prefix` arguments, passed as `Deps::prefix`.
pub const PREFIX: &str = "ar-";
/// How long a real run waits for another run's lock (`LOCK_WAIT_S`).
pub const LOCK_WAIT: Duration = Duration::from_secs(120);
/// The dashboard-db exit code for a version conflict (`CONFLICT`).
pub const CONFLICT: i32 = 3;

static EMPTY: Json = Json::Obj(Vec::new());

/// `it.get("data", {})`.
pub fn data(it: &Json) -> &Json {
    it.get("data").unwrap_or(&EMPTY)
}

/// The string under `key`, `None` when absent or not a string.
pub fn sv<'a>(d: &'a Json, key: &str) -> Option<&'a str> {
    d.get(key).and_then(Json::as_str)
}

/// `d.get(key) in set` for a string set.
pub fn is_in(d: &Json, key: &str, set: &[&str]) -> bool {
    sv(d, key).is_some_and(|s| set.contains(&s))
}

/// `d.get(key)` truthy.
pub fn truthy(d: &Json, key: &str) -> bool {
    d.get(key).is_some_and(Json::truthy)
}

/// `d.get("il") or d.get("task")` as a string: either field keys a task item.
pub fn ref_of(d: &Json) -> Option<&str> {
    if truthy(d, "il") {
        return sv(d, "il");
    }
    sv(d, "task")
}

/// `d.get("il")` as a string: an item's own IL link, the only identity the
/// mirror, the reminder copy and the progress plan read.
// #12294: freeze 2b2096bf06 drops the parent `task` link as identity there (ar-Ta5@1122).
pub fn own_il(d: &Json) -> Option<&str> {
    sv(d, "il")
}

/// `it["id"]` as text.
pub fn id_of(it: &Json) -> String {
    it.get("id").map_or_else(String::new, Json::py_str)
}

/// `it["version"]`.
///
/// # Errors
/// `KeyError` or `TypeError` where the script's arithmetic raises.
pub fn ver_of(it: &Json) -> Result<i64, Crash> {
    match it.get("version") {
        Some(Json::Int(n)) => Ok(*n),
        Some(Json::Bool(b)) => Ok(i64::from(*b)),
        None => Err(Crash::new("KeyError", "'version'")),
        Some(v) => Err(Crash::new(
            "TypeError",
            format!(
                "unsupported operand type(s) for +: '{}' and 'int'",
                crate::ilcron::type_name(v)
            ),
        )),
    }
}

/// A dict built from a ledger list keyed by `id`, as `{t["id"]: t for t in ...}`:
/// first position, last value.
pub struct Live<'a> {
    order: Vec<&'a str>,
    map: HashMap<&'a str, &'a Json>,
}

impl<'a> Live<'a> {
    /// The entries of `list` whose id starts with one of `prefixes`.
    pub fn new(list: &'a [Json], prefixes: &[String]) -> Self {
        let mut order = Vec::new();
        let mut map = HashMap::new();
        for t in list {
            let id = sv(t, "id").unwrap_or("");
            if prefixes.iter().any(|p| id.starts_with(p.as_str())) && map.insert(id, t).is_none() {
                order.push(id);
            }
        }
        Self { order, map }
    }

    /// The task under `id`.
    pub fn get(&self, id: &str) -> Option<&'a Json> {
        self.map.get(id).copied()
    }

    /// Whether `id` is a key.
    pub fn contains(&self, id: &str) -> bool {
        self.map.contains_key(id)
    }

    /// The values in insertion order.
    pub fn values(&self) -> impl Iterator<Item = &'a Json> + '_ {
        self.order.iter().map(|k| self.map[k])
    }
}

/// The live IL tasks of `prefix` (`{t["id"]: t ... if id.startswith(prefix + "T")}`).
pub fn live_tasks<'a>(il: &'a Json, prefix: &str) -> Live<'a> {
    Live::new(il.arr("tasks"), &[format!("{prefix}T")])
}

/// Python `a == b` for JSON values: dicts compare as maps, `1 == 1.0 == True`.
pub fn py_eq(a: &Json, b: &Json) -> bool {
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

/// [`py_eq`] where a missing value is `None`.
pub fn py_eq_opt(a: Option<&Json>, b: Option<&Json>) -> bool {
    py_eq(a.unwrap_or(&Json::Null), b.unwrap_or(&Json::Null))
}

/// `int(v)`.
///
/// # Errors
/// `ValueError` / `TypeError` as `int()` raises.
pub fn py_int(v: &Json) -> Result<i64, Crash> {
    match v {
        Json::Int(n) => Ok(*n),
        Json::Bool(b) => Ok(i64::from(*b)),
        Json::Float(f) if f.is_finite() => Ok(f.trunc() as i64),
        Json::Float(_) => Err(Crash::new(
            "OverflowError",
            "cannot convert float infinity to integer",
        )),
        Json::Str(s) => {
            let clean: String = crate::pystr::strip(s)
                .chars()
                .filter(|c| *c != '_')
                .collect();
            clean.parse::<i64>().map_err(|_| {
                Crash::new(
                    "ValueError",
                    format!(
                        "invalid literal for int() with base 10: {}",
                        crate::pystr::py_repr(s)
                    ),
                )
            })
        }
        other => Err(Crash::new(
            "TypeError",
            format!(
                "int() argument must be a string, a bytes-like object or a real number, not '{}'",
                crate::ilcron::type_name(other)
            ),
        )),
    }
}

/// `s[:n]` in characters.
pub fn cut(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// `iso_epoch(t)`: the three `strptime` forms the ledger writes, as UTC epoch seconds.
pub fn iso_epoch(v: Option<&Json>) -> Option<f64> {
    let s = v?.as_str()?;
    [
        "%Y-%m-%dT%H:%M:%S.%fZ",
        "%Y-%m-%dT%H:%M:%SZ",
        "%Y-%m-%dT%H:%MZ",
    ]
    .iter()
    .find_map(|f| crate::pystrptime::strptime(s, f))
    .map(|(us, _)| us as f64 / 1e6)
}

/// Why: a validation warning on a child's stderr is not a failure.
/// What: `real_error(stderr)`: the non-blank lines that do not start with
/// `warning:`, joined by spaces, cut at 160 characters.
/// Test: `test_warning_is_not_an_error`.
pub fn real_error(stderr: &str) -> String {
    let kept: Vec<&str> = crate::pystr::splitlines(stderr)
        .into_iter()
        .filter(|l| !crate::pystr::strip(l).is_empty() && !l.starts_with("warning:"))
        .collect();
    cut(&kept.join(" "), 160)
}

/// `tempfile.gettempdir()`: `TMPDIR`, `TEMP`, `TMP`, then the usual directories.
fn temp_dir(env: &dyn Fn(&str) -> Option<String>) -> PathBuf {
    let named = ["TMPDIR", "TEMP", "TMP"]
        .iter()
        .filter_map(|k| env(k).filter(|v| !v.is_empty()));
    named
        .chain(["/tmp", "/var/tmp", "/usr/tmp"].map(str::to_owned))
        .map(PathBuf::from)
        .find(|p| p.is_dir())
        .unwrap_or_else(|| PathBuf::from("/tmp"))
}

/// Why: one lock per dashboard store, outside the store and the repo.
/// What: `lock_path(root)`: `<tmp>/il_dashboard_sync-<sha1(realpath(root))[:10]>.lock`.
/// Test: `lock_path_hashes_the_real_store_path`.
pub fn lock_path(root: &str, env: &dyn Fn(&str) -> Option<String>) -> PathBuf {
    let real = crate::lifecycle::pyos::realpath(root);
    let h = crate::sha1::sha1_hex(real.as_bytes());
    temp_dir(env).join(format!("il_dashboard_sync-{}.lock", &h[..10]))
}

/// Why: overlapping runs each listed the dashboard before either created, so one task got two items.
/// What: `acquire(root, wait)`: an exclusive `flock` on [`lock_path`],
/// retried every 200 ms; `Ok(None)` when another run held it for `wait`.
/// The open file holds the lock until it is dropped.
/// Test: `a_held_lock_skips_the_run`.
///
/// # Errors
/// The lock file cannot be opened (the script raises).
pub fn acquire(
    root: &str,
    wait: Duration,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<Option<File>, Crash> {
    let path = lock_path(root, env);
    let f = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| {
            Crash::new(
                "OSError",
                crate::writers::errno_text(&e, &path.to_string_lossy()),
            )
        })?;
    let end = Instant::now() + wait;
    loop {
        // SAFETY: the descriptor is open for the life of `f`; flock touches nothing else.
        if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(Some(f));
        }
        if Instant::now() >= end {
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// `os.path.dirname(os.path.abspath(p))`.
pub(crate) fn parent_abs(p: &Path) -> PathBuf {
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(p)
    };
    abs.parent().map(Path::to_path_buf).unwrap_or_default()
}
