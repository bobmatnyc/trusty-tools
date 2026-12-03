//! `dashboard_archctx.py`: the Architect's context band on the Live page (#12299).
//!
//! Why: the poller skips the Architect's own session, so its context comes
//! from the measurement the self-clear cycle uses ([`crate::self_ctx`]).
//! What: [`architect_ctx`] answers `{ctx_k, approach_k, bar_k, tasks}`:
//! `ctx_k` is the last assistant usage of the newest interactive transcript
//! under `projects_dir/<encoded root>` in thousands; `approach_k`/`bar_k`
//! come from `<root>/local/il-schedule.json` `thresholds` (the Architect's
//! own `architect_bar_ctx` wins); `tasks` are the Architect's open and
//! running ledger tasks. Each source that cannot be read leaves its field
//! null or empty, as the Python does.
//! Test: `archctx_matches_python_goldens` (`tests/views_parity.rs`).

use super::{ViewsError, cut, dict, dumps, get_attr, load_json, text, truthy_or};
use crate::lifecycle::pyos::join_all;
use crate::pyjson_load::{PyInt, PyValue};
use crate::pyval::{get, py_str};

const TASK_MAX: usize = 60;
const TITLE_MAX: usize = 80;

/// `_k(n)`: `round(n / 1000, 1)` for a positive number, else `None`.
fn k(n: Option<&PyValue>) -> PyValue {
    let v = match n {
        Some(PyValue::Bool(b)) => f64::from(u8::from(*b)),
        Some(PyValue::Int(PyInt::Small(i))) => *i as f64,
        Some(PyValue::Int(PyInt::Big(s))) => s.parse().unwrap_or(0.0),
        Some(PyValue::Float(f)) => *f,
        _ => return PyValue::Null,
    };
    if v > 0.0 { k_of(v) } else { PyValue::Null }
}

fn k_of(v: f64) -> PyValue {
    let r = format!("{:.1}", v / 1000.0).parse().unwrap_or(v / 1000.0);
    PyValue::Float(r)
}

/// `architect_tasks(root)`: the open and running tasks of the Architect's
/// ledger, state `open` for both; `[]` when the ledger cannot be read.
///
/// # Errors
/// A truthy `tasks` that is not iterable (`TypeError` in the Python).
fn architect_tasks(root: &str) -> Result<Vec<PyValue>, ViewsError> {
    let path = join_all(root, &["local", "il", ".trusty-mpm", "datg", "state.json"]);
    let Ok(doc) = load_json(&path) else {
        return Ok(Vec::new());
    };
    let Ok(rows) = get_attr(&doc, "tasks") else {
        return Ok(Vec::new());
    };
    let rows: &[PyValue] = match truthy_or(rows) {
        None => &[],
        Some(PyValue::List(l)) => l,
        // Iterating a dict or str yields keys or characters, never task dicts.
        Some(PyValue::Dict(_) | PyValue::Str(_)) => &[],
        Some(other) => {
            return Err(ViewsError::new(
                "TypeError",
                format!(
                    "'{}' object is not iterable",
                    crate::pyval::type_name(other)
                ),
            ));
        }
    };
    let mut out = Vec::new();
    for t in rows {
        let live =
            matches!(get(t, "status"), Some(PyValue::Str(s)) if s == "open" || s == "running");
        if !matches!(t, PyValue::Dict(_)) || !live {
            continue;
        }
        let str_or = |key: &str| truthy_or(get(t, key)).map(py_str).unwrap_or_default();
        let title = crate::pystr::collapse_space(&str_or("title"));
        out.push(dict(vec![
            ("id", text(str_or("id"))),
            ("title", text(cut(&title, TITLE_MAX))),
            ("state", text("open")),
        ]));
    }
    out.truncate(TASK_MAX);
    Ok(out)
}

/// The thresholds of `il-schedule.json`: `(approach_k, bar_k)`, or `None`
/// when the Python's `try` block raised before assigning.
fn thresholds(root: &str) -> Option<(PyValue, PyValue)> {
    let doc = load_json(&join_all(root, &["local", "il-schedule.json"])).ok()?;
    let empty = PyValue::Dict(Vec::new());
    let th = truthy_or(get_attr(&doc, "thresholds").ok()?).unwrap_or(&empty);
    let mut out = (
        k(get_attr(th, "approach_ctx").ok()?),
        k(get_attr(th, "bar_ctx").ok()?),
    );
    // `isinstance(ab, int) and ab > 0`: a bool is an int here.
    let ab = match get(th, "architect_bar_ctx") {
        Some(PyValue::Int(PyInt::Small(n))) if *n > 0 => Some(*n),
        Some(PyValue::Bool(true)) => Some(1),
        _ => None,
    };
    if let Some(ab) = ab {
        // #12299: `ab * 9 // 10` without the i64 overflow of `ab * 9`.
        let approach = ab / 10 * 9 + ab % 10 * 9 / 10;
        out = (k(Some(&super::int(approach))), k(Some(&super::int(ab))));
    }
    Some(out)
}

/// `architect_ctx(projects_dir, root)` as JSON text.
///
/// # Errors
/// The Architect's ledger holds a `tasks` value the Python cannot iterate;
/// the Python raises out of the harness build there.
pub fn architect_ctx(projects_dir: &str, root: Option<&str>) -> Result<String, ViewsError> {
    let mut ctx_k = PyValue::Null;
    let (mut approach_k, mut bar_k) = (PyValue::Null, PyValue::Null);
    let mut tasks = Vec::new();
    if let Some(root) = root.filter(|r| !r.is_empty()) {
        tasks = architect_tasks(root)?;
        if let Some((a, b)) = thresholds(root) {
            (approach_k, bar_k) = (a, b);
        }
        // A measurement failure leaves ctx_k null (unknown), as the Python's `except Exception`.
        let dir = crate::self_ctx::transcript_dir_for(std::path::Path::new(projects_dir), root);
        if let Ok(Some(n)) = crate::self_ctx::self_ctx_tokens(&dir) {
            ctx_k = if n > 0 { k_of(n as f64) } else { PyValue::Null };
        }
    }
    let out = dict(vec![
        ("ctx_k", ctx_k),
        ("approach_k", approach_k),
        ("bar_k", bar_k),
        ("tasks", PyValue::List(tasks)),
    ]);
    Ok(dumps(&out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn k_rounds_to_one_decimal_and_drops_non_positive() {
        assert_eq!(k(Some(&super::super::int(12_345))), PyValue::Float(12.3));
        assert_eq!(k(Some(&super::super::int(0))), PyValue::Null);
        assert_eq!(k(Some(&PyValue::Bool(true))), PyValue::Float(0.0));
        assert_eq!(k(Some(&text("9"))), PyValue::Null);
    }

    #[test]
    fn thresholds_scale_a_huge_architect_bar_without_overflow() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("local")).unwrap();
        let doc = format!(
            "{{\"thresholds\": {{\"approach_ctx\": 1, \"bar_ctx\": 2, \"architect_bar_ctx\": {}}}}}",
            i64::MAX
        );
        std::fs::write(dir.path().join("local/il-schedule.json"), doc).unwrap();
        let root = dir.path().to_str().unwrap();
        // Python: 9223372036854775807 * 9 // 10 == 8301034833169298226.
        let want = (
            k(Some(&super::super::int(8_301_034_833_169_298_226))),
            k(Some(&super::super::int(i64::MAX))),
        );
        assert_eq!(thresholds(root), Some(want));
    }
}
