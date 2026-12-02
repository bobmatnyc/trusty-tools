//! `dashboard_build.build`: the Build view's answer (`GET /api/build`).
//!
//! Why: the Build view shows every CI run, gate report and runner job of the
//! last 1-7 days with the PRs and issues they serve, plus the per-PR pipeline.
//! What: [`build_json`] over its inputs (the fetched repo rows, the alert,
//! runner-job, MCP and IL action lines, the worktree branches, the context
//! and the fetch meta): [`ci_items`], the gate reports and runner jobs
//! (named by `BuildRig::runner_host`, never a constant), `summarize`,
//! `pipeline_events`, then [`super::pipeline::pipeline`]. Nothing is written.
//! Not ported here: the `gh` refresh pool (`fetch_all`, its TTLs, rate-limit
//! backoff, GraphQL budget and persisted cache) and `live_repos`; the rows
//! are an input (#12293 remainder).
//! Departure: an alert line that is JSON but not an object is skipped (the
//! script raised and the whole answer failed).
//! Test: `dashboard_build_matches_python`.
// #12293: W3d2, the dashboard_build port.

use std::collections::BTreeSet;

use super::dash_text::{
    branch_num, digit_char, event_line, gate_span, issue_refs, kv_fields, search_class, sender_char,
};
use super::{BuildError, BuildRig, as_f64, dict, g, int, list, num, s_of, st};
use crate::pyjson_load::{PyInt, PyValue};
use crate::pystrptime::strptime;
use crate::pyval::{dumps, py_str, truthy};

const DAY: f64 = 86400.0;
const JOB_WINDOW_S: f64 = 48.0 * 3600.0;
const CI_LANE: &str = "GitHub CI";

/// `parse_ts(s)`: `%Y-%m-%dT%H:%M:%SZ` of a string, else `None`.
fn parse_ts(v: &PyValue) -> Option<f64> {
    strptime(s_of(v)?, "%Y-%m-%dT%H:%M:%SZ").map(|(us, _)| us as f64 / 1e6)
}

/// `v or alt`.
fn or<'a>(v: &'a PyValue, alt: &'a PyValue) -> &'a PyValue {
    if truthy(v) { v } else { alt }
}

/// `run_status(status, conclusion)`.
fn run_status(status: &PyValue, conclusion: &PyValue) -> &'static str {
    let s = s_of(status).unwrap_or_default();
    if s != "completed" {
        return if matches!(s, "queued" | "waiting" | "pending" | "requested") {
            "queued"
        } else {
            "running"
        };
    }
    if matches!(s_of(conclusion), Some("success" | "skipped" | "neutral")) {
        "pass"
    } else {
        "fail"
    }
}

fn digits_int(n: &str) -> PyValue {
    let v = n
        .chars()
        .filter_map(crate::pystr::digit_value)
        .fold(0i64, |a, d| {
            a.saturating_mul(10).saturating_add(i64::from(d))
        });
    PyValue::Int(PyInt::Small(v))
}

/// `issues_for(repo, pr, branch)`.
fn issues_for(repo: &PyValue, pr: Option<&PyValue>, branch: &PyValue) -> PyValue {
    let pr = pr.unwrap_or(&PyValue::Null);
    let text = format!(
        "{}\n{}",
        py_str(or(g(pr, "title"), &st(""))),
        py_str(or(g(pr, "body"), &st("")))
    );
    let mut nums: Vec<String> = Vec::new();
    for n in issue_refs(&text) {
        if !nums.contains(&n) {
            nums.push(n);
        }
    }
    if nums.is_empty() {
        let b = if truthy(branch) {
            py_str(branch)
        } else {
            String::new()
        };
        nums.extend(branch_num(&b));
    }
    let repo = py_str(repo);
    PyValue::List(
        nums.iter()
            .map(|n| {
                dict(vec![
                    ("number", digits_int(n)),
                    ("url", st(&format!("https://github.com/{repo}/issues/{n}"))),
                ])
            })
            .collect(),
    )
}

/// The `pr` object of an item, or `None`.
fn pr_obj(pr: Option<&PyValue>) -> PyValue {
    pr.map_or(PyValue::Null, |p| {
        dict(vec![
            ("number", g(p, "number").clone()),
            ("url", g(p, "url").clone()),
            ("title", g(p, "title").clone()),
            ("state", g(p, "state").clone()),
        ])
    })
}

fn duration(start: f64, end: Option<f64>) -> PyValue {
    int(end
        .filter(|e| *e != 0.0)
        .map(|e| (e - start).trunc() as i64))
}

/// `ci_items(repo, runs, prs, since)`.
pub(crate) fn ci_items(
    repo: &PyValue,
    runs: &[PyValue],
    prs: &[PyValue],
    since: f64,
) -> Vec<PyValue> {
    let pr_of = |b: &PyValue| prs.iter().rev().find(|p| g(p, "headRefName") == b);
    let mut out = Vec::new();
    for r in runs {
        let Some(start) =
            parse_ts(or(g(r, "startedAt"), g(r, "createdAt"))).filter(|s| *s >= since)
        else {
            continue;
        };
        let status = run_status(g(r, "status"), g(r, "conclusion"));
        let end = matches!(status, "pass" | "fail")
            .then(|| parse_ts(g(r, "updatedAt")))
            .flatten();
        let pr = pr_of(g(r, "headBranch"));
        let id = if truthy(g(r, "databaseId")) {
            py_str(g(r, "databaseId"))
        } else {
            String::new()
        };
        let title = format!(
            "{}: {}",
            py_str(or(g(r, "workflowName"), &st("run"))),
            py_str(or(g(r, "displayTitle"), &st("")))
        );
        out.push(dict(vec![
            ("lane", st(CI_LANE)),
            ("kind", st("ci")),
            ("repo", repo.clone()),
            ("id", st(&id)),
            ("status", st(status)),
            ("start", PyValue::Float(start)),
            ("end", num(end)),
            ("duration_s", duration(start, end)),
            ("title", st(&title)),
            ("url", g(r, "url").clone()),
            ("branch", g(r, "headBranch").clone()),
            ("pr", pr_obj(pr)),
            ("issues", issues_for(repo, pr, g(r, "headBranch"))),
        ]));
    }
    out
}

/// `evo_items(lines, since)`: the runner's gate reports in the alert log.
fn gate_items(lines: &[PyValue], since: f64, runner: &str) -> Vec<PyValue> {
    let mut out = Vec::new();
    let mark = format!("{runner} gate");
    for ln in lines {
        let Ok(a @ PyValue::Dict(_)) = crate::pyjson_load::loads(&py_str(ln)) else {
            continue;
        };
        let d = if truthy(g(&a, "detail")) {
            py_str(g(&a, "detail"))
        } else {
            String::new()
        };
        if s_of(g(&a, "kind")) != Some("pm_message") || runner.is_empty() || !d.contains(&mark) {
            continue;
        }
        let (Some(ts), Some(lane)) = (
            parse_ts(g(&a, "ts")),
            search_class(&d, "sender=", sender_char),
        ) else {
            continue;
        };
        if ts < since {
            continue;
        }
        let span = gate_span(&d, runner);
        let low = span.clone().unwrap_or_default().to_lowercase();
        let status = if low.contains("red") || low.contains("fail") {
            "fail"
        } else if low.contains("green") || low.contains("pass") {
            "pass"
        } else {
            "running"
        };
        let issues = search_class(&d, "#", digit_char)
            .map(|n| {
                vec![dict(vec![
                    ("number", digits_int(&n)),
                    ("url", PyValue::Null),
                ])]
            })
            .unwrap_or_default();
        out.push(dict(vec![
            ("lane", st(&lane)),
            ("kind", st("evo")),
            ("repo", PyValue::Null),
            ("id", st(&format!("evo-{}", ts.trunc() as i64))),
            ("status", st(status)),
            ("start", PyValue::Float(ts)),
            ("end", PyValue::Float(ts)),
            ("duration_s", PyValue::Null),
            (
                "title",
                st(crate::pystr::strip(&span.unwrap_or(mark.clone()))),
            ),
            ("url", PyValue::Null),
            ("branch", PyValue::Null),
            ("pr", PyValue::Null),
            ("issues", PyValue::List(issues)),
        ]));
    }
    out
}

/// `evo_job_items(lines, since, now, prs_by_branch, branch_of)`: runner jobs.
fn job_items(
    lines: &[PyValue],
    since: f64,
    now: f64,
    by_branch: &[(String, PyValue, PyValue)],
    branch_of: &dyn Fn(&str) -> Option<String>,
    runner: &str,
) -> Vec<PyValue> {
    let since = since.max(now - JOB_WINDOW_S);
    let mut out = Vec::new();
    for ln in lines {
        let ln = py_str(ln);
        let (head, args) = ln.split_once(" args=").unwrap_or((ln.as_str(), ""));
        let kv = kv_fields(head);
        let get = |k: &str| kv.iter().find(|(x, _)| x == k).map(|(_, v)| v.as_str());
        let Some(start) = get("start")
            .and_then(|s| parse_ts(&st(s)))
            .filter(|s| *s >= since)
        else {
            continue;
        };
        let end = get("end").and_then(|s| parse_ts(&st(s)));
        let status = match (end, get("rc")) {
            (Some(_), Some("0")) => "pass",
            (Some(_), Some(_)) => "fail",
            _ => "running",
        };
        let path = get("path").unwrap_or_default();
        let branch = (!path.is_empty()).then(|| branch_of(path)).flatten();
        let hit = branch
            .as_ref()
            .and_then(|b| by_branch.iter().rev().find(|(x, _, _)| x == b));
        let (repo, pr) = hit.map_or((PyValue::Null, None), |(_, r, p)| (r.clone(), Some(p)));
        let key = get("key").unwrap_or_default();
        let base = path
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or_default();
        let name = if base.is_empty() { key } else { base };
        let branch_v = branch.as_deref().map_or(PyValue::Null, st);
        out.push(dict(vec![
            (
                "lane",
                st(get("host").filter(|h| !h.is_empty()).unwrap_or("evo")),
            ),
            ("kind", st("evo")),
            ("repo", repo.clone()),
            ("id", st(&format!("evojob-{}-{key}", start.trunc() as i64))),
            ("status", st(status)),
            ("start", PyValue::Float(start)),
            ("end", num(end)),
            ("duration_s", duration(start, end)),
            (
                "title",
                st(&format!(
                    "{runner} {name}: {}",
                    args.chars().take(80).collect::<String>()
                )),
            ),
            ("url", PyValue::Null),
            ("branch", branch_v.clone()),
            ("pr", pr_obj(pr)),
            (
                "issues",
                pr.map_or(PyValue::List(Vec::new()), |p| {
                    issues_for(&repo, Some(p), &branch_v)
                }),
            ),
        ]));
    }
    out
}

/// `(repo, number)` keys of OPEN PRs with a check not yet completed.
fn pending_prs(rows: &[PyValue]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for r in rows {
        let r = list(r);
        for p in list(&r[2]) {
            if s_of(g(p, "state")) != Some("OPEN") {
                continue;
            }
            let busy = list(g(p, "statusCheckRollup")).iter().any(|c| {
                let k = if s_of(g(c, "__typename")) == Some("StatusContext") {
                    "state"
                } else {
                    "status"
                };
                matches!(
                    s_of(g(c, k)),
                    Some("IN_PROGRESS" | "QUEUED" | "PENDING" | "WAITING" | "REQUESTED")
                )
            });
            if busy {
                out.insert(dumps(
                    &PyValue::List(vec![r[0].clone(), g(p, "number").clone()]),
                    None,
                    true,
                ));
            }
        }
    }
    out
}

/// `summarize(items, pending)`.
fn summarize(items: &[PyValue], pending: BTreeSet<String>) -> PyValue {
    let key = |i: &PyValue| {
        dumps(
            &PyValue::List(vec![g(i, "repo").clone(), g(g(i, "pr"), "number").clone()]),
            None,
            true,
        )
    };
    let ci = |i: &&PyValue| s_of(g(i, "kind")) == Some("ci") && truthy(g(i, "pr"));
    let mut waiting = pending;
    for i in items.iter().filter(ci) {
        if s_of(g(g(i, "pr"), "state")) == Some("OPEN")
            && matches!(s_of(g(i, "status")), Some("running" | "queued"))
        {
            waiting.insert(key(i));
        }
    }
    let mut iss = BTreeSet::new();
    for i in items
        .iter()
        .filter(ci)
        .filter(|i| waiting.contains(&key(i)))
    {
        for x in list(g(i, "issues")) {
            iss.insert(dumps(
                &PyValue::List(vec![g(i, "repo").clone(), g(x, "number").clone()]),
                None,
                true,
            ));
        }
    }
    let count = |s: &str| {
        int(Some(
            items
                .iter()
                .filter(|i| s_of(g(i, "status")) == Some(s))
                .count() as i64,
        ))
    };
    dict(vec![
        ("running", count("running")),
        ("queued", count("queued")),
        ("passed", count("pass")),
        ("failed", count("fail")),
        ("prs_waiting", int(Some(waiting.len() as i64))),
        ("issues", int(Some(iss.len() as i64))),
    ])
}

/// `pipeline_events(mcp_lines, action_lines)`.
fn pipeline_events(mcp: &[PyValue], actions: &[PyValue]) -> Vec<PyValue> {
    let mut out = Vec::new();
    for ln in mcp {
        let Ok(d @ PyValue::Dict(_)) = crate::pyjson_load::loads(&py_str(ln)) else {
            continue;
        };
        if let (Some(t), Some(text)) = (parse_ts(g(&d, "ts")), s_of(g(&d, "text"))) {
            let text: String = text.chars().take(2000).collect();
            out.push(dict(vec![("ts", PyValue::Float(t)), ("text", st(&text))]));
        }
    }
    for ln in actions {
        if let Some((stamp, text)) = event_line(crate::pystr::strip(&py_str(ln))) {
            let head: String = stamp.chars().take(16).collect();
            if let Some(t) = parse_ts(&st(&format!("{head}:00Z"))) {
                out.push(dict(vec![("ts", PyValue::Float(t)), ("text", st(&text))]));
            }
        }
    }
    out
}

/// `_with_errors(context, meta)`.
fn with_errors(context: &PyValue, meta: &PyValue) -> Option<PyValue> {
    let mut errs: Vec<(String, String)> = match g(meta, "errors") {
        PyValue::Dict(d) => d.iter().map(|(k, v)| (k.clone(), py_str(v))).collect(),
        _ => Vec::new(),
    };
    errs.sort();
    if matches!(context, PyValue::Null) && errs.is_empty() {
        return None;
    }
    let mut c = match context {
        PyValue::Dict(d) => d.clone(),
        _ => Vec::new(),
    };
    let mut un: Vec<PyValue> = list(g(context, "unavailable")).to_vec();
    un.extend(errs.iter().map(|(r, m)| st(&format!("PR checks {r}: {m}"))));
    match c.iter_mut().find(|(k, _)| k == "unavailable") {
        Some(slot) => slot.1 = PyValue::List(un),
        None => c.push(("unavailable".to_owned(), PyValue::List(un))),
    }
    Some(PyValue::Dict(c))
}

/// Why: the one entry point the Build view server and the parity harness call.
/// What: `json.dumps(build(now, days, repos, alert_lines, fetch, ...))` on
/// the fetch path; `input` is `{now, days, rows, alert_lines, job_lines,
/// branches, mcp_lines, action_lines, context, meta}` (`rows` items are
/// `[repo, runs, prs]` or `[repo, runs, prs, extra]`; `branches` maps a
/// worktree path to its branch or `null`; `meta` defaults to the fetch
/// path's fixed meta).
/// Test: `dashboard_build_matches_python`.
///
/// # Errors
/// [`BuildError`] when `input` is not JSON or `now`/`days` is not a number.
pub fn build_json(input: &str, rig: &BuildRig) -> Result<String, BuildError> {
    let v = crate::pyjson_load::loads(input).map_err(|e| BuildError::Json(e.py_str()))?;
    let now = as_f64(g(&v, "now")).ok_or(BuildError::Field("now"))?;
    let days = super::as_i64(g(&v, "days"))
        .ok_or(BuildError::Field("days"))?
        .clamp(1, 7);
    let since = now - days as f64 * DAY;
    let runner = rig.runner_host.as_str();
    let mut items = gate_items(list(g(&v, "alert_lines")), since, runner);
    let meta = match g(&v, "meta") {
        PyValue::Null => dict(vec![
            ("refreshing", PyValue::Bool(false)),
            ("done", int(Some(0))),
            ("total", int(Some(0))),
            ("stale", PyValue::Bool(false)),
            ("age_s", int(Some(0))),
            ("errors", PyValue::Dict(Vec::new())),
        ]),
        m => m.clone(),
    };
    let rows: Vec<PyValue> = list(g(&v, "rows"))
        .iter()
        .map(|r| {
            let mut r = list(r).to_vec();
            if r.len() == 3 {
                r.push(PyValue::Dict(Vec::new()));
            }
            PyValue::List(r)
        })
        .collect();
    let mut by_branch = Vec::new();
    for r in &rows {
        let r = list(r);
        if r.len() != 4 {
            return Err(BuildError::Field("rows"));
        }
        items.extend(ci_items(&r[0], list(&r[1]), list(&r[2]), since));
        for p in list(&r[2]) {
            if truthy(g(p, "headRefName")) {
                by_branch.push((py_str(g(p, "headRefName")), r[0].clone(), p.clone()));
            }
        }
    }
    let branches = g(&v, "branches");
    let branch_of = |p: &str| s_of(g(branches, p)).map(str::to_owned);
    items.extend(job_items(
        list(g(&v, "job_lines")),
        since,
        now,
        &by_branch,
        &branch_of,
        runner,
    ));
    items.sort_by(|a, b| {
        as_f64(g(a, "start"))
            .unwrap_or(0.0)
            .total_cmp(&as_f64(g(b, "start")).unwrap_or(0.0))
    });
    let lanes: BTreeSet<String> = items
        .iter()
        .filter_map(|i| s_of(g(i, "lane")).map(str::to_owned))
        .filter(|l| l != CI_LANE)
        .collect();
    let mut lanes: Vec<PyValue> = lanes.iter().map(|l| st(l)).collect();
    lanes.push(st(CI_LANE));
    let ev = pipeline_events(list(g(&v, "mcp_lines")), list(g(&v, "action_lines")));
    let ext = with_errors(g(&v, "context"), &meta).map(|c| super::waits::Ext::from_value(&c));
    let summary = summarize(&items, pending_prs(&rows));
    let pipeline = super::pipeline::pipeline(now, since, &rows, &ev, ext.as_ref(), rig);
    let out = dict(vec![
        ("generated_at", PyValue::Float(now)),
        ("since", PyValue::Float(since)),
        ("days", int(Some(days))),
        ("lanes", PyValue::List(lanes)),
        ("items", PyValue::List(items)),
        ("summary", summary),
        ("pipeline", pipeline),
        ("meta", meta),
    ]);
    Ok(dumps(&out, None, true))
}
