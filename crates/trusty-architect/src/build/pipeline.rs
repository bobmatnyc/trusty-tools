//! `build_pipeline.py`: the per-PR stage rows, stale PRs, holdups and binaries.
//!
//! Why: see the module doc of [`super`]; every field has one source and one
//! fixed rule, as the script's docstring states.
//! What: [`pipeline`] dedupes the repos, binds pin and critic events to PRs
//! ([`pr_events`]), builds one row per open PR ([`one_pr`]), sends a PR idle
//! past [`STALE_S`] to `stale`, annotates each row ([`super::waits`]) and sorts.
//! Test: `build_pipeline_matches_python_goldens`, `runner_where_rules`.
// #12284: the W2d build port.

use std::collections::{HashMap, HashSet};

use super::stages::{Stage, ci_stage, jobs_of, login, merge_stage, review_stage, wf_stage, wheres};
use super::text::{deploy_wf, has_critic, has_pin, pr_numbers, release_wf, verdict};
use super::waits::{Ext, annotate, summarize};
use super::{
    BuildRig, PyValue, as_f64, as_i64, dict, g, int, list, num, s_or_empty, st, str_or, ts_of,
};
use crate::pyval::{py_str, truthy};

pub(crate) const AMBER_S: i64 = 3600;
pub(crate) const RED_S: i64 = 6 * 3600;
pub(crate) const STALE_S: f64 = 14.0 * 86400.0;
const OPEN_STATES: [&str; 4] = ["running", "queued", "waiting", "failed"];

/// One PR row before [`annotate`] adds `chain`, `wait` and `also`.
#[derive(Debug, Clone)]
pub(crate) struct Row {
    pub(crate) head: Vec<(&'static str, PyValue)>,
    pub(crate) repo: String,
    pub(crate) number: i64,
    pub(crate) created: Option<f64>,
    pub(crate) stages: Vec<Stage>,
    pub(crate) current: Option<&'static str>,
    pub(crate) waiting_since: Option<f64>,
    pub(crate) wait_s: Option<i64>,
    pub(crate) level: Option<&'static str>,
}

/// Events bound to one PR: the newest pin time and critic verdict.
#[derive(Debug, Clone, Default)]
pub(crate) struct PrEv {
    pub(crate) pin: Option<f64>,
    pub(crate) critic: Option<(f64, String)>,
}

/// `pr_events`: pin and critic events bound to `(repo, number)`.
pub(crate) fn pr_events(
    events: &[PyValue],
    inflight: &[(String, i64)],
) -> HashMap<(String, i64), PrEv> {
    let mut owners: HashMap<i64, Vec<&str>> = HashMap::new();
    for (repo, n) in inflight {
        owners.entry(*n).or_default().push(repo);
    }
    let mut sorted: Vec<&PyValue> = events.iter().collect();
    sorted.sort_by(|a, b| {
        as_f64(g(a, "ts"))
            .unwrap_or(0.0)
            .total_cmp(&as_f64(g(b, "ts")).unwrap_or(0.0))
    });
    let mut out: HashMap<(String, i64), PrEv> = HashMap::new();
    for e in sorted {
        let text = s_or_empty(g(e, "text"));
        let ts = as_f64(g(e, "ts")).unwrap_or(0.0);
        let pin = has_pin(text);
        let crit = if has_critic(text) {
            verdict(text)
        } else {
            None
        };
        if !pin && crit.is_none() {
            continue;
        }
        for n in pr_numbers(text) {
            let Some(repos) = owners.get(&n).filter(|r| r.len() == 1) else {
                continue;
            };
            let slot = out.entry((repos[0].to_owned(), n)).or_default();
            if pin {
                slot.pin = Some(ts);
            }
            if let Some(v) = &crit {
                slot.critic = Some((ts, v.clone()));
            }
        }
    }
    out
}

/// `one_pr`: the stages of one PR and its current stage and wait.
pub(crate) fn one_pr(
    now: f64,
    (repo, number): (&str, i64),
    pr: &PyValue,
    runs: &[PyValue],
    jobs: &PyValue,
    ev: &PrEv,
    rig: &BuildRig,
) -> Row {
    let (created, merged) = (ts_of(g(pr, "createdAt")), ts_of(g(pr, "mergedAt")));
    let open = s_or_empty(g(pr, "state")) == "OPEN";
    let mut opened = Stage::new("opened", "done", &format!("by {}", str_or(login(pr), "?")))
        .timed(created, created, now);
    opened.duration_s = None; // opening is an instant: the view shows its age
    let mut st_ = vec![
        opened,
        ci_stage(pr, jobs, runs, now, rig),
        review_stage(pr, ev, open, now),
    ];
    st_.push(match ev.pin.filter(|p| *p != 0.0) {
        Some(p) => Stage::new("pin", "done", "pinned").timed(Some(p), Some(p), now),
        None => Stage::new(
            "pin",
            if open { "waiting" } else { "none" },
            "no pin record",
        ),
    });
    st_.push(merge_stage(pr, merged, now));
    let is_merged = merged.is_some_and(|m| m != 0.0);
    for (key, pat) in [
        ("release", release_wf as fn(&str) -> bool),
        ("deployed", deploy_wf),
    ] {
        st_.push(if is_merged {
            wf_stage(key, pat, pr, runs, jobs, now, rig)
        } else {
            Stage::new(key, "none", "not merged")
        });
    }
    let (mut cur, mut since) = (None, created);
    for s in &st_ {
        if OPEN_STATES.contains(&s.state) {
            cur = Some(s);
            break;
        }
        if let (true, Some(e)) = (s.state == "done", s.end.filter(|e| *e != 0.0)) {
            since = Some(since.unwrap_or(0.0).max(e));
        }
    }
    let since_t = since.filter(|s| *s != 0.0);
    let wait = match (cur, since_t) {
        (Some(c), Some(s)) => {
            let from = if c.key == "ci" {
                c.start.filter(|a| *a != 0.0).unwrap_or(s)
            } else {
                s
            };
            Some((now - from) as i64)
        }
        _ => None,
    };
    let release_cur = cur.is_some_and(|c| matches!(c.key, "release" | "deployed"));
    let level = match wait {
        Some(w) if open || release_cur => Some(if w >= RED_S {
            "red"
        } else if w >= AMBER_S {
            "amber"
        } else {
            "ok"
        }),
        _ => None,
    };
    let head = vec![
        ("repo", st(repo)),
        ("number", int(Some(number))),
        ("title", g(pr, "title").clone()),
        ("url", g(pr, "url").clone()),
        ("state", g(pr, "state").clone()),
        ("draft", PyValue::Bool(truthy(g(pr, "isDraft")))),
        ("author", login(pr).clone()),
        ("branch", g(pr, "headRefName").clone()),
        ("created", num(created)),
        ("merged", num(merged)),
    ];
    let key = cur.map(|c| c.key);
    Row {
        head,
        repo: repo.to_owned(),
        number,
        created,
        current: key,
        waiting_since: key.and(since),
        wait_s: key.and(wait),
        level: key.and(level),
        stages: st_,
    }
}

impl Row {
    /// The row as the script's dict (keys in its insertion order).
    pub(crate) fn value(&self, tail: Vec<(&'static str, PyValue)>) -> PyValue {
        let mut pairs = self.head.clone();
        pairs.push((
            "stages",
            PyValue::List(self.stages.iter().map(Stage::value).collect()),
        ));
        pairs.push(("current", self.current.map_or(PyValue::Null, st)));
        pairs.push(("waiting_since", num(self.waiting_since)));
        pairs.push(("wait_s", int(self.wait_s)));
        pairs.push(("level", self.level.map_or(PyValue::Null, st)));
        pairs.extend(tail);
        dict(pairs)
    }
}

/// `binaries(now, since, rows, None)`: release-like runs and releases per repo.
fn binaries(since: f64, rows: &[&PyValue], rig: &BuildRig) -> PyValue {
    let mut out: Vec<(f64, PyValue)> = Vec::new();
    for row in rows {
        let (repo, runs, extra) = (list(row)[0].clone(), list(&list(row)[1]), &list(row)[3]);
        let rs: Vec<&PyValue> = runs
            .iter()
            .filter(|r| {
                release_wf(s_or_empty(g(r, "workflowName")))
                    && ts_of(g(r, "createdAt")).unwrap_or(0.0) >= since
            })
            .collect();
        let rel = g(extra, "releases");
        let rel = if truthy(rel) {
            rel.clone()
        } else {
            PyValue::List(Vec::new())
        };
        if rs.is_empty() && list(&rel).is_empty() {
            continue;
        }
        let mut newest = 0.0f64;
        let items: Vec<PyValue> = rs
            .iter()
            .map(|r| {
                let started = g(r, "startedAt");
                let a = ts_of(if truthy(started) {
                    started
                } else {
                    g(r, "createdAt")
                });
                let b = if s_or_empty(g(r, "status")) == "completed" {
                    ts_of(g(r, "updatedAt"))
                } else {
                    None
                };
                newest = newest.max(a.unwrap_or(0.0));
                let jobs: Vec<&PyValue> = jobs_of(g(extra, "jobs"), r).iter().collect();
                let dur = match (a.filter(|a| *a != 0.0), b.filter(|b| *b != 0.0)) {
                    (Some(a), Some(b)) => Some((b - a) as i64),
                    _ => None,
                };
                dict(vec![
                    ("id", st(&py_str(g(r, "databaseId")))),
                    ("name", g(r, "workflowName").clone()),
                    ("status", g(r, "status").clone()),
                    ("conclusion", g(r, "conclusion").clone()),
                    ("start", num(a)),
                    ("duration_s", int(dur)),
                    ("where", st(&wheres(&jobs, rig))),
                    ("url", g(r, "url").clone()),
                    (
                        "sha",
                        st(&s_or_empty(g(r, "headSha"))
                            .chars()
                            .take(8)
                            .collect::<String>()),
                    ),
                    ("branch", g(r, "headBranch").clone()),
                ])
            })
            .collect();
        out.push((
            newest,
            dict(vec![
                ("repo", repo),
                ("runs", PyValue::List(items)),
                ("releases", rel),
            ]),
        ));
    }
    out.sort_by(|a, b| b.0.total_cmp(&a.0));
    PyValue::List(out.into_iter().map(|(_, v)| v).collect())
}

/// `pipeline(now, since, rows, events, ext)`; `rows` items are
/// `[repo, runs, prs, extra]` lists.
pub(crate) fn pipeline(
    now: f64,
    since: f64,
    rows: &[PyValue],
    events: &[PyValue],
    ext: Option<&Ext>,
    rig: &BuildRig,
) -> PyValue {
    let mut seen = HashSet::new();
    let rows: Vec<&PyValue> = rows
        .iter()
        .filter(|r| list(r).len() == 4 && seen.insert(s_or_empty(&list(r)[0]).to_lowercase()))
        .collect();
    let mut inflight: Vec<(String, i64)> = Vec::new();
    for r in &rows {
        let repo = s_or_empty(&list(r)[0]);
        for p in list(&list(r)[2]) {
            if let (Some(n), "OPEN") = (as_i64(g(p, "number")), s_or_empty(g(p, "state"))) {
                inflight.push((repo.to_owned(), n));
            }
        }
    }
    let ev = pr_events(events, &inflight);
    let mut owners: HashMap<i64, usize> = HashMap::new();
    for (_, n) in &inflight {
        *owners.entry(*n).or_default() += 1;
    }
    let (mut prs_out, mut stale) = (Vec::new(), Vec::new());
    let empty = PrEv::default();
    for r in &rows {
        let items = list(r);
        let repo = s_or_empty(&items[0]);
        let jobs = g(&items[3], "jobs");
        let mut done = HashSet::new();
        for p in list(&items[2]) {
            let Some(n) = as_i64(g(p, "number")) else {
                continue;
            };
            if !inflight.iter().any(|(r_, n_)| r_ == repo && *n_ == n) || !done.insert(n) {
                continue;
            }
            let e = ev.get(&(repo.to_owned(), n)).unwrap_or(&empty);
            let last = [
                ts_of(g(p, "updatedAt")),
                ts_of(g(p, "createdAt")),
                e.pin,
                e.critic.as_ref().map(|c| c.0),
            ]
            .iter()
            .map(|t| t.unwrap_or(0.0))
            .fold(0.0f64, f64::max);
            if last != 0.0 && now - last > STALE_S {
                let age = (now - last) as i64;
                stale.push((
                    age,
                    dict(vec![
                        ("repo", st(repo)),
                        ("number", int(Some(n))),
                        ("title", g(p, "title").clone()),
                        ("url", g(p, "url").clone()),
                        ("author", login(p).clone()),
                        ("age_s", int(Some(age))),
                    ]),
                ));
            } else {
                let row = one_pr(now, (repo, n), p, list(&items[1]), jobs, e, rig);
                prs_out.push(annotate(now, row, p, ext, owners.get(&n) == Some(&1), rig));
            }
        }
    }
    prs_out.sort_by(|a, b| {
        let key = |x: &super::waits::Annotated| {
            let ws = x.wait.as_ref().and_then(|w| w.wait_s);
            (ws.is_none(), -ws.unwrap_or(0), x.row.created.unwrap_or(0.0))
        };
        let (ka, kb) = (key(a), key(b));
        ka.0.cmp(&kb.0)
            .then(ka.1.cmp(&kb.1))
            .then(kb.2.total_cmp(&ka.2))
    });
    stale.sort_by_key(|s| std::cmp::Reverse(s.0));
    let holdups: Vec<PyValue> = prs_out
        .iter()
        .filter(|p| p.row.current.is_some())
        .take(10)
        .map(|p| {
            dict(vec![
                ("repo", st(&p.row.repo)),
                ("number", int(Some(p.row.number))),
                ("stage", p.row.current.map_or(PyValue::Null, st)),
                ("wait_s", int(p.row.wait_s)),
                ("level", p.row.level.map_or(PyValue::Null, st)),
            ])
        })
        .collect();
    let unavailable = ext.map(|e| e.unavailable.clone()).unwrap_or_default();
    let waits = summarize(&prs_out, &unavailable);
    dict(vec![
        (
            "prs",
            PyValue::List(prs_out.iter().map(|p| p.value()).collect()),
        ),
        (
            "stale",
            PyValue::List(stale.into_iter().map(|(_, v)| v).collect()),
        ),
        ("holdups", PyValue::List(holdups)),
        ("waits", waits),
        ("binaries", binaries(since, &rows, rig)),
    ])
}
