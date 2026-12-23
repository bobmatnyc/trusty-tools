//! `fetch_prs` and `fetch_repo`: one repo's runs, PRs, jobs and releases.
//!
//! Why: the Build view's rows; PR, job and release reads (GraphQL) are
//! rationed by the PR TTL and the budget, runs (REST) by the run TTL.
//! What: the script's calls in its order. A gh reply of a shape the script
//! raises on raises here too (`Err` with the exception's `repr`), so the
//! pool's per-repo error arm keeps the cached rows.
//! Test: `refresh_matches_python_goldens` (cases `fallback`, `multi`, `raises`).

use super::super::text::release_wf;
use super::super::{as_f64, dict, g, num, s_of, ts_of};
use super::pool::{Fetched, Inner};
use super::{GQL_REPO_CALLS, MAX_JOBS, PR_FIELDS, PR_TTL_S, PRIORITY_PR_TTL_S, RUN_FIELDS};
use crate::pyjson_load::PyValue;
use crate::pystr::py_repr;
use crate::pyval::{py_str, truthy, type_name};

/// `v.get(key)`, raising as Python does on a value that is not a dict.
fn get<'a>(v: &'a PyValue, key: &str) -> Result<&'a PyValue, String> {
    match v {
        PyValue::Dict(_) => Ok(g(v, key)),
        other => Err(format!(
            "AttributeError(\"'{}' object has no attribute 'get'\")",
            type_name(other)
        )),
    }
}

/// `v[key]` for a `str` key.
fn index<'a>(v: &'a PyValue, key: &str) -> Result<&'a PyValue, String> {
    match v {
        PyValue::Dict(d) => d
            .iter()
            .rev()
            .find(|(k, _)| k == key)
            .map(|(_, x)| x)
            .ok_or_else(|| format!("KeyError({})", py_repr(key))),
        PyValue::List(_) => {
            Err("TypeError('list indices must be integers or slices, not str')".to_owned())
        }
        PyValue::Str(_) => {
            Err("TypeError(\"string indices must be integers, not 'str'\")".to_owned())
        }
        other => Err(format!(
            "TypeError(\"'{}' object is not subscriptable\")",
            type_name(other)
        )),
    }
}

/// `for x in (v or [])`: the items Python iterates.
fn items(v: &PyValue) -> Result<Vec<PyValue>, String> {
    if !truthy(v) {
        return Ok(Vec::new());
    }
    match v {
        PyValue::List(l) => Ok(l.clone()),
        PyValue::Dict(d) => Ok(d.iter().map(|(k, _)| PyValue::Str(k.clone())).collect()),
        PyValue::Str(s) => Ok(s.chars().map(|c| PyValue::Str(c.to_string())).collect()),
        other => Err(format!(
            "TypeError(\"'{}' object is not iterable\")",
            type_name(other)
        )),
    }
}

fn strs(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|s| (*s).to_owned()).collect()
}

impl Inner {
    /// `fetch_prs(repo, errs)`: open, merged and closed PRs; a failed page
    /// above 10 rows is asked once more with half the rows.
    fn fetch_prs(&self, repo: &str, errs: &mut Vec<String>) -> Result<Vec<PyValue>, String> {
        let closed = PR_FIELDS.replace(",statusCheckRollup", "");
        let mut out: Vec<PyValue> = Vec::new();
        let mut seen: Vec<PyValue> = Vec::new();
        for (state, n, fields) in [
            ("open", 40, PR_FIELDS),
            ("merged", 25, PR_FIELDS),
            ("closed", 10, closed.as_str()),
        ] {
            let args = |n: u32| {
                strs(&[
                    "pr",
                    "list",
                    "--state",
                    state,
                    "-L",
                    &n.to_string(),
                    "--json",
                    fields,
                ])
            };
            let mut got = self.gh_json(repo, &args(n), false, errs)?;
            if got.is_none() && n > 10 && !self.backing_off(self.now()) {
                got = self.gh_json(repo, &args(n / 2), false, errs)?;
            }
            for p in items(got.as_ref().unwrap_or(&PyValue::Null))? {
                let number = index(&p, "number")?;
                if let PyValue::List(_) | PyValue::Dict(_) = number {
                    return Err(format!(
                        "TypeError(\"unhashable type: '{}'\")",
                        type_name(number)
                    ));
                }
                if !seen.iter().any(|s| super::pool::py_eq(s, number)) {
                    seen.push(number.clone());
                    out.push(p.clone());
                }
            }
        }
        Ok(out)
    }

    /// `fetch_repo(repo, prior)`: runs, PRs with the check rollup, and extra
    /// `{jobs, releases, errors, prs_at}`; a failed call keeps what `prior` had.
    pub(crate) fn fetch_repo(&self, repo: &str, prior: &PyValue) -> Result<Fetched, String> {
        let mut errs = Vec::new();
        let now = self.now();
        let priority = self.is_priority(repo);
        let ttl = if priority {
            PRIORITY_PR_TTL_S
        } else {
            PR_TTL_S
        };
        let prs_at = g(prior, "prs_at");
        let last = if truthy(prs_at) {
            as_f64(prs_at).ok_or_else(|| {
                format!(
                    "TypeError(\"unsupported operand type(s) for -: 'float' and '{}'\")",
                    type_name(prs_at)
                )
            })?
        } else {
            0.0
        };
        let gql =
            now - last >= ttl && !self.backing_off(now) && self.gql_room(now) >= GQL_REPO_CALLS;
        let runs = self.gh_json(
            repo,
            &strs(&["run", "list", "-L", "60", "--json", RUN_FIELDS]),
            false,
            &mut errs,
        )?;
        let n_err = errs.len();
        let runs_truthy = runs.as_ref().is_some_and(truthy);
        let prs = if gql && (runs_truthy || priority) {
            self.fetch_prs(repo, &mut errs)?
        } else {
            Vec::new()
        };
        let prs_ok = gql && errs.len() == n_err;
        let runs = runs.filter(truthy).unwrap_or(PyValue::List(Vec::new()));
        let run_items = items(&runs)?;
        let mut shas: Vec<PyValue> = Vec::new();
        for p in &prs {
            if s_of(get(p, "state")?) == Some("OPEN") {
                shas.push(get(p, "headRefOid")?.clone());
            }
        }
        for p in &prs {
            if truthy(get(p, "mergedAt")?) {
                let mc = get(p, "mergeCommit")?;
                let oid = if truthy(mc) {
                    get(mc, "oid")?.clone()
                } else {
                    PyValue::Null
                };
                shas.push(oid);
            }
        }
        let mut jobs: Vec<(String, PyValue)> = match g(prior, "jobs") {
            PyValue::Dict(d) => d.clone(),
            _ => Vec::new(),
        };
        let wf = |r: &PyValue| -> Result<bool, String> {
            Ok(release_wf(s_of(get(r, "workflowName")?).unwrap_or("")))
        };
        let mut todo = Vec::new();
        for r in &run_items {
            let sha = get(r, "headSha")?;
            if shas.iter().any(|s| super::pool::py_eq(s, sha)) || wf(r)? {
                let id = py_str(index(r, "databaseId")?);
                if !jobs.iter().any(|(k, _)| *k == id)
                    || s_of(get(r, "status")?) != Some("completed")
                {
                    todo.push(id);
                }
            }
        }
        todo.truncate(MAX_JOBS);
        for id in todo {
            let path = format!("repos/{repo}/actions/runs/{id}/jobs?per_page=100");
            let d = self.gh_json(repo, &strs(&["api", &path]), true, &mut errs)?;
            if let Some(d @ PyValue::Dict(_)) = d {
                let mut rows = Vec::new();
                for j in items(g(&d, "jobs"))? {
                    let keys = [
                        "name",
                        "status",
                        "conclusion",
                        "started_at",
                        "completed_at",
                        "runner_name",
                        "labels",
                    ];
                    let mut row = Vec::new();
                    for k in keys {
                        row.push((k, get(&j, k)?.clone()));
                    }
                    rows.push(dict(row));
                }
                match jobs.iter_mut().find(|(k, _)| *k == id) {
                    Some(slot) => slot.1 = PyValue::List(rows),
                    None => jobs.push((id, PyValue::List(rows))),
                }
            }
        }
        let mut releases = match g(prior, "releases") {
            v if truthy(v) => v.clone(),
            _ => PyValue::List(Vec::new()),
        };
        let mut any_release = false;
        for r in &run_items {
            if wf(r)? {
                any_release = true;
                break;
            }
        }
        if gql && !self.backing_off(self.now()) && (any_release || priority) {
            let list = strs(&[
                "release",
                "list",
                "-L",
                "3",
                "--json",
                "tagName,publishedAt,isPrerelease",
            ]);
            if let Some(rl) = self.gh_json(repo, &list, false, &mut errs)? {
                let mut out = Vec::new();
                for x in items(&rl)? {
                    let tag = index(&x, "tagName")?.clone();
                    let view = strs(&[
                        "release",
                        "view",
                        &py_str(&tag),
                        "--json",
                        "tagName,publishedAt,assets,url",
                    ]);
                    let v = self
                        .gh_json(repo, &view, false, &mut errs)?
                        .filter(truthy)
                        .unwrap_or(PyValue::Dict(Vec::new()));
                    let mut assets = Vec::new();
                    for a in items(get(&v, "assets")?)? {
                        assets.push(dict(vec![
                            ("name", get(&a, "name")?.clone()),
                            ("size", get(&a, "size")?.clone()),
                        ]));
                    }
                    out.push(dict(vec![
                        ("tag", tag),
                        ("published", num(ts_of(get(&x, "publishedAt")?))),
                        ("url", get(&v, "url")?.clone()),
                        ("assets", PyValue::List(assets)),
                    ]));
                }
                releases = PyValue::List(out);
            }
        }
        let extra = dict(vec![
            ("jobs", PyValue::Dict(jobs)),
            ("releases", releases),
            (
                "errors",
                PyValue::List(errs.into_iter().map(PyValue::Str).collect()),
            ),
            (
                "prs_at",
                if prs_ok {
                    PyValue::Float(now)
                } else {
                    prs_at.clone()
                },
            ),
        ]);
        Ok(Fetched {
            runs,
            prs: PyValue::List(prs),
            extra,
        })
    }
}
