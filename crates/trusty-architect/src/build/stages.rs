//! The stage rules of `build_pipeline.py`: `_stage`, `runner_where`,
//! `ci_stage`, `wf_stage` and the review and merge stages of `one_pr`.
//!
//! Why: split from [`super::pipeline`] at the 500-line cap; each stage has
//! one source and one fixed rule, as the script's docstring states.
//! What: [`Stage`] is one `_stage` dict; the functions build one stage each
//! from the gh JSON of a PR and its runs and jobs.
//! Test: `build_pipeline_matches_python_goldens`, `runner_where_rules`.
// #12284: the W2d build port.

use std::collections::HashSet;

use super::pipeline::PrEv;
use super::{BuildRig, PyValue, dict, g, int, list, num, s_or_empty, st, ts_of};
use crate::pystr::strip;
use crate::pyval::{py_str, truthy};

const FAILED: [&str; 6] = [
    "FAILURE",
    "TIMED_OUT",
    "CANCELLED",
    "ACTION_REQUIRED",
    "STARTUP_FAILURE",
    "ERROR",
];
pub(crate) const UNFETCHED: &str = "runner unknown (jobs not fetched)";

/// One stage of a row (`_stage`).
#[derive(Debug, Clone)]
pub(crate) struct Stage {
    pub(crate) key: &'static str,
    pub(crate) state: &'static str,
    pub(crate) start: Option<f64>,
    pub(crate) end: Option<f64>,
    pub(crate) duration_s: Option<i64>,
    pub(crate) where_: Option<String>,
    pub(crate) note: String,
    pub(crate) url: PyValue,
}

impl Stage {
    pub(crate) fn new(key: &'static str, state: &'static str, note: &str) -> Self {
        Self {
            key,
            state,
            start: None,
            end: None,
            duration_s: None,
            where_: None,
            note: note.to_owned(),
            url: PyValue::Null,
        }
    }

    /// `_stage(...)` with times: the duration rule of the script.
    pub(crate) fn timed(mut self, start: Option<f64>, end: Option<f64>, now: f64) -> Self {
        self.start = start;
        self.end = end;
        self.duration_s = match (start, end) {
            (Some(a), Some(b)) => Some(((b - a) as i64).max(0)),
            (Some(a), None) if self.state == "running" => Some(((now - a) as i64).max(0)),
            _ => None,
        };
        self
    }

    pub(crate) fn value(&self) -> PyValue {
        dict(vec![
            ("key", st(self.key)),
            ("state", st(self.state)),
            ("start", num(self.start)),
            ("end", num(self.end)),
            ("duration_s", int(self.duration_s)),
            ("where", self.where_.as_deref().map_or(PyValue::Null, st)),
            ("note", st(&self.note)),
            ("url", self.url.clone()),
        ])
    }
}

fn host_where(name: &str, labels: &[String], rig: &BuildRig) -> String {
    let host = rig.runner_match.to_lowercase();
    if name.to_lowercase().contains(&host) || labels.contains(&host) {
        return if name.is_empty() {
            rig.runner_host.clone()
        } else {
            format!("{} {name}", rig.runner_host)
        };
    }
    if labels.iter().any(|l| l == "self-hosted") {
        let mac = labels.iter().any(|l| l == "macos") || name.to_lowercase().contains("mac");
        return strip(&format!(
            "{} {name}",
            if mac { "Mac" } else { "self-hosted" }
        ))
        .to_owned();
    }
    let img = labels
        .iter()
        .find(|l| *l != "self-hosted")
        .map_or("", String::as_str);
    strip(&format!(
        "GitHub {}",
        if img.is_empty() { name } else { img }
    ))
    .to_owned()
}

/// `runner_where(job)`: where a job ran, by the fixed label rules.
pub(crate) fn runner_where(job: &PyValue, rig: &BuildRig) -> String {
    let name = s_or_empty(g(job, "runner_name"));
    let labels: Vec<String> = list(g(job, "labels"))
        .iter()
        .map(|x| py_str(x).to_lowercase())
        .collect();
    if name.is_empty() && labels.is_empty() {
        return "not assigned yet".to_owned();
    }
    host_where(name, &labels, rig)
}

pub(crate) fn wheres(jobs: &[&PyValue], rig: &BuildRig) -> String {
    if jobs.is_empty() {
        return UNFETCHED.to_owned();
    }
    let mut set: Vec<String> = jobs
        .iter()
        .map(|j| runner_where(j, rig))
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    set.sort();
    set.join(", ")
}

pub(crate) fn jobs_of<'a>(jobs_by_run: &'a PyValue, run: &PyValue) -> &'a [PyValue] {
    list(g(jobs_by_run, &py_str(g(run, "databaseId"))))
}

fn pr_runs<'a>(pr: &PyValue, runs: &'a [PyValue]) -> impl Iterator<Item = &'a PyValue> {
    let head = g(pr, "headRefOid").clone();
    runs.iter()
        .filter(move |r| *g(r, "headSha") == head && s_or_empty(g(r, "event")) == "pull_request")
}

pub(crate) fn ci_stage(
    pr: &PyValue,
    jobs_by_run: &PyValue,
    runs: &[PyValue],
    now: f64,
    rig: &BuildRig,
) -> Stage {
    let roll = list(g(pr, "statusCheckRollup"));
    if roll.is_empty() {
        return Stage::new("ci", "none", "no checks reported");
    }
    let (mut failed, mut running, mut queued) = (false, false, false);
    let (mut starts, mut ends, mut fails) = (Vec::new(), Vec::new(), Vec::new());
    for c in roll {
        let (status, concl, nm) = if s_or_empty(g(c, "__typename")) == "StatusContext" {
            let state = s_or_empty(g(c, "state"));
            if state == "PENDING" {
                ("IN_PROGRESS", None, g(c, "context"))
            } else {
                let bad = matches!(state, "FAILURE" | "ERROR");
                (
                    "COMPLETED",
                    Some(if bad { "FAILURE" } else { "SUCCESS" }),
                    g(c, "context"),
                )
            }
        } else {
            (
                s_or_empty(g(c, "status")),
                super::s_of(g(c, "conclusion")),
                g(c, "name"),
            )
        };
        let (a, b) = (ts_of(g(c, "startedAt")), ts_of(g(c, "completedAt")));
        if let Some(a) = a.filter(|a| *a != 0.0) {
            starts.push(a);
        }
        if status == "COMPLETED" {
            if let Some(b) = b.filter(|b| *b != 0.0) {
                ends.push(b);
            }
            if concl.is_some_and(|c| FAILED.contains(&c)) {
                failed = true;
                fails.push(py_str(nm));
            }
        } else if status == "IN_PROGRESS" {
            running = true;
        } else {
            queued = true;
        }
    }
    let state = if failed {
        "failed"
    } else if running {
        "running"
    } else if queued {
        "queued"
    } else {
        "done"
    };
    let start = starts.iter().copied().reduce(f64::min);
    let end = if !ends.is_empty() && matches!(state, "done" | "failed") && !(running || queued) {
        ends.iter().copied().reduce(f64::max)
    } else {
        None
    };
    let jobs: Vec<&PyValue> = pr_runs(pr, runs)
        .flat_map(|r| jobs_of(jobs_by_run, r))
        .collect();
    let run = pr_runs(pr, runs).next();
    let mut note = format!("{} checks", roll.len());
    if !fails.is_empty() {
        note.push_str(&format!(
            "; failing: {}",
            fails.iter().take(3).cloned().collect::<Vec<_>>().join(", ")
        ));
    }
    let mut s = Stage::new("ci", state, &note).timed(start, end, now);
    s.where_ = Some(wheres(&jobs, rig));
    s.url = run.map_or(PyValue::Null, |r| g(r, "url").clone());
    s
}

pub(crate) fn wf_stage(
    key: &'static str,
    pat: fn(&str) -> bool,
    pr: &PyValue,
    runs: &[PyValue],
    jobs_by_run: &PyValue,
    now: f64,
    rig: &BuildRig,
) -> Stage {
    let sha = g(g(pr, "mergeCommit"), "oid");
    let run = runs
        .iter()
        .find(|r| truthy(sha) && g(r, "headSha") == sha && pat(s_or_empty(g(r, "workflowName"))));
    let Some(run) = run else {
        return Stage::new(key, "none", &format!("no {key} run on the merge commit"));
    };
    let status = s_or_empty(g(run, "status"));
    let ok = matches!(
        s_or_empty(g(run, "conclusion")),
        "success" | "skipped" | "neutral"
    );
    let state = match status {
        "completed" if ok => "done",
        "completed" => "failed",
        "in_progress" => "running",
        _ => "queued",
    };
    let started = g(run, "startedAt");
    let a = ts_of(if truthy(started) {
        started
    } else {
        g(run, "createdAt")
    });
    let b = if status == "completed" {
        ts_of(g(run, "updatedAt"))
    } else {
        None
    };
    let jobs: Vec<&PyValue> = jobs_of(jobs_by_run, run).iter().collect();
    let mut s = Stage::new(key, state, s_or_empty(g(run, "workflowName"))).timed(a, b, now);
    s.where_ = Some(wheres(&jobs, rig));
    s.url = g(run, "url").clone();
    s
}

pub(crate) fn login(pr: &PyValue) -> &PyValue {
    g(g(pr, "author"), "login")
}

pub(crate) fn review_stage(pr: &PyValue, ev: &PrEv, open: bool, now: f64) -> Stage {
    let reviews = list(g(pr, "latestReviews"));
    let by = |s: &str| {
        reviews
            .iter()
            .filter(|r| s_or_empty(g(r, "state")) == s)
            .collect::<Vec<_>>()
    };
    let (appr, chg) = (by("APPROVED"), by("CHANGES_REQUESTED"));
    if let Some(c) = chg.first() {
        let note = format!("changes requested by {}", py_str(login(c)));
        return Stage::new("review", "failed", &note).timed(ts_of(g(c, "submittedAt")), None, now);
    }
    if !appr.is_empty() {
        let t = appr
            .iter()
            .map(|r| ts_of(g(r, "submittedAt")).unwrap_or(0.0))
            .fold(f64::MIN, f64::max);
        return Stage::new("review", "done", "approved on GitHub").timed(Some(t), Some(t), now);
    }
    if let Some((t, v)) = &ev.critic {
        let state = if v.starts_with("APPROVE") {
            "done"
        } else {
            "failed"
        };
        return Stage::new("review", state, &format!("critic {v}")).timed(Some(*t), Some(*t), now);
    }
    Stage::new(
        "review",
        if open { "waiting" } else { "none" },
        "no review or critic record",
    )
}

pub(crate) fn merge_stage(pr: &PyValue, merged: Option<f64>, now: f64) -> Stage {
    if merged.is_some_and(|m| m != 0.0) {
        return Stage::new("merged", "done", "").timed(merged, merged, now);
    }
    if s_or_empty(g(pr, "state")) == "CLOSED" {
        let t = ts_of(g(pr, "closedAt"));
        return Stage::new("merged", "failed", "closed without merge").timed(t, t, now);
    }
    let ms = g(pr, "mergeStateStatus");
    let note = if truthy(ms) {
        format!("merge state {}", py_str(ms))
    } else {
        String::new()
    };
    Stage::new("merged", "waiting", &note)
}
