//! `dashboard_tasks.activity`: the LLM-message activity of dashboard task
//! items, the `data.movement.messages` chip.
//!
//! Why: the dashboard server (`annotate_messages`) calls this for every
//! open task item with a movement; it reads the same `msgs` table as the
//! Tasks view.
//! What: [`activity`] runs one grouped read-only query over the last seven
//! days and sums, per item, the groups whose PM task id or Architect column
//! is one of the item's ids. The database path and the clock reading are
//! parameters.
//! Test: `activity_matches_python_goldens` (tests/views_parity.rs).
// #12299: W4b slice 3.

use std::collections::BTreeSet;
use std::path::Path;

use serde_json::Value;

use super::pane::utc_seconds;
use super::tasks_db::{lit, query, real, text_col};
use super::{ViewsError, dict, dumps, text};
use crate::pyjson_load::{PyInt, PyValue};

/// One `(task_id, col)` group of the last seven days.
struct Group {
    pm: Option<String>,
    col: Option<String>,
    n24: i128,
    n7: i128,
    tokens: i128,
    last: f64,
}

/// An integer column as Python's `int` (SQLite integers fit `i64`).
fn int(v: &Value) -> i128 {
    v.as_i64().map_or(0, i128::from)
}

/// A Python `int` of any size.
fn py_int(n: i128) -> PyValue {
    i64::try_from(n).map_or_else(
        |_| PyValue::Int(PyInt::Big(n.to_string())),
        |s| PyValue::Int(PyInt::Small(s)),
    )
}

/// `sqlite3.connect(db)` refusing a path it cannot open, as Python words it.
fn open_error(e: ViewsError) -> ViewsError {
    if e.class == "OperationalError" && e.message.starts_with("unable to open database") {
        return ViewsError::new("OperationalError", "unable to open database file");
    }
    e
}

/// Why: `activity(items, now, db)`, the per-item message counts the
/// dashboard's movement chip shows.
/// What: `{}` when `db` does not exist; else, for each item in order with at
/// least one message in seven days, `{n_24h, n_7d, tokens_7d, ids, last_at}`
/// (`ids` sorted, `last_at` the newest message as `%Y-%m-%dT%H:%M:%SZ`).
/// Test: `activity_matches_python_goldens`.
///
/// # Errors
/// What Python's `sqlite3` raises: an unopenable path, a corrupt file, a
/// missing table or column.
pub fn activity(
    items: &[(String, BTreeSet<String>)],
    now: f64,
    db: &Path,
) -> Result<String, ViewsError> {
    if !db.exists() {
        return Ok("{}".to_owned());
    }
    let sql = format!(
        "SELECT task_id AS c0, col AS c1, sum(ts >= {}) AS c2, count(*) AS c3, sum(out_tokens) AS c4, quote(max(ts)) AS c5 FROM msgs WHERE ts >= {} GROUP BY task_id, col",
        lit(now - 86400.0),
        lit(now - 7.0 * 86400.0)
    );
    let groups: Vec<Group> = query(db, &sql)
        .map_err(open_error)?
        .iter()
        .map(|r| {
            let at = |i: usize| r.get(i).unwrap_or(&Value::Null);
            Group {
                pm: text_col(at(0)),
                col: text_col(at(1)),
                n24: int(at(2)),
                n7: int(at(3)),
                tokens: int(at(4)),
                last: real(at(5)).unwrap_or(0.0),
            }
        })
        .collect();
    let mut out = Vec::new();
    for (item, ids) in items {
        let (mut n24, mut n7, mut tok, mut last) = (0i128, 0i128, 0i128, 0f64);
        let hit = |s: &Option<String>| s.as_ref().is_some_and(|x| ids.contains(x));
        for g in groups.iter().filter(|g| hit(&g.pm) || hit(&g.col)) {
            n24 += g.n24;
            n7 += g.n7;
            tok += g.tokens;
            last = last.max(g.last);
        }
        if n7 != 0 {
            out.push((
                item.clone(),
                dict(vec![
                    ("n_24h", py_int(n24)),
                    ("n_7d", py_int(n7)),
                    ("tokens_7d", py_int(tok)),
                    (
                        "ids",
                        PyValue::List(ids.iter().cloned().map(text).collect()),
                    ),
                    ("last_at", text(utc_seconds(last)?)),
                ]),
            ));
        }
    }
    Ok(dumps(&PyValue::Dict(out)))
}
