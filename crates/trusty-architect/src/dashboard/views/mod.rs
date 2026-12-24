//! The dashboard's read-only views, slice 1 of the W4b port (#12299).
//!
//! Why: the dashboard server calls each view in process and sends the JSON
//! text Python's `json.dumps` gives for the view's result. These four views
//! read ledgers, inbox files, tmux and project files, and write nothing.
//! What: [`il`] (`dashboard_il.py`: the consolidated Intent Ledger and the
//! fleet cards), [`archctx`] (`dashboard_archctx.py`: the Architect's context
//! band), [`alerts`] (`dashboard_alerts.py`: reminders and messages) and
//! [`projects`] (`dashboard_projects.py`: the Projects nav); slice 2 adds
//! [`viz`] and [`tasks`]; slice 3 adds [`pane`] (`dashboard_pane.py`:
//! `/api/pane`), [`pane_tail`] (`dashboard_pane_tail.py` over
//! `dashboard_mask.py`) and [`activity`] (`dashboard_tasks.activity`); slice 4
//! adds [`briefs`] (`brief_views.py`), [`media`] and [`media_ids`]
//! (`dashboard_media.py`) and [`swr`] (its `SwrCache`); slice 5 adds
//! [`feed`] and [`feed_store`] (`dashboard_feed.py`) and [`board`] and
//! [`board_gh`] (`board_feed.py`), which also write (#12299). Every clock,
//! command runner, registry, home and root is a parameter; nothing here reads
//! the environment or picks a default path. [`ViewsError`] is an exception the
//! Python lets escape (the server answers 500), never one of its fallbacks.
//! Test: `tests/views_parity.rs` (`il_matches_python_goldens`,
//! `archctx_matches_python_goldens`, `alerts_matches_python_goldens`,
//! `projects_matches_python_goldens`, `pane_matches_python_goldens`,
//! `activity_matches_python_goldens`, `briefs_matches_python_goldens`,
//! `media_matches_python_goldens`, `media_ids_matches_python_goldens`,
//! `feed_matches_python_goldens`, `feed_store_matches_python_goldens`,
//! `board_matches_python_goldens`).

pub mod activity;
pub mod alerts;
pub mod archctx;
// #12299: W4b slice 5, board_feed.py.
pub mod board;
pub mod board_gh;
pub(crate) mod brief_scan; // #12717: PR3a-2, `list_briefs` reads `_DATE`
pub mod briefs;
// #12299: W4b slice 5, dashboard_feed.py.
pub mod feed;
mod feed_agents;
mod feed_num;
pub mod feed_store;
pub mod il;
mod il_cards;
pub mod media;
pub mod media_ids;
pub mod pane;
mod pane_mask;
pub mod pane_tail;
mod pane_tail_mask;
mod pane_tail_rules;
pub mod projects;
mod projects_scan;
mod pyre;
pub mod swr;
pub mod tasks;
mod tasks_db;
mod tasks_rows;
mod toml_lite;
pub mod viz;
mod viz_attr;
mod viz_dirs;
mod viz_tokens;

use crate::pyjson_load::{PyInt, PyValue};

/// An exception the Python view does not catch: its class and `str(e)`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{class}: {message}")]
pub struct ViewsError {
    /// `type(e).__name__`.
    pub class: String,
    /// `str(e)`.
    pub message: String,
}

impl ViewsError {
    /// An error of `class` with `message`.
    pub(crate) fn new(class: &str, message: impl Into<String>) -> Self {
        Self {
            class: class.to_owned(),
            message: message.into(),
        }
    }
}

/// A Python dict literal, keys in the given order.
pub(crate) fn dict(pairs: Vec<(&str, PyValue)>) -> PyValue {
    PyValue::Dict(pairs.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
}

/// A Python `str`.
pub(crate) fn text(s: impl Into<String>) -> PyValue {
    PyValue::Str(s.into())
}

/// A Python `int`.
pub(crate) fn int(n: i64) -> PyValue {
    PyValue::Int(PyInt::Small(n))
}

/// `s` as a `str`, or `None`.
pub(crate) fn opt_text(s: Option<&str>) -> PyValue {
    s.map_or(PyValue::Null, text)
}

/// `json.dumps(v)`: default separators, `ensure_ascii=True`.
pub(crate) fn dumps(v: &PyValue) -> String {
    crate::pyval::dumps(v, None, true)
}

/// `v.get(key)` with Python's `AttributeError` when `v` is not a dict.
pub(crate) fn get_attr<'a>(v: &'a PyValue, key: &str) -> Result<Option<&'a PyValue>, ViewsError> {
    match v {
        PyValue::Dict(_) => Ok(crate::pyval::get(v, key)),
        other => Err(ViewsError::new(
            "AttributeError",
            format!(
                "'{}' object has no attribute 'get'",
                crate::pyval::type_name(other)
            ),
        )),
    }
}

/// `x or default`: the value when truthy.
pub(crate) fn truthy_or(v: Option<&PyValue>) -> Option<&PyValue> {
    v.filter(|x| crate::pyval::truthy(x))
}

/// `s[:n]` in code points.
pub(crate) fn cut(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// Why a file read as `json.load(open(path, encoding="utf-8"))` failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LoadFail {
    /// `type(e).__name__`.
    pub(crate) class: &'static str,
    /// `str(e)`.
    pub(crate) message: String,
}

/// The text a text-mode UTF-8 `open(path).read()` returns, or the error.
pub(crate) fn read_text(path: &str) -> Result<String, LoadFail> {
    let bytes = std::fs::read(path).map_err(|e| LoadFail {
        class: crate::writers::os_class(&e),
        message: crate::writers::errno_text(&e, path),
    })?;
    let s = std::str::from_utf8(&bytes).map_err(|e| LoadFail {
        class: "UnicodeDecodeError",
        message: crate::pyjson_file::decode_error(&bytes, &e),
    })?;
    Ok(crate::writers::universal_newlines(s.to_owned()))
}

/// `json.load(open(path, encoding="utf-8"))`.
pub(crate) fn load_json(path: &str) -> Result<PyValue, LoadFail> {
    let t = read_text(path)?;
    crate::pyjson_load::loads(&t).map_err(|e| LoadFail {
        class: "JSONDecodeError",
        message: e.py_str(),
    })
}

/// `isinstance(v, int)`: a Python `int` or `bool`.
pub(crate) fn is_int_like(v: &PyValue) -> bool {
    matches!(v, PyValue::Int(_) | PyValue::Bool(_))
}

/// `v` as a number for comparisons (`bool` is 0 or 1).
pub(crate) fn as_f64(v: &PyValue) -> Option<f64> {
    match v {
        PyValue::Bool(b) => Some(f64::from(u8::from(*b))),
        PyValue::Int(PyInt::Small(n)) => Some(*n as f64),
        PyValue::Int(PyInt::Big(s)) => s.parse().ok(),
        PyValue::Float(f) => Some(*f),
        _ => None,
    }
}

/// Python's `<` / `>` between two values of one comparable kind
/// (`str` with `str`, numbers with numbers); `TypeError` otherwise.
pub(crate) fn py_cmp(a: &PyValue, b: &PyValue) -> Result<std::cmp::Ordering, ViewsError> {
    use crate::pyval::type_name;
    match (a, b) {
        (PyValue::Str(x), PyValue::Str(y)) => Ok(x.cmp(y)),
        (PyValue::Int(x), PyValue::Int(y)) => Ok(crate::pyval::cmp_int(x, y)),
        _ => match (as_f64(a), as_f64(b)) {
            (Some(x), Some(y)) => Ok(x.partial_cmp(&y).unwrap_or(std::cmp::Ordering::Equal)),
            _ => Err(ViewsError::new(
                "TypeError",
                format!(
                    "'<' not supported between instances of '{}' and '{}'",
                    type_name(a),
                    type_name(b)
                ),
            )),
        },
    }
}
