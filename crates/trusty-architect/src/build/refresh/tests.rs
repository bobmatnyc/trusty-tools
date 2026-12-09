//! Parity of the refresh layer against goldens the frozen Python wrote.
//! Regenerate with `tests/fixtures/build/refresh/record.py` (see the README there).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use super::super::{GhDirs, as_f64, g, list, s_of};
use super::pool::{FetchOne, ttl};
use super::*;
use crate::Clock;
use crate::pyjson_load::{PyInt, PyValue, loads};
use crate::pystr::py_repr;
use crate::pyval::{dumps, py_str};

struct TestClock(Mutex<f64>);

impl Clock for TestClock {
    fn now_unix(&self) -> f64 {
        *self.0.lock().expect("clock")
    }

    fn sleep(&self, _: std::time::Duration) {}
}

/// One script entry: the argv substrings, the answers, the answers used.
type Entry = (Vec<String>, Vec<PyValue>, usize);

/// A gh that answers from the case's script and records every call.
struct ScriptGh {
    script: Mutex<Vec<Entry>>,
    calls: Mutex<Vec<PyValue>>,
}

fn s(v: &str) -> PyValue {
    PyValue::Str(v.to_owned())
}

fn strings(v: &PyValue) -> Vec<String> {
    list(v).iter().map(py_str).collect()
}

fn os_repr(r: &PyValue) -> String {
    let a = list(r);
    format!(
        "FileNotFoundError({}, {})",
        py_str(&a[0]),
        py_repr(&py_str(&a[1]))
    )
}

impl GhRunner for ScriptGh {
    fn run(&self, call: &GhCall) -> GhOutcome {
        self.calls
            .lock()
            .expect("calls")
            .push(super::super::dict(vec![
                (
                    "argv",
                    PyValue::List(call.argv.iter().map(|a| s(a)).collect()),
                ),
                ("cfg", s(&call.config_dir)),
                ("tokens", PyValue::List(Vec::new())),
            ]));
        assert_eq!(call.timeout_s, 40);
        let line = call.argv.join(" ");
        let mut script = self.script.lock().expect("script");
        let r = script
            .iter_mut()
            .find(|(parts, _, _)| parts.iter().all(|p| line.contains(p.as_str())))
            .map(|(_, resps, n)| {
                let r = resps[(*n).min(resps.len() - 1)].clone();
                *n += 1;
                r
            });
        match r {
            None => GhOutcome::Exit {
                code: 1,
                stdout: String::new(),
                stderr: "unscripted call".into(),
            },
            Some(r) if !matches!(g(&r, "os"), PyValue::Null) => GhOutcome::Os(os_repr(g(&r, "os"))),
            Some(r) if matches!(g(&r, "timeout"), PyValue::Bool(true)) => GhOutcome::Timeout,
            Some(r) => GhOutcome::Exit {
                code: super::super::as_i64(g(&r, "code")).unwrap_or(0) as i32,
                stdout: s_of(g(&r, "out")).unwrap_or("").to_owned(),
                stderr: s_of(g(&r, "err")).unwrap_or("").to_owned(),
            },
        }
    }
}

fn rig() -> RefreshRig {
    RefreshRig {
        priority: vec!["org-a/alpha".into()],
        gh_dirs: GhDirs {
            default: "<cfg-a>".into(),
            by_owner: vec![("org-b".into(), "<cfg-b>".into())],
        },
    }
}

fn fixture(name: &str) -> PyValue {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/build/refresh")
        .join(name);
    let text = std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
    loads(&text).expect("fixture JSON")
}

fn script_run(
    script: &PyValue,
    calls: &Mutex<Vec<PyValue>>,
    argv: &[String],
) -> Result<CmdOut, String> {
    calls
        .lock()
        .expect("calls")
        .push(PyValue::List(argv.iter().map(|a| s(a)).collect()));
    let r = if argv[0] == "tmux" {
        g(script, "tmux").clone()
    } else {
        g(g(script, "git"), &argv[2]).clone()
    };
    if matches!(r, PyValue::Null) {
        return Ok(CmdOut {
            code: 1,
            stdout: String::new(),
            stderr: "unscripted".into(),
        });
    }
    if !matches!(g(&r, "os"), PyValue::Null) {
        return Err(os_repr(g(&r, "os")));
    }
    if matches!(g(&r, "timeout"), PyValue::Bool(true)) {
        return Err("TimeoutExpired".into());
    }
    Ok(CmdOut {
        code: super::super::as_i64(g(&r, "code")).unwrap_or(0) as i32,
        stdout: s_of(g(&r, "out")).unwrap_or("").to_owned(),
        stderr: s_of(g(&r, "err")).unwrap_or("").to_owned(),
    })
}

fn discover(step: &PyValue) -> PyValue {
    let root = tempfile::tempdir().expect("tempdir");
    if let PyValue::Dict(tree) = g(step, "tree") {
        for (rel, text) in tree {
            let d = root.path().join(rel);
            std::fs::create_dir_all(&d).expect("mkdir");
            if let Some(t) = s_of(text) {
                std::fs::create_dir_all(d.join(".git")).expect("mkdir");
                std::fs::write(d.join(".git/config"), t).expect("write");
            }
        }
    }
    for f in strings(g(step, "files")) {
        std::fs::write(root.path().join(f), "").expect("write");
    }
    let at = if matches!(g(step, "tree"), PyValue::Null) {
        root.path().join("missing")
    } else {
        root.path().to_path_buf()
    };
    PyValue::List(
        discover_repos(&at, &rig().priority)
            .into_iter()
            .map(|r| s(&r))
            .collect(),
    )
}

fn int(n: usize) -> PyValue {
    PyValue::Int(PyInt::Small(n as i64))
}

/// Runs one case's steps; returns `(out, calls)` per step as `json.dumps` text.
fn replay(case: &PyValue) -> Vec<(String, String)> {
    let clock = Arc::new(TestClock(Mutex::new(1_700_000_000.5)));
    let mut script = Vec::new();
    for e in list(g(case, "gh")) {
        let e = list(e);
        script.push((strings(&e[0]), list(&e[1]).to_vec(), 0));
    }
    let gh = Arc::new(ScriptGh {
        script: Mutex::new(script),
        calls: Mutex::new(Vec::new()),
    });
    let pool = RefreshPool::with_workers(rig(), gh.clone(), clock.clone(), 1);
    let tmp = tempfile::tempdir().expect("tempdir");
    let cache: Option<PathBuf> =
        matches!(g(case, "cache"), PyValue::Bool(true)).then(|| tmp.path().to_path_buf());
    let file = tmp.path().join(CACHE_FILE);
    if let Some(seed) = s_of(g(case, "seed")) {
        std::fs::write(&file, seed).expect("seed");
    }
    if let Some(hex) = s_of(g(case, "seed_hex")) {
        let bytes: Vec<u8> = (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).expect("hex"))
            .collect();
        std::fs::write(&file, bytes).expect("seed");
    }
    if matches!(g(case, "block"), PyValue::Bool(true)) {
        std::fs::create_dir_all(&file).expect("block");
    }
    let raises: Vec<(String, String)> = match g(case, "raise") {
        PyValue::Dict(d) => d.iter().map(|(k, v)| (k.clone(), py_str(v))).collect(),
        _ => Vec::new(),
    };
    let p2 = pool.clone();
    let fetch_one: FetchOne = Arc::new(move |r: &str| match raises.iter().find(|(k, _)| k == r) {
        Some((_, m)) => Err(format!("RuntimeError({})", py_repr(m))),
        None => p2.fetch_with_prior(r),
    });
    let mut out = Vec::new();
    for step in list(g(case, "steps")) {
        let n0 = gh.calls.lock().expect("calls").len();
        let live_calls = Mutex::new(Vec::new());
        let now = as_f64(g(step, "now"));
        let o = match s_of(g(step, "op")).unwrap_or("") {
            "clock" => {
                *clock.0.lock().expect("clock") = as_f64(g(step, "t")).expect("t");
                PyValue::Null
            }
            "rate_reset_at" => super::super::num(rate_reset_at(
                s_of(g(step, "err")).unwrap_or(""),
                now.expect("now"),
            )),
            "backing_off" => PyValue::Bool(pool.backing_off(now)),
            "gql_room" => int(pool.gql_room(now.expect("now"))),
            "gql_spend_n" => {
                let n = super::super::as_i64(g(step, "n")).expect("n");
                PyValue::List(
                    (0..n)
                        .map(|_| PyValue::Bool(pool.gql_spend(now.expect("now"))))
                        .collect(),
                )
            }
            "gh_json" => {
                let mut errs = Vec::new();
                let api = matches!(g(step, "api"), PyValue::Bool(true));
                let got = pool.0.gh_json(
                    &py_str(g(step, "repo")),
                    &strings(g(step, "args")),
                    api,
                    &mut errs,
                );
                let got = got.expect("gh_json raised").unwrap_or(PyValue::Null);
                PyValue::List(vec![
                    got,
                    PyValue::List(errs.into_iter().map(PyValue::Str).collect()),
                ])
            }
            "ttl" => int(ttl(g(step, "runs")) as usize),
            "merge_runs" => pool::merge_runs(g(step, "old"), g(step, "new")),
            "fetch_all" => {
                let repos = strings(g(step, "repos"));
                let wait = matches!(g(step, "wait"), PyValue::Bool(true));
                let opts = FetchOpts {
                    now,
                    fetch_one: Some(fetch_one.clone()),
                    wait,
                    cache_dir: cache.clone(),
                };
                let got = pool.fetch_all(&repos, opts);
                super::super::dict(vec![("rows", got.rows), ("meta", got.meta)])
            }
            "fetch_with_prior" => {
                let repo = py_str(g(step, "repo"));
                loads(&pool.fetch_with_prior(&repo).expect("fetch").to_json(&repo)).expect("json")
            }
            "file" => std::fs::read_to_string(&file).map_or(PyValue::Null, |t| s(&t)),
            "tmp_files" => {
                let mut names: Vec<String> = std::fs::read_dir(tmp.path())
                    .expect("list")
                    .flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .filter(|n| n.contains(".tmp"))
                    .collect();
                names.sort();
                PyValue::List(names.iter().map(|n| s(n)).collect())
            }
            "live_repos" => {
                let sc = g(step, "script").clone();
                let run = |argv: &[String]| script_run(&sc, &live_calls, argv);
                PyValue::List(
                    pool.live_repos(&run, now)
                        .into_iter()
                        .map(|r| s(&r))
                        .collect(),
                )
            }
            "discover_repos" => discover(step),
            other => panic!("unknown op {other}"),
        };
        let mut calls = gh.calls.lock().expect("calls")[n0..].to_vec();
        calls.extend(live_calls.into_inner().expect("calls"));
        out.push((
            dumps(&o, None, true),
            dumps(&PyValue::List(calls), None, true),
        ));
    }
    out
}

#[test]
fn refresh_matches_python_goldens() {
    let cases = fixture("cases.json");
    let want = fixture("expected.json");
    assert_eq!(list(&cases).len(), list(&want).len());
    for (case, exp) in list(&cases).iter().zip(list(&want)) {
        let name = py_str(g(case, "name"));
        let got = replay(case);
        let exp = list(g(exp, "results"));
        assert_eq!(got.len(), exp.len(), "case {name}");
        for (i, ((out, calls), e)) in got.iter().zip(exp).enumerate() {
            assert_eq!(out, &py_str(g(e, "out")), "case {name} step {i} out");
            assert_eq!(calls, &py_str(g(e, "calls")), "case {name} step {i} calls");
        }
    }
}

#[test]
fn remote_matches_the_python_pattern() {
    // Expected values printed by the frozen REMOTE.search on CPython 3.14.
    let cases = [
        ("ssh.github.com:o/r.git", Some(("o", "r"))),
        ("https://github.com/o/r", Some(("o", "r"))),
        ("url = https://github.com/o/r.git trailing", None),
        ("github-x:o/.git", Some(("o", ".git"))),
        ("https://gitlab.com/o/r", None),
        ("github.com/o/r.git.git \t", Some(("o", "r.git"))),
    ];
    for (text, want) in cases {
        let got = super::repos::remote(text);
        assert_eq!(
            got.as_ref().map(|(a, b)| (a.as_str(), b.as_str())),
            want,
            "{text}"
        );
    }
}

#[test]
fn fetch_all_treats_an_empty_cache_dir_as_unset() {
    // #12471: `cache_dir or _persist["dir"]`; an empty path must not become the cwd.
    let gh = Arc::new(ScriptGh {
        script: Mutex::new(Vec::new()),
        calls: Mutex::new(Vec::new()),
    });
    let pool = RefreshPool::with_workers(rig(), gh, Arc::new(TestClock(Mutex::new(0.0))), 1);
    let tmp = tempfile::tempdir().expect("tempdir");
    let opts = |d: PathBuf| FetchOpts {
        cache_dir: Some(d),
        ..FetchOpts::default()
    };
    pool.fetch_all(&[], opts(tmp.path().to_path_buf()));
    pool.fetch_all(&[], opts(PathBuf::new()));
    assert_eq!(pool.0.lock().persist_dir.as_deref(), Some(tmp.path()));
}
