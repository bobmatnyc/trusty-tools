//! The goal attribution of `dashboard_viz.py`: which sessions a project
//! has and which goal they serve.
//!
//! Why: the Visualize view breaks tokens out by goal, but the token file
//! names only directories; the mapping is inferred from session names and
//! the goal documents, never recorded.
//! What: [`bodies`] (`_bodies`), [`session_goal`], [`project_sessions`],
//! [`owner_sessions`], [`goal_of`] and [`attribute`] (the allowlisted
//! projects); [`DirRow`] is one `{name, goal, sessions, basis}` row.
//! Test: `viz_matches_python_goldens` (tests/views_parity.rs).
// #12299: W4b slice 2.

use serde_json::{Map, Value};

use super::ViewsError;
use super::viz_dirs::enc;
use crate::pystr::{is_digit, is_word, strip};
use crate::tasks::track::item_fields::py_str_value;

/// `dict(d["data"], id=d["id"])`: a session or goal document's body.
pub(crate) type Body = Map<String, Value>;

/// One attribution row: `{name, goal, sessions, basis}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DirRow {
    pub(crate) name: String,
    pub(crate) goal: String,
    pub(crate) sessions: Vec<String>,
    pub(crate) basis: String,
}

/// The dashboard store the views read (`store.list_docs(coll)`).
pub trait DocStore: Send + Sync {
    /// The collection's documents (`{id, version, data}`), in store order.
    ///
    /// # Errors
    /// The collection is missing or unreadable; the views read it as empty.
    fn list_docs(&self, coll: &str) -> Result<Vec<Value>, String>;
}

/// `_bodies(store, coll)`: `[]` when the store fails or any document has
/// no object `data` or no `id` (Python's comprehension raised).
pub(crate) fn bodies(store: &dyn DocStore, coll: &str) -> Vec<Body> {
    let Ok(docs) = store.list_docs(coll) else {
        return Vec::new();
    };
    docs.iter()
        .map(|d| {
            let mut b = d.get("data")?.as_object()?.clone();
            b.insert("id".into(), d.get("id")?.clone());
            Some(b)
        })
        .collect::<Option<Vec<_>>>()
        .unwrap_or_default()
}

fn is_str(v: Option<&Value>, s: &str) -> bool {
    v.and_then(Value::as_str) == Some(s)
}

fn truthy(v: Option<&Value>) -> Option<&Value> {
    v.filter(|x| crate::tasks::track::events::is_truthy(x))
}

/// `[0-9a-km-np-z]`.
fn b34(c: char) -> bool {
    c.is_ascii_digit() || (c.is_ascii_lowercase() && c != 'l' && c != 'o')
}

/// `GOAL_ID.match(text)` (`^(G[0-9a-km-np-z]{2})\b`).
fn goal_id(text: &str) -> Option<String> {
    let c: Vec<char> = text.chars().take(4).collect();
    (c.len() >= 3 && c[0] == 'G' && b34(c[1]) && b34(c[2]) && c.get(3).is_none_or(|x| !is_word(*x)))
        .then(|| c[..3].iter().collect())
}

/// `name in container`: list membership, substring, or dict key.
fn contains(container: &Value, name: &str) -> Result<bool, ViewsError> {
    match container {
        Value::Array(a) => Ok(a.iter().any(|x| x.as_str() == Some(name))),
        Value::String(s) => Ok(s.contains(name)),
        Value::Object(o) => Ok(o.contains_key(name)),
        other => Err(ViewsError::new(
            "TypeError",
            format!(
                "argument of type '{}' is not iterable",
                match other {
                    Value::Bool(_) => "bool",
                    Value::Number(n) if n.is_f64() => "float",
                    _ => "int",
                }
            ),
        )),
    }
}

/// Why: `session_goal(name, sessions, goals)`, a session's goal key.
/// What: its document's goal id, else the goal text; else the first live
/// goal (by rank, an int, else 99) that lists the session; else `""`.
/// Test: `viz_matches_python_goldens`.
///
/// # Errors
/// A goal's `sessions` is a number (Python's `TypeError`).
pub(crate) fn session_goal(
    name: &str,
    sessions: &[Body],
    goals: &[Body],
) -> Result<String, ViewsError> {
    for s in sessions {
        if is_str(s.get("name"), name) {
            let text = truthy(s.get("goal")).map(py_str_value).unwrap_or_default();
            let text = strip(&text);
            if let Some(g) = goal_id(text) {
                return Ok(g);
            }
            if !text.is_empty() {
                return Ok(text.to_owned());
            }
        }
    }
    let rank = |g: &Body| match g.get("rank") {
        Some(Value::Bool(b)) => i64::from(*b),
        Some(Value::Number(n)) if !n.is_f64() => n.as_i64().unwrap_or(i64::MAX),
        _ => 99,
    };
    let mut ordered: Vec<&Body> = goals.iter().collect();
    ordered.sort_by_key(|g| rank(g));
    for g in ordered {
        if is_str(g.get("lifecycle"), "removed") {
            continue;
        }
        if let Some(c) = truthy(g.get("sessions"))
            && contains(c, name)?
        {
            return Ok(g.get("id").map(py_str_value).unwrap_or_default());
        }
    }
    Ok(String::new())
}

/// `re.sub(r"^tm-", "", name)`.
fn no_tm(name: &str) -> &str {
    name.strip_prefix("tm-").unwrap_or(name)
}

/// `_stem(name)`: no `tm-` and no trailing `-<two digits>`.
fn stem(name: &str) -> String {
    let s = no_tm(name);
    let c: Vec<char> = s.chars().collect();
    let n = c.len();
    if n >= 3 && c[n - 3] == '-' && is_digit(c[n - 2]) && is_digit(c[n - 1]) {
        return c[..n - 3].iter().collect();
    }
    s.to_owned()
}

/// `_name_rule(name)`: no `tm-` and no trailing `-<digits>`.
pub(crate) fn name_rule(name: &str) -> String {
    let s = no_tm(name);
    let c: Vec<char> = s.chars().collect();
    let digits = c.iter().rev().take_while(|x| is_digit(**x)).count();
    let n = c.len();
    if digits > 0 && n > digits && c[n - digits - 1] == '-' {
        return c[..n - digits - 1].iter().collect();
    }
    s.to_owned()
}

/// `[\w-]`.
fn word_or_dash(c: char) -> bool {
    is_word(c) || c == '-'
}

/// `_token_in(text, token)`: `token` in `text`, not inside a `[\w-]` run.
fn token_in(text: &str, token: &str) -> bool {
    let t: Vec<char> = text.to_lowercase().chars().collect();
    let k: Vec<char> = token.to_lowercase().chars().collect();
    (0..=t.len().saturating_sub(k.len())).any(|i| {
        t.len() >= k.len()
            && t[i..i + k.len()] == k[..]
            && (i == 0 || !word_or_dash(t[i - 1]))
            && t.get(i + k.len()).is_none_or(|c| !word_or_dash(*c))
    })
}

/// A session document's `name` when truthy: a `str`, or Python's
/// `TypeError` from `re.sub` on anything else.
fn name_of(s: &Body) -> Result<Option<&str>, ViewsError> {
    match truthy(s.get("name")) {
        None => Ok(None),
        Some(Value::String(n)) => Ok(Some(n)),
        Some(other) => Err(ViewsError::new(
            "TypeError",
            format!(
                "expected string or bytes-like object, got '{}'",
                match other {
                    Value::Bool(_) => "bool",
                    Value::Number(n) if n.is_f64() => "float",
                    Value::Number(_) => "int",
                    Value::Array(_) => "list",
                    _ => "dict",
                }
            ),
        )),
    }
}

/// Why: `project_sessions(project, sessions)`.
/// What: the sessions whose name stem is the project; else those whose
/// `project` text names it as a whole token. The basis says which.
/// Test: `viz_matches_python_goldens`.
///
/// # Errors
/// A session name that is not a string.
pub(crate) fn project_sessions(
    project: &str,
    sessions: &[Body],
) -> Result<(Vec<String>, &'static str), ViewsError> {
    let want = project.to_lowercase();
    let mut by_stem = Vec::new();
    for s in sessions {
        if let Some(n) = name_of(s)?
            && stem(n) == want
        {
            by_stem.push(n.to_owned());
        }
    }
    if !by_stem.is_empty() {
        return Ok((by_stem, "session name"));
    }
    let mut out = Vec::new();
    for s in sessions {
        if let Some(n) = name_of(s)? {
            let text = truthy(s.get("project"))
                .map(py_str_value)
                .unwrap_or_default();
            if token_in(&text, project) {
                out.push(n.to_owned());
            }
        }
    }
    Ok((out, "session project text"))
}

/// `_goal_of(names, sessions, goals)`: the goal most of `names` serve
/// (ties: the first in sorted order); `""` for none.
pub(crate) fn goal_of(
    names: &[String],
    sessions: &[Body],
    goals: &[Body],
) -> Result<String, ViewsError> {
    let mut votes: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    for n in names {
        let g = session_goal(n, sessions, goals)?;
        if !g.is_empty() {
            *votes.entry(g).or_insert(0) += 1;
        }
    }
    let best = votes.values().copied().max().unwrap_or(0);
    Ok(votes
        .into_iter()
        .find(|(_, v)| *v == best)
        .map(|(g, _)| g)
        .unwrap_or_default())
}

/// `([\w.-]+)/<repo>(?![\w-])`, case-insensitive: group 1 of the first match.
fn owner_before(text: &str, repo: &str) -> Option<String> {
    let t: Vec<char> = text.chars().collect();
    let low: Vec<char> = text.to_lowercase().chars().collect();
    let r: Vec<char> = repo.to_lowercase().chars().collect();
    if low.len() != t.len() {
        return None;
    }
    let run = |c: char| is_word(c) || c == '.' || c == '-';
    let mut i = 0;
    while i < t.len() {
        if !run(t[i]) {
            i += 1;
            continue;
        }
        let start = i;
        while i < t.len() && run(t[i]) {
            i += 1;
        }
        let at = i + 1;
        if t.get(i) == Some(&'/')
            && low.get(at..at + r.len()) == Some(&r[..])
            && t.get(at + r.len()).is_none_or(|c| !word_or_dash(*c))
        {
            return Some(t[start..i].iter().collect());
        }
    }
    None
}

/// Why: `_owner_sessions(owner, repo, alias, sessions)`.
/// What: [`project_sessions`] by repo (else by alias when the repo finds
/// none), minus sessions whose project text names the repo under a
/// different owner.
/// Test: `viz_matches_python_goldens`.
///
/// # Errors
/// As [`project_sessions`].
pub(crate) fn owner_sessions(
    owner: Option<&str>,
    repo: &str,
    alias: &str,
    sessions: &[Body],
) -> Result<Vec<String>, ViewsError> {
    let (mut names, _) = project_sessions(repo, sessions)?;
    if !alias.is_empty() && alias.to_lowercase() != repo.to_lowercase() {
        let (more, _) = project_sessions(alias, sessions)?;
        if !more.is_empty() && names.is_empty() {
            names = more;
        }
    }
    let owner = owner.filter(|o| !o.is_empty()).map(str::to_lowercase);
    Ok(names
        .into_iter()
        .filter(|n| {
            let text = sessions
                .iter()
                .find(|s| is_str(s.get("name"), n))
                .and_then(|s| truthy(s.get("project")))
                .map(py_str_value)
                .unwrap_or_default();
            match (owner_before(&text, repo), &owner) {
                (Some(m), Some(o)) => m.to_lowercase() == *o,
                _ => true,
            }
        })
        .collect())
}

/// Why: `attribute(projects, sessions, goals)`: one row per allowlisted
/// project, keyed by its encoded root (a repeated key keeps its place).
/// What: the sessions by [`project_sessions`], the goal most of them serve;
/// the `architect` project with no goal falls back to the Architect session.
/// Test: `viz_matches_python_goldens`.
///
/// # Errors
/// As [`session_goal`] and [`project_sessions`].
pub(crate) fn attribute(
    projects: &[(String, String)],
    sessions: &[Body],
    goals: &[Body],
    architect_session: &str,
) -> Result<Vec<(String, DirRow)>, ViewsError> {
    let mut out: Vec<(String, DirRow)> = Vec::new();
    for (name, root) in projects {
        let (mut names, mut basis) = project_sessions(name, sessions)?;
        let mut goal = goal_of(&names, sessions, goals)?;
        if name == "architect" && goal.is_empty() {
            names = vec![architect_session.to_owned()];
            basis = "this repo is the Architect's";
            goal = String::new();
        }
        names.sort();
        let row = DirRow {
            name: name.clone(),
            goal,
            basis: if names.is_empty() {
                "no session found"
            } else {
                basis
            }
            .to_owned(),
            sessions: names,
        };
        let key = enc(root);
        match out.iter_mut().find(|(k, _)| *k == key) {
            Some(slot) => slot.1 = row,
            None => out.push((key, row)),
        }
    }
    Ok(out)
}
