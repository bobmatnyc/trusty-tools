//! `dashboard_il.session_views`: the fleet cards' IL code and current task (#12299).
//!
//! Why: each session card on the fleet page names its ledger code and the
//! task it is on, read from the same rows `GET /api/il` serves.
//! What: [`session_task_view`] picks the current task of one ledger row (the
//! task `session.task` names, else the newest running one, else the oldest
//! open one) and the Architect task id its title cites; [`session_views`]
//! matches card names to rows (exact name, else `tm-<session>` or
//! `tm-<session>-NN`).
//! Test: `il_matches_python_goldens` (the `fleet` cases).

use super::{dict, int, text};
use crate::pyjson_load::PyValue;
use crate::pystr::{is_digit, is_word};
use crate::pyval::get;

fn s<'a>(v: &'a PyValue, key: &str) -> &'a str {
    match get(v, key) {
        Some(PyValue::Str(x)) => x,
        _ => "",
    }
}

/// `_task_num`: the id without its `<code>-` prefix, lower-cased.
fn task_num(tid: &str, code: &str) -> String {
    let t = tid.to_lowercase();
    let prefix = format!("{}-", code.to_lowercase());
    match t.strip_prefix(&prefix) {
        Some(rest) if !code.is_empty() => rest.to_owned(),
        _ => t,
    }
}

/// `AR_ID_RE.search(title)`: `\bar-T[0-9a-z]{2,3}\b`, the first match.
fn ar_id(title: &str) -> Option<String> {
    let c: Vec<char> = title.chars().collect();
    let tag = ['a', 'r', '-', 'T'];
    let id_char = |x: char| x.is_ascii_digit() || x.is_ascii_lowercase();
    for i in 0..c.len() {
        if !c[i..].starts_with(&tag) || (i > 0 && is_word(c[i - 1])) {
            continue;
        }
        for n in [3usize, 2] {
            let end = i + 4 + n;
            if end <= c.len()
                && c[i + 4..end].iter().all(|x| id_char(*x))
                && c.get(end).is_none_or(|x| !is_word(*x))
            {
                return Some(c[i..end].iter().collect());
            }
        }
    }
    None
}

/// `session_task_view(row)`: `{code, task: {id, title, status, ar} | None, more}`.
fn session_task_view(row: &PyValue) -> PyValue {
    let tasks: Vec<&PyValue> = match get(row, "tasks") {
        Some(PyValue::List(l)) => l.iter().filter(|t| !s(t, "id").is_empty()).collect(),
        _ => Vec::new(),
    };
    let code = s(row, "code");
    let named = task_num(s(row, "task"), code);
    let mut pick = None;
    for t in &tasks {
        if !named.is_empty() && task_num(s(t, "id"), code) == named {
            pick = Some(*t);
        }
    }
    if pick.is_none() {
        let running: Vec<&PyValue> = tasks
            .iter()
            .copied()
            .filter(|t| s(t, "status") == "running")
            .collect();
        pick = running.last().copied().or_else(|| tasks.first().copied());
    }
    let task = pick.map_or(PyValue::Null, |p| {
        dict(vec![
            ("id", text(s(p, "id"))),
            ("title", text(s(p, "title"))),
            ("status", text(s(p, "status"))),
            ("ar", text(ar_id(s(p, "title")).unwrap_or_default())),
        ])
    });
    dict(vec![
        ("code", text(code)),
        ("task", task),
        ("more", int(tasks.len().saturating_sub(1) as i64)),
    ])
}

/// `re.fullmatch("tm-" + re.escape(session) + r"(-\d+)?", name)`, both lower-cased.
fn card_matches(session: &str, name: &str) -> bool {
    let Some(rest) = name
        .strip_prefix("tm-")
        .and_then(|r| r.strip_prefix(session))
    else {
        return false;
    };
    match rest.strip_prefix('-') {
        None => rest.is_empty(),
        Some(d) => !d.is_empty() && d.chars().all(is_digit),
    }
}

/// `session_views(agg, names)`: `{card name: session_task_view}` for each
/// name with a ledger row; error rows never match.
pub(crate) fn session_views(agg: &PyValue, names: &[String]) -> PyValue {
    let rows: Vec<&PyValue> = match get(agg, "sessions") {
        Some(PyValue::List(l)) => l
            .iter()
            .filter(|r| !get(r, "error").is_some_and(crate::pyval::truthy))
            .collect(),
        _ => Vec::new(),
    };
    let mut out = Vec::new();
    for n in names {
        let exact = rows.iter().rev().find(|r| s(r, "session") == n);
        let low = n.to_lowercase();
        let r = exact.or_else(|| {
            rows.iter()
                .find(|x| card_matches(&s(x, "session").to_lowercase(), &low))
        });
        if let Some(r) = r {
            out.push((n.clone(), session_task_view(r)));
        }
    }
    PyValue::Dict(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ar_id_needs_word_boundaries_and_backtracks() {
        // The tag is built at run time so no id-shaped literal sits in the source.
        let t = format!("{}-T", "ar");
        assert_eq!(ar_id(&format!("x ({t}01) y")), Some(format!("{t}01")));
        assert_eq!(ar_id(&format!("{t}012")), Some(format!("{t}012")));
        assert_eq!(ar_id(&format!("{t}0123")), None);
        assert_eq!(ar_id(&format!("v{t}01")), None);
        assert_eq!(ar_id(&format!("{t}01_")), None);
        assert_eq!(ar_id(&format!("{t}AB")), None);
    }

    #[test]
    fn card_names_match_tm_prefix_and_number() {
        assert!(card_matches("alpha", "tm-alpha"));
        assert!(card_matches("alpha", "tm-alpha-02"));
        assert!(!card_matches("alpha", "tm-alpha-"));
        assert!(!card_matches("alpha", "tm-alphax"));
        assert!(!card_matches("alpha", "alpha"));
    }
}
