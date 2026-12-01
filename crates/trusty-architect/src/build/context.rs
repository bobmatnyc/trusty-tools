//! `build_context.py`: the owner and Intent Ledger waits joined to the PRs.
//!
//! Why: the Pipeline view names what each PR waits on; the owner's open
//! dashboard items and each ledger's `waiting_on` and `owed` rows are those
//! sources. Read-only.
//! What: [`read`] takes the dashboard's `sessions` and `items` documents and
//! the ledger metas (`dashboard_il.discover`, which the caller runs: it is
//! outside this slice) and returns the [`Ext`] the waits read, with one
//! `unavailable` line per source that could not be read.
//! Known gap: a `site` that is not a dict reads as `{}` and a ledger whose
//! top level or `session` is not a dict reads as empty, where the script
//! raises.
//! Test: `build_context_matches_python_goldens`.
// #12284: the W2d build port.

use std::collections::HashMap;
use std::path::Path;

use super::waits::{Ext, ExtItem, ExtSession, WaitingOn};
use super::{PyValue, dict, g, iso_epoch, list, num, s_of, s_or_empty, st, str_or};
use crate::pyjson_file::{LoadError, read_text};
use crate::pyjson_load::loads;
use crate::pyval::py_str;

const OWNER_KINDS: [&str; 4] = ["decision", "question", "blocker", "action"];

/// One ledger state file `dashboard_il.discover` found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Meta {
    pub(crate) session: String,
    pub(crate) state_path: String,
}

/// A store document: its id and its data dict.
pub(crate) type Doc = (String, PyValue);

fn text_of(d: &PyValue) -> String {
    ["title", "summary", "detail", "task", "il"]
        .iter()
        .filter_map(|k| match g(d, k) {
            v @ (PyValue::Str(_) | PyValue::Int(_) | PyValue::Bool(_)) => Some(py_str(v)),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn load_session(path: &str) -> Result<PyValue, String> {
    let text = read_text(Path::new(path)).map_err(|e| match e {
        LoadError::NotFound(s) | LoadError::Other(s) => s,
    })?;
    let v = loads(&text).map_err(|e| e.py_str())?;
    Ok(g(&v, "session").clone())
}

/// `build_context.read(store, architect_il, projects, il_schedule, now)` over
/// the read results: `sessions` and `items` documents and the ledger metas.
pub(crate) fn read(
    sessions: Result<Vec<Doc>, String>,
    items: Result<Vec<Doc>, String>,
    metas: Result<Vec<Meta>, String>,
) -> Ext {
    let mut out = Ext::default();
    let mut origin: HashMap<String, String> = HashMap::new();
    match sessions {
        Ok(docs) => {
            for (_, d) in &docs {
                let o = g(g(d, "site"), "origin");
                let o = if crate::pyval::truthy(o) {
                    o
                } else {
                    &PyValue::Str(String::new())
                };
                if let (Some(name), Some(o)) =
                    (s_of(g(d, "name")).filter(|n| !n.is_empty()), s_of(o))
                {
                    origin.insert(name.to_owned(), o.to_lowercase());
                }
            }
        }
        Err(e) => out.unavailable.push(format!("dashboard sessions: {e}")),
    }
    match items {
        Ok(docs) => {
            for (id, d) in &docs {
                let wanted = s_or_empty(g(d, "status")) == "open"
                    && OWNER_KINDS.contains(&s_or_empty(g(d, "kind")))
                    && matches!(id.chars().next(), Some('D' | 'B' | 'A'));
                if wanted {
                    out.items.push(ExtItem {
                        id: id.clone(),
                        title: str_or(g(d, "title"), ""),
                        text: text_of(d),
                        created: iso_epoch(g(d, "created")),
                    });
                }
            }
        }
        Err(e) => out.unavailable.push(format!("dashboard D/A items: {e}")),
    }
    let metas = metas.unwrap_or_else(|e| {
        out.unavailable.push(format!("IL ledgers: {e}"));
        Vec::new()
    });
    for m in metas {
        let ses = match load_session(&m.state_path) {
            Ok(s) => s,
            Err(e) => {
                out.unavailable
                    .push(format!("IL ledger {}: {e}", m.session));
                continue;
            }
        };
        let waiting_on = list(g(&ses, "waiting_on"))
            .iter()
            .filter(|w| matches!(w, PyValue::Dict(_)))
            .map(|w| WaitingOn {
                who: g(w, "who").clone(),
                what: str_or(g(w, "what"), ""),
                since: iso_epoch(g(w, "since")),
            })
            .collect();
        let owed = list(g(&ses, "owed"))
            .iter()
            .filter(|o| matches!(o, PyValue::Dict(_)))
            .cloned()
            .collect();
        let repo = origin.get(&m.session).cloned().unwrap_or_default();
        out.sessions.push(ExtSession {
            session: m.session,
            repo,
            waiting_on,
            owed,
        });
    }
    out
}

impl Ext {
    /// The `{items, sessions, unavailable}` dict.
    pub(crate) fn value(&self) -> PyValue {
        let items = self
            .items
            .iter()
            .map(|i| {
                dict(vec![
                    ("id", st(&i.id)),
                    ("title", st(&i.title)),
                    ("text", st(&i.text)),
                    ("created", num(i.created)),
                ])
            })
            .collect();
        let sessions = self
            .sessions
            .iter()
            .map(|s| {
                let w = s
                    .waiting_on
                    .iter()
                    .map(|w| {
                        dict(vec![
                            ("who", w.who.clone()),
                            ("what", st(&w.what)),
                            ("since", num(w.since)),
                        ])
                    })
                    .collect();
                dict(vec![
                    ("session", st(&s.session)),
                    ("repo", st(&s.repo)),
                    ("waiting_on", PyValue::List(w)),
                    ("owed", PyValue::List(s.owed.clone())),
                ])
            })
            .collect();
        dict(vec![
            ("items", PyValue::List(items)),
            ("sessions", PyValue::List(sessions)),
            (
                "unavailable",
                PyValue::List(self.unavailable.iter().map(|u| st(u)).collect()),
            ),
        ])
    }

    /// The [`Ext`] a `{items, sessions, unavailable}` dict holds.
    pub(crate) fn from_value(v: &PyValue) -> Self {
        let f = |x: &PyValue| super::as_f64(x);
        Self {
            items: list(g(v, "items"))
                .iter()
                .map(|i| ExtItem {
                    id: py_str(g(i, "id")),
                    title: s_or_empty(g(i, "title")).to_owned(),
                    text: s_or_empty(g(i, "text")).to_owned(),
                    created: f(g(i, "created")),
                })
                .collect(),
            sessions: list(g(v, "sessions"))
                .iter()
                .map(|s| ExtSession {
                    session: py_str(g(s, "session")),
                    repo: s_or_empty(g(s, "repo")).to_owned(),
                    waiting_on: list(g(s, "waiting_on"))
                        .iter()
                        .map(|w| WaitingOn {
                            who: g(w, "who").clone(),
                            what: s_or_empty(g(w, "what")).to_owned(),
                            since: f(g(w, "since")),
                        })
                        .collect(),
                    owed: list(g(s, "owed")).to_vec(),
                })
                .collect(),
            unavailable: list(g(v, "unavailable")).iter().map(py_str).collect(),
        }
    }
}
