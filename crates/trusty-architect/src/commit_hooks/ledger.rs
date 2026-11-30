//! `il_task_dates`: the live and archived creation dates of a task id.
//!
//! Why: a bare id cycles, so `id@MMDD` names one task; the hook checks the
//! date against the Intent Ledger and stamps a bare id with it.
//! What: [`il_task_dates`] reads `<il_dir>/state.json` and
//! `<il_dir>/archive.jsonl` as the script does. `known` is false when the
//! state cannot be read or the id's prefix is not this ledger's code.
//! Known gap: a state or archive row that is not a JSON object is skipped
//! where the script raises.
//! Test: `commit_msg_matches_python_goldens`.
// #12282: the W2b commit hooks port.

use std::path::Path;

use super::refs::mmdd;
use crate::pyjson_load::{PyValue, loads};
use crate::pyval::{get, py_str, truthy};

/// `(known, live date, archived dates newest first)`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct TaskDates {
    pub(crate) known: bool,
    pub(crate) live: Option<String>,
    pub(crate) archived: Vec<String>,
}

fn created_mmdd(v: Option<&PyValue>) -> Option<String> {
    let s = v.filter(|v| truthy(v)).map(py_str).unwrap_or_default();
    mmdd(&s)
}

fn read(path: &Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    Some(crate::writers::universal_newlines(
        String::from_utf8_lossy(&bytes).into_owned(),
    ))
}

/// `il_task_dates(tid, il_dir)`.
pub(crate) fn il_task_dates(tid: &str, il_dir: &Path) -> TaskDates {
    let Some(st) = read(&il_dir.join("state.json")).and_then(|t| loads(&t).ok()) else {
        return TaskDates::default();
    };
    if !matches!(st, PyValue::Dict(_)) {
        return TaskDates::default();
    }
    let code = get(&st, "code").map_or_else(|| "\0".to_owned(), py_str);
    if !tid.starts_with(&format!("{code}-")) {
        return TaskDates::default();
    }
    let tasks = match get(&st, "tasks") {
        Some(PyValue::List(l)) => l.as_slice(),
        _ => &[],
    };
    let live = tasks
        .iter()
        .find(|t| matches!(get(t, "id"), Some(PyValue::Str(s)) if s == tid))
        .and_then(|t| created_mmdd(get(t, "created")));
    let mut archived = Vec::new();
    for line in read(&il_dir.join("archive.jsonl"))
        .unwrap_or_default()
        .split_inclusive('\n')
    {
        let Ok(r) = loads(line) else { continue };
        let item = get(&r, "item").filter(|i| truthy(i));
        let is_task = matches!(get(&r, "kind"), Some(PyValue::Str(k)) if k == "T");
        let same = item
            .and_then(|i| get(i, "id"))
            .is_some_and(|i| matches!(i, PyValue::Str(s) if s == tid));
        if let (true, true, Some(d)) = (
            is_task,
            same,
            item.and_then(|i| created_mmdd(get(i, "created"))),
        ) {
            archived.push(d);
        }
    }
    archived.reverse();
    TaskDates {
        known: true,
        live,
        archived,
    }
}

/// `<code>-T5n` with the ledger's `code`, or `ab-T12` when the state has none.
pub(crate) fn example_id(il_dir: &Path) -> String {
    let st = read(&il_dir.join("state.json")).and_then(|t| loads(&t).ok());
    match st.as_ref().and_then(|s| get(s, "code")) {
        Some(PyValue::Str(c)) if !c.is_empty() => format!("{c}-T5n"),
        _ => "ab-T12".to_owned(),
    }
}
