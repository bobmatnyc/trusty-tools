//! `build_waits.py`: the stage chain and the wait of each Pipeline row.
//!
//! Why: the owner asked to see what each PR waits on, so the delays show.
//! What: [`annotate`] adds `chain` (the stages a PR passes through, with a
//! synthetic Fix chip after a failed CI or review stage), `wait` (derived
//! from the current stage, then overridden by an open dashboard item or an
//! owner `waiting_on` row that names the PR) and `also` (every other source
//! naming it, at most six). [`summarize`] counts the waits per kind.
//! Test: `build_pipeline_matches_python_goldens`, `text_rules_match_python_re`.
// #12284: the W2d build port.

use super::pipeline::Row;
use super::stages::Stage;
use super::text::{classify, names_pr};
use super::{BuildRig, PyValue, dict, g, int, list, num, s_or_empty, st, str_or};
use crate::pyval::{py_str, truthy};

pub(crate) const KINDS: [&str; 7] = ["owner", "ci", "review", "pin", "fix", "merge", "other"];
const NOT_AVAILABLE: [&str; 2] = [
    "live check: no source records one",
    "install on a host: no source records one",
];

fn label(key: &str) -> &'static str {
    match key {
        "opened" => "Build",
        "ci" => "CI",
        "review" => "Critic",
        "pin" => "Pin",
        "merged" => "Merge",
        "release" => "Release",
        "deployed" => "Install",
        _ => "",
    }
}

/// One open dashboard D, B or A item (`build_context` `items`).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ExtItem {
    pub(crate) id: String,
    pub(crate) title: String,
    pub(crate) text: String,
    pub(crate) created: Option<f64>,
}

/// One `waiting_on` row of a ledger session.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct WaitingOn {
    pub(crate) who: PyValue,
    pub(crate) what: String,
    pub(crate) since: Option<f64>,
}

/// One ledger session (`build_context` `sessions`).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ExtSession {
    pub(crate) session: String,
    pub(crate) repo: String,
    pub(crate) waiting_on: Vec<WaitingOn>,
    pub(crate) owed: Vec<PyValue>,
}

/// The `build_context.read` result.
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct Ext {
    pub(crate) items: Vec<ExtItem>,
    pub(crate) sessions: Vec<ExtSession>,
    pub(crate) unavailable: Vec<String>,
}

/// One wait (`{kind, on, source, since}`, plus `wait_s` and `level` once chosen).
#[derive(Debug, Clone)]
pub(crate) struct Wait {
    kind: String,
    on: String,
    source: String,
    since: Option<f64>,
    timed: bool,
    pub(crate) wait_s: Option<i64>,
    level: Option<&'static str>,
}

impl Wait {
    fn new(kind: &str, on: String, source: String, since: Option<f64>) -> Self {
        Self {
            kind: kind.to_owned(),
            on,
            source,
            since,
            timed: false,
            wait_s: None,
            level: None,
        }
    }

    fn value(&self) -> PyValue {
        let mut pairs = vec![
            ("kind", st(&self.kind)),
            ("on", st(&self.on)),
            ("source", st(&self.source)),
            ("since", num(self.since)),
        ];
        if self.timed {
            pairs.push(("wait_s", int(self.wait_s)));
            pairs.push(("level", self.level.map_or(PyValue::Null, st)));
        }
        dict(pairs)
    }
}

/// A row with its chain, wait and `also` list.
#[derive(Debug, Clone)]
pub(crate) struct Annotated {
    pub(crate) row: Row,
    chain: Vec<PyValue>,
    pub(crate) wait: Option<Wait>,
    also: Vec<Wait>,
}

impl Annotated {
    /// The row dict with `chain`, `wait` and `also` appended.
    pub(crate) fn value(&self) -> PyValue {
        self.row.value(vec![
            ("chain", PyValue::List(self.chain.clone())),
            (
                "wait",
                self.wait.as_ref().map_or(PyValue::Null, Wait::value),
            ),
            (
                "also",
                PyValue::List(self.also.iter().map(Wait::value).collect()),
            ),
        ])
    }
}

/// `level(wait_s, amber, red)`.
fn level(wait_s: Option<i64>) -> Option<&'static str> {
    use super::pipeline::{AMBER_S, RED_S};
    wait_s.map(|w| {
        if w >= RED_S {
            "red"
        } else if w >= AMBER_S {
            "amber"
        } else {
            "ok"
        }
    })
}

fn unfinished_checks(pr: &PyValue) -> Vec<String> {
    let mut out = Vec::new();
    for c in list(g(pr, "statusCheckRollup")) {
        if s_or_empty(g(c, "__typename")) == "StatusContext" {
            if s_or_empty(g(c, "state")) == "PENDING" {
                out.push(str_or(g(c, "context"), "status"));
            }
        } else if s_or_empty(g(c, "status")) != "COMPLETED" {
            out.push(str_or(g(c, "name"), "check"));
        }
    }
    out
}

fn failing_checks(pr: &PyValue) -> Vec<String> {
    const BAD: [&str; 5] = [
        "FAILURE",
        "TIMED_OUT",
        "CANCELLED",
        "ACTION_REQUIRED",
        "STARTUP_FAILURE",
    ];
    list(g(pr, "statusCheckRollup"))
        .iter()
        .filter(|c| {
            BAD.contains(&s_or_empty(g(c, "conclusion")))
                || matches!(s_or_empty(g(c, "state")), "FAILURE" | "ERROR")
        })
        .map(|c| {
            let name = g(c, "name");
            if truthy(name) {
                py_str(name)
            } else {
                str_or(g(c, "context"), "check")
            }
        })
        .collect()
}

/// `derive(row, pr, cur)`: `(kind, on, source)` of the current stage's wait.
fn derive(pr: &PyValue, cur: &Stage) -> (&'static str, String, &'static str) {
    let (k, s) = (cur.key, cur.state);
    match (k, s) {
        ("ci", "failed") => {
            let f = failing_checks(pr);
            let names = if f.is_empty() {
                "a check".to_owned()
            } else {
                f[..f.len().min(3)].join(", ")
            };
            (
                "fix",
                format!("author fix: CI failed ({names})"),
                "PR checks",
            )
        }
        ("ci", _) => {
            let n = unfinished_checks(pr);
            let mut on = if n.is_empty() {
                "checks".to_owned()
            } else {
                let mut t = n[..n.len().min(3)].join(", ");
                if n.len() > 3 {
                    t.push_str(&format!(" +{}", n.len() - 3));
                }
                t
            };
            if let Some(w) = cur.where_.as_deref().filter(|w| !w.is_empty()) {
                on.push_str(&format!(" ({w})"));
            }
            ("ci", format!("CI run: {on}"), "PR checks")
        }
        ("review", "failed") => {
            let note = if cur.note.is_empty() {
                "review requested changes"
            } else {
                &cur.note
            };
            (
                "fix",
                format!("author fix: {note}"),
                "GitHub review or critic line",
            )
        }
        ("review", _) => (
            "review",
            "critic or reviewer: no review or critic record".to_owned(),
            "GitHub reviews, critic lines",
        ),
        ("pin", _) => (
            "pin",
            "Architect pin: no pin line".to_owned(),
            "pin lines (IL acts, mcp messages)",
        ),
        ("merged", _) => {
            let ms = g(pr, "mergeStateStatus");
            let tail = if truthy(ms) {
                format!(" (GitHub says {})", py_str(ms))
            } else {
                String::new()
            };
            ("merge", format!("merge{tail}"), "PR merge state")
        }
        _ => {
            let kind = if matches!(s, "running" | "queued") {
                "ci"
            } else {
                "other"
            };
            let lab = if label(k).is_empty() {
                k.to_owned()
            } else {
                label(k).to_lowercase()
            };
            let note = if cur.note.is_empty() {
                String::new()
            } else {
                format!(" ({})", cur.note)
            };
            (
                kind,
                format!("{lab} run{note}"),
                "Actions runs on the merge commit",
            )
        }
    }
}

/// `chain(row)`: the chips of the stages this PR passes through.
fn chain(row: &Row) -> Vec<PyValue> {
    let mut out = Vec::new();
    let mut seen_cur = false;
    for s in row.stages.iter().filter(|s| s.state != "none") {
        let is_cur = Some(s.key) == row.current;
        let review_gh = s.note.contains("on GitHub") || s.note.contains("changes requested by");
        let lab = if s.key == "review" && review_gh {
            "Review"
        } else {
            label(s.key)
        };
        out.push(dict(vec![
            ("key", st(s.key)),
            ("label", st(lab)),
            ("state", st(s.state)),
            ("current", PyValue::Bool(is_cur && s.state != "failed")),
            ("future", PyValue::Bool(seen_cur && !is_cur)),
            ("duration_s", int(s.duration_s)),
            ("note", st(&s.note)),
        ]));
        if is_cur {
            seen_cur = true;
            if s.state == "failed" {
                out.push(dict(vec![
                    ("key", st("fix")),
                    ("label", st("Fix")),
                    ("state", st("waiting")),
                    ("current", PyValue::Bool(true)),
                    ("future", PyValue::Bool(false)),
                    ("duration_s", PyValue::Null),
                    ("note", st(&format!("the author fixes: {}", s.note))),
                ]));
            }
        }
    }
    out
}

fn earlier(a: Option<f64>, b: &Option<Wait>) -> bool {
    b.as_ref()
        .is_none_or(|w| a.unwrap_or(0.0) < w.since.unwrap_or(0.0))
}

/// `annotate(now, row, pr, ext, unique, AMBER_S, RED_S)`.
pub(crate) fn annotate(
    now: f64,
    row: Row,
    pr: &PyValue,
    ext: Option<&Ext>,
    unique: bool,
    rig: &BuildRig,
) -> Annotated {
    let chips = chain(&row);
    let cur = row.stages.iter().find(|s| Some(s.key) == row.current);
    let mut wait = cur.map(|c| {
        let (kind, on, source) = derive(pr, c);
        let since = match row.wait_s {
            Some(w) => Some(now - w as f64),
            None => row.waiting_since,
        };
        Wait::new(kind, on, source.to_owned(), since)
    });
    let (repo, n) = (row.repo.as_str(), row.number);
    let mut also = Vec::new();
    let mut owner: Option<Wait> = None;
    let empty = Ext::default();
    let ext = ext.unwrap_or(&empty);
    for it in &ext.items {
        if names_pr(&it.text, repo, n, unique) && earlier(it.created, &owner) {
            let title: String = it.title.chars().take(70).collect();
            let on = format!("{}: {} {title}", rig.owner_label, it.id);
            owner = Some(Wait::new(
                "owner",
                on,
                format!("dashboard {}", it.id),
                it.created,
            ));
        }
    }
    let mut il_owner: Option<Wait> = None;
    for s in &ext.sessions {
        let bare = unique || s.repo == repo.to_lowercase();
        for w in &s.waiting_on {
            if !names_pr(&w.what, repo, n, bare) {
                continue;
            }
            let is_owner = matches!(&w.who, PyValue::Str(x) if x == "owner");
            let kind = if is_owner { "owner" } else { classify(&w.what) };
            let e = Wait::new(
                kind,
                format!("{}: {}", py_str(&w.who), w.what),
                format!("IL waiting_on {}", s.session),
                w.since,
            );
            if is_owner && earlier(e.since, &il_owner) {
                if let Some(prev) = il_owner.take() {
                    also.push(prev);
                }
                il_owner = Some(e);
            } else {
                also.push(e);
            }
        }
        for o in &s.owed {
            let text: Vec<String> = ["check", "expect", "ref"]
                .iter()
                .map(|x| str_or(g(o, x), ""))
                .collect();
            if names_pr(&text.join(" "), repo, n, bare) {
                let on = format!(
                    "owed: {} = {}",
                    py_str(g(o, "check")),
                    py_str(g(o, "expect"))
                );
                also.push(Wait::new(
                    "other",
                    on,
                    format!("IL owed {}", s.session),
                    None,
                ));
            }
        }
    }
    if let Some(chosen) = owner.or(il_owner) {
        if let Some(w) = wait.take() {
            also.insert(0, w);
        }
        wait = Some(chosen);
    }
    if let Some(w) = wait.as_mut() {
        w.timed = true;
        w.wait_s = w.since.filter(|s| *s != 0.0).map(|s| (now - s) as i64);
        w.level = level(w.wait_s);
    }
    also.truncate(6);
    Annotated {
        row,
        chain: chips,
        wait,
        also,
    }
}

/// `summarize(rows, unavailable)`.
pub(crate) fn summarize(rows: &[Annotated], unavailable: &[String]) -> PyValue {
    let mut counts = [0i64; 7];
    for r in rows {
        if let Some(i) = r
            .wait
            .as_ref()
            .and_then(|w| KINDS.iter().position(|k| *k == w.kind))
        {
            counts[i] += 1;
        }
    }
    let total = counts.iter().sum();
    let mut un: Vec<PyValue> = unavailable.iter().map(|u| st(u)).collect();
    un.extend(NOT_AVAILABLE.iter().map(|u| st(u)));
    dict(vec![
        (
            "counts",
            dict(
                KINDS
                    .iter()
                    .zip(counts)
                    .map(|(k, c)| (*k, int(Some(c))))
                    .collect(),
            ),
        ),
        ("total", int(Some(total))),
        ("unavailable", PyValue::List(un)),
    ])
}
