//! The checks over local files, the task database and the ledger sync.
//!
//! Why: each reads one thing another part of the system must keep fresh.
//! What: `check_tasks_db`, `check_sync`, `check_hooks`, `check_inbox`,
//! `check_factory`, `check_events` and `check_ledger_spec` of the script, with
//! their failure texts. SQLite goes through the crate's `sqlite3` command
//! reader, whose error text [`sqlite_text`] cuts down to SQLite's own
//! message, the text Python's `sqlite3.Error` carries. `ledger_spec` runs the
//! checkout's `scripts/ledger_spec_check.py`, as the script does: the guards
//! are Python by ruling, and the crate's port of the checker is not wired.
//! Test: `runtime_selftest_recordings_replay_clean_against_the_port` and
//! `tests/runtime_selftest_checks.rs`.

use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use super::child::{argv, dash_items, head, ledger, run, sync as run_sync};
use super::poller::mtime;
use super::{Cx, DEFAULT_INTERVAL, Verdict};
use crate::ilcron::Crash;
use crate::ilsync::{id_of, plan::plan_items};
use crate::inbox::cursor::{Inbox, Message};
use crate::profiles::odict::as_str;
use crate::pyjson_load::{PyValue, loads};
use crate::pystr::{splitlines, strip};
use crate::pystrptime::strptime;
use crate::pyval::{truthy, type_name};
use crate::tasks::track::track_events::{query, recent_real};

/// `MAX_AGE` of an unread MCP message.
const MCP_AGE_S: f64 = 30.0 * 60.0;
/// The age at which the newest message is old.
const MSG_AGE_S: f64 = 15.0 * 60.0;

/// Why: the script prints `sqlite3.Error`, which is SQLite's message alone; the
/// command adds a label, and its wording changed between 3.51.0 and 3.53.4.
/// What: SQLite's own message out of the command's first error line: without
/// `Error: in prepare, ` or `Error: stepping, ` (3.51.0), `Parse error in 9th
/// command line argument: ` or `Error in 9th command line argument: ` (3.54.1),
/// `unable to open database "<path>": ` and the trailing ` (<code>)`. Any
/// other text is kept.
/// Test: `sqlite_errors_read_as_the_python_module_words_them`,
/// `both_sqlite3_wordings_give_the_same_failure_line`.
fn sqlite_text(e: &str) -> String {
    let first = e.lines().next().unwrap_or_default();
    let msg = if let Some((_, msg)) = first.split_once("th command line argument: ") {
        msg
    } else if let Some((_, msg)) = first.split_once("Error: ") {
        msg.strip_prefix("in prepare, ")
            .or_else(|| msg.strip_prefix("stepping, "))
            .unwrap_or(msg)
    } else {
        return e.to_owned();
    };
    let msg = match msg.strip_prefix("unable to open database \"") {
        Some(rest) => rest.split_once("\": ").map_or(msg, |(_, why)| why),
        None => msg,
    };
    let code = msg.rsplit_once(" (").filter(|(_, c)| {
        c.strip_suffix(')')
            .is_some_and(|c| !c.is_empty() && c.bytes().all(|b| b.is_ascii_digit()))
    });
    code.map_or(msg, |(text, _)| text).to_owned()
}

/// `check_tasks_db(c)`: the newest message is under 15 minutes old.
pub(super) fn tasks_db(cx: &Cx<'_>) -> Verdict {
    let rows = match query(&cx.tasks_db, "select quote(max(ts)) from msgs") {
        Ok(rows) => rows,
        Err(e) => return Ok(Some(format!("tasks_db: {}", sqlite_text(&e)))),
    };
    let ts = rows.first().and_then(|r| r.first()).map(String::as_str);
    let age = match ts {
        Some("NULL") => None,
        Some(t) => match t.parse::<f64>() {
            Ok(t) => Some(cx.now - t),
            Err(_) => {
                let kind = if t.starts_with('\'') { "str" } else { "bytes" };
                return Err(Crash::new(
                    "TypeError",
                    format!("unsupported operand type(s) for -: 'float' and '{kind}'"),
                ));
            }
        },
        None => return Err(Crash::new("ValueError", "sqlite3 returned no row")),
    };
    Ok(match age {
        None => Some("tasks_db: newest message none, over 15 min".to_owned()),
        Some(a) if a > MSG_AGE_S => Some(format!(
            "tasks_db: newest message {}s old, over 15 min",
            a as i64
        )),
        Some(_) => None,
    })
}

/// `check_sync(c)`: a dry run of the ledger sync plans nothing.
pub(super) fn sync(cx: &Cx<'_>) -> Verdict {
    let r = run_sync(cx, &["--dry-run"])?;
    if r.code != 0 {
        let err = head(&r.stderr, 100);
        return Ok(Some(format!("sync: dry-run failed: {err}")));
    }
    let last = splitlines(strip(&r.stdout)).last().copied().unwrap_or("");
    if last.contains("would_create=0 would_close=0") {
        return Ok(None);
    }
    let last: String = last.chars().take(100).collect();
    Ok(Some(format!("sync: second run is not a no-op: {last}")))
}

/// `os.access(path, os.X_OK)`.
fn executable(path: &Path) -> bool {
    std::ffi::CString::new(path.as_os_str().as_bytes())
        // SAFETY: `c` is a NUL-terminated string that outlives the call.
        .is_ok_and(|c| unsafe { libc::access(c.as_ptr(), libc::X_OK) } == 0)
}

/// `check_hooks(c)`: both commit hooks are installed and executable.
pub(super) fn hooks(cx: &Cx<'_>) -> Verdict {
    let dir = cx.o.checkout.join(".git").join("hooks");
    let bad: Vec<&str> = ["commit-msg", "post-commit"]
        .into_iter()
        .filter(|h| !executable(&dir.join(h)))
        .collect();
    Ok((!bad.is_empty()).then(|| format!("hooks: not installed/executable: {}", bad.join(", "))))
}

/// `pm_cursor._age(m, now)`: 0 for a missing or bad `ts`.
fn age(m: &Message, now: f64) -> f64 {
    as_str(m.field("ts"))
        .and_then(|ts| strptime(ts, "%Y-%m-%dT%H:%M:%SZ"))
        .map_or(0.0, |(us, _)| now - us as f64 / 1e6)
}

/// The open IL questions and actions with no dashboard item.
fn untwinned(cx: &Cx<'_>) -> Result<Vec<String>, Crash> {
    let il = ledger(cx)?;
    let items = dash_items(cx)?;
    // Only `creates` is read, and the archive decides only `closes`.
    let (creates, _) = plan_items(&il, &items, &mut |_: &str| None, cx.o.prefix, cx.now)?;
    Ok(creates.iter().take(5).map(id_of).collect())
}

/// `check_inbox(c)`: no MCP message unread for 30 minutes, and a dashboard
/// item for every open IL question and action.
pub(super) fn inbox(cx: &Cx<'_>) -> Verdict {
    let mut bad = Vec::new();
    let inbox = Inbox::locate(cx.o.env, Some(cx.o.checkout))
        .ok_or_else(|| Crash::new("FileNotFoundError", "no inbox"))?;
    let old: Vec<Message> = inbox
        .unread(false)
        .into_iter()
        .filter(|m| m.is_mcp() && age(m, cx.now) > MCP_AGE_S)
        .collect();
    if let Some(first) = old.first() {
        bad.push(format!(
            "{} unread MCP message(s) over 30 min (oldest {})",
            old.len(),
            first.id
        ));
    }
    match untwinned(cx) {
        Ok(ids) if ids.is_empty() => {}
        Ok(ids) => bad.push(format!(
            "IL D/A without a dashboard twin: {}",
            ids.join(", ")
        )),
        Err(e) => bad.push(format!("twin check {e}")),
    }
    Ok((!bad.is_empty()).then(|| format!("inbox: {}", bad.join("; "))))
}

/// `", ".join(late)` for what `overdue` holds.
fn joined(late: &PyValue) -> Result<String, Crash> {
    let parts: Vec<String> = match late {
        PyValue::Str(s) => s.chars().map(String::from).collect(),
        PyValue::Dict(d) => d.iter().map(|(k, _)| k.clone()).collect(),
        PyValue::List(l) => l
            .iter()
            .enumerate()
            .map(|(i, v)| match v {
                PyValue::Str(s) => Ok(s.clone()),
                v => Err(Crash::new(
                    "TypeError",
                    format!(
                        "sequence item {i}: expected str instance, {} found",
                        type_name(v)
                    ),
                )),
            })
            .collect::<Result<_, _>>()?,
        _ => return Err(Crash::new("TypeError", "can only join an iterable")),
    };
    Ok(parts.join(", "))
}

/// `check_factory(c)`: the poller's factory step ran lately and lists
/// nothing overdue.
pub(super) fn factory(cx: &Cx<'_>) -> Verdict {
    let path = cx.inbox.join("factory-check.json");
    let Ok(written) = mtime(&path) else {
        let line =
            "factory: inbox/factory-check.json missing (the poller's factory check never ran)";
        return Ok(Some(line.to_owned()));
    };
    let age = cx.now - written;
    if age > (2 * DEFAULT_INTERVAL) as f64 {
        let line = format!("factory: last factory check {}s ago", age as i64);
        return Ok(Some(line));
    }
    let text = crate::writers::read_text(&path).ok();
    let Some(doc) = text.and_then(|t| loads(&t).ok()) else {
        return Ok(Some("factory: factory-check.json unreadable".to_owned()));
    };
    if !matches!(doc, PyValue::Dict(_)) {
        let what = format!("'{}' object has no attribute 'get'", type_name(&doc));
        return Err(Crash::new("AttributeError", what));
    }
    match crate::pyval::get(&doc, "overdue").filter(|v| truthy(v)) {
        Some(late) => Ok(Some(format!(
            "factory: overdue past 2 cycles: {}",
            joined(late)?
        ))),
        None => Ok(None),
    }
}

/// `check_events(c)`: a real, stamped event in the last 24 hours.
pub(super) fn events(cx: &Cx<'_>) -> Verdict {
    Ok(match recent_real(&cx.tasks_db, cx.now) {
        Err(e) => Some(format!(
            "events: tasks.db events table unreadable: {}",
            sqlite_text(&e)
        )),
        Ok(0) => Some("events: no real stamped event (commit, PR, CI) in the last 24 h".to_owned()),
        Ok(_) => None,
    })
}

/// `check_ledger_spec(c)`: every ledger invariant has a passing drift guard.
pub(super) fn ledger_spec(cx: &Cx<'_>) -> Verdict {
    let script = cx.o.checkout.join("scripts").join("ledger_spec_check.py");
    let cmd = argv(
        std::slice::from_ref(&cx.o.commands.python),
        &["-I", &script.to_string_lossy()],
    );
    let r = match run(cx, &cmd, &[], None, cx.o.limits.guards) {
        Ok(r) => r,
        Err(e) if e.class == "TimeoutExpired" => {
            return Ok(Some(format!(
                "ledger_spec: guards did not finish in {} s",
                cx.o.limits.guards.as_secs()
            )));
        }
        Err(e) => return Err(e),
    };
    if r.code == 0 {
        return Ok(None);
    }
    let bad: Vec<&str> = splitlines(&r.stdout)
        .into_iter()
        .filter(|l| (l.starts_with("L-") && !l.ends_with(" ok")) || l.starts_with("STALE"))
        .map(|l| l.split(':').next().unwrap_or(l))
        .collect();
    let err = head(&r.stderr, 100);
    Ok(Some(match (bad.is_empty(), err.is_empty()) {
        (false, _) => format!("ledger_spec: {}", bad.join(", ")),
        (true, false) => format!("ledger_spec: {err}"),
        (true, true) => "ledger_spec: check failed".to_owned(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sqlite_errors_read_as_the_python_module_words_them() {
        let shell = "sqlite3 exited with exit status: 1: ";
        for (line, want) in [
            (
                "Error: unable to open database \"/a/tasks.db\": unable to open database file",
                "unable to open database file",
            ),
            (
                "Error: in prepare, no such table: msgs\n  select 1",
                "no such table: msgs",
            ),
            (
                "Error: in prepare, file is not a database (26)",
                "file is not a database",
            ),
            ("Error: stepping, integer overflow", "integer overflow"),
            (
                "Parse error in 9th command line argument: no such table: msgs\n  select 1",
                "no such table: msgs",
            ),
            (
                "Parse error in 9th command line argument: file is not a database (26)",
                "file is not a database",
            ),
            (
                "Error in 9th command line argument: integer overflow",
                "integer overflow",
            ),
        ] {
            assert_eq!(sqlite_text(&format!("{shell}{line}")), want);
        }
        assert_eq!(sqlite_text("sqlite3 timed out"), "sqlite3 timed out");
    }
}
