//! Goldens of `dashboard_harness.py` at the W5b freeze: the `harness`
//! section of `tests/fixtures/serve/expected.json`, written by
//! `tests/fixtures/serve/record.py` from direct calls of the frozen module
//! over a temp copy of `tests/fixtures/serve/tree` (inputs and outputs).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::HarnessState;
use super::build::{Input, build};
use super::files::read_json;
use super::status::{
    architect_state, fleet_status, map_state, resolve_target, session_status, tmux_sessions,
};
use super::text::{doc_denied, one_line, scrub};
use crate::pyjson_load::{PyInt, PyValue, loads};
use crate::pyval::{dumps, get};

const MTIME: u64 = 4_070_908_800;

fn serve_fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/serve")
}

fn golden() -> PyValue {
    let text = std::fs::read_to_string(serve_fixture().join("expected.json")).expect("golden");
    let all = loads(&text).expect("golden JSON");
    get(&all, "harness").cloned().expect("harness section")
}

fn set_mtime(p: &Path) {
    let t = std::time::UNIX_EPOCH + Duration::from_secs(MTIME);
    std::fs::File::open(p)
        .expect("open")
        .set_modified(t)
        .expect("mtime");
}

fn copy_tree(src: &Path, dst: &Path) {
    std::fs::create_dir_all(dst).expect("mkdir");
    for e in std::fs::read_dir(src).expect("read_dir") {
        let e = e.expect("entry");
        let to = dst.join(e.file_name());
        if e.file_type().expect("type").is_dir() {
            copy_tree(&e.path(), &to);
        } else {
            std::fs::copy(e.path(), &to).expect("copy");
        }
        set_mtime(&to);
    }
}

fn list(v: &PyValue) -> &[PyValue] {
    match v {
        PyValue::List(l) => l,
        _ => panic!("not a list"),
    }
}

fn st(v: &PyValue) -> &str {
    match v {
        PyValue::Str(s) => s,
        _ => panic!("not a string"),
    }
}

fn pairs(v: &PyValue) -> Vec<(String, String)> {
    match v {
        PyValue::Dict(p) => p
            .iter()
            .map(|(k, x)| (k.clone(), st(x).to_owned()))
            .collect(),
        _ => panic!("not a dict"),
    }
}

fn num(v: &PyValue) -> f64 {
    super::status::num(v).expect("number")
}

struct Golden {
    inputs: PyValue,
    cases: PyValue,
    now: f64,
}

impl Golden {
    fn load() -> Self {
        let g = golden();
        Self {
            inputs: get(&g, "inputs").cloned().expect("inputs"),
            cases: get(&g, "cases").cloned().expect("cases"),
            now: num(get(&g, "now").expect("now")),
        }
    }

    fn input(&self, k: &str) -> &PyValue {
        get(&self.inputs, k).expect("input")
    }

    /// The recorded `json.dumps` text of a case.
    fn want(&self, k: &str) -> String {
        st(get(&self.cases, k).unwrap_or_else(|| panic!("case {k}"))).to_owned()
    }

    fn check(&self, k: &str, got: &PyValue, bad: &mut Vec<String>) {
        let got = dumps(got, None, true);
        let want = self.want(k);
        if got != want {
            bad.push(format!("{k}\n  got  {got}\n  want {want}"));
        }
    }
}

fn s(v: &str) -> PyValue {
    PyValue::Str(v.to_owned())
}

/// `build`, `doc_diff`, `fleet_status` and a later build, in the recorder's
/// order over one [`HarnessState`].
#[test]
fn harness_build_matches_python() {
    let g = Golden::load();
    let dir = tempfile::tempdir().expect("tempdir");
    let tree = dir.path().join("tree");
    copy_tree(&serve_fixture().join("tree"), &tree);
    let (inbox, claude) = (tree.join("inbox"), tree.join("claude"));
    let state = HarnessState::default();
    let tmux: BTreeSet<String> = list(g.input("tmux"))
        .iter()
        .map(|x| st(x).to_owned())
        .collect();
    let archctx = loads(r#"{"ctx_k": 120.5, "approach_k": 150, "bar_k": 180}"#).expect("ctx");
    let arch = move |_: &Path, root: Option<&str>| -> Result<PyValue, String> {
        let PyValue::Dict(mut p) = archctx.clone() else {
            return Err("ctx".into());
        };
        p.push(("root".into(), root.map_or(PyValue::Null, s)));
        Ok(PyValue::Dict(p))
    };
    let (cwds, roots) = (pairs(g.input("project_cwds")), pairs(g.input("roots")));
    let (sleeping, null) = (s("sleeping"), PyValue::Null);
    let run = |now: f64, fast: bool, with_tmux: bool| {
        let inp = Input {
            inbox: &inbox,
            projects_dir: &claude,
            sessions: list(g.input("sessions")),
            items: list(g.input("items")),
            goals: list(g.input("goals")),
            project_cwds: &cwds,
            roots: &roots,
            user_state: if fast { &null } else { &sleeping },
            tmux: with_tmux.then_some(&tmux),
            fast,
            now,
            architect_ctx: &arch,
        };
        build(&state, &inp).expect("build")
    };
    let mut bad = Vec::new();
    let full = run(g.now, false, true);
    g.check("build", &full, &mut bad);
    g.check("build_fast", &run(g.now, true, false), &mut bad);
    for d in list(get(&full, "docs").expect("docs")) {
        let id = st(get(d, "id").expect("id"));
        let got = state.doc_diff(id).map(|t| loads(&t).expect("diff JSON"));
        g.check(
            &format!("diff:{id}"),
            &got.unwrap_or(PyValue::Null),
            &mut bad,
        );
    }
    assert!(state.doc_diff("000000000000").is_none());
    g.check("diff:unknown", &PyValue::Null, &mut bad);
    g.check("build_later", &run(g.now + 7200.0, false, true), &mut bad);
    let live = read_json(&inbox.join("dashboard-live.json")).unwrap_or(PyValue::Null);
    let sessions = list(g.input("sessions"));
    g.check(
        "fleet",
        &fleet_status(sessions, Some(&tmux), &live, g.now),
        &mut bad,
    );
    g.check(
        "fleet_no_tmux",
        &fleet_status(sessions, None, &live, g.now),
        &mut bad,
    );
    g.check(
        "fleet_no_live",
        &fleet_status(sessions, None, &PyValue::Null, g.now),
        &mut bad,
    );
    assert!(
        bad.is_empty(),
        "{} harness cases differ:\n{}",
        bad.len(),
        bad.join("\n\n")
    );
}

/// #12718: one timed build over the golden fixture on a clock that moves
/// 3 ms per read, its snapshot checked equal to the untimed build's.
fn timed_build(fast: bool) -> super::timing::Timing {
    let g = Golden::load();
    let dir = tempfile::tempdir().expect("tempdir");
    let tree = dir.path().join("tree");
    copy_tree(&serve_fixture().join("tree"), &tree);
    let (inbox, claude) = (tree.join("inbox"), tree.join("claude"));
    let arch = |_: &Path, _: Option<&str>| loads(r#"{"ctx_k": 1}"#).map_err(|e| e.py_str());
    let (cwds, roots) = (pairs(g.input("project_cwds")), pairs(g.input("roots")));
    let null = PyValue::Null;
    let inp = Input {
        inbox: &inbox,
        projects_dir: &claude,
        sessions: list(g.input("sessions")),
        items: list(g.input("items")),
        goals: list(g.input("goals")),
        project_cwds: &cwds,
        roots: &roots,
        user_state: &null,
        tmux: None,
        fast,
        now: g.now,
        architect_ctx: &arch,
    };
    let clock = super::timing::stepping(3);
    let mut t = super::timing::StageTimer::new(&clock);
    let got = super::build::build_timed(&HarnessState::default(), &inp, &mut t).expect("timed");
    let want = build(&HarnessState::default(), &inp).expect("untimed");
    assert_eq!(dumps(&got, None, true), dumps(&want, None, true));
    t.finish(if fast { "harness_fast" } else { "harness" })
}

/// The line's `key=value` pairs, after the `harness rebuild` prefix.
fn fields(line: &str) -> Vec<(String, String)> {
    let rest = line.strip_prefix("harness rebuild ").expect("prefix");
    rest.split(' ')
        .map(|kv| {
            let (k, v) = kv.split_once('=').expect("key=value");
            (k.to_owned(), v.to_owned())
        })
        .collect()
}

const TIMING_KEYS: [&str; 11] = [
    "kind",
    "total_ms",
    "store_ms",
    "tmux_ms",
    "inbox_ms",
    "name_dirs_ms",
    "agents_ms",
    "docs_ms",
    "archctx_ms",
    "il_ms",
    "rest_ms",
];

/// #12718: every key once, in order; the parts sum to the total; each stage
/// `build_timed` times was measured.
#[test]
fn harness_timing_names_every_stage_once() {
    let line = timed_build(false).line();
    let f = fields(&line);
    let keys: Vec<&str> = f.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(keys, TIMING_KEYS, "{line}");
    let val = |k: &str| f.iter().find(|(x, _)| x == k).map(|(_, v)| v.as_str());
    assert_eq!(val("kind"), Some("harness"));
    let ms = |k: &str| val(k).and_then(|v| v.parse::<u128>().ok());
    for k in [
        "inbox_ms",
        "name_dirs_ms",
        "agents_ms",
        "docs_ms",
        "archctx_ms",
    ] {
        assert!(ms(k).is_some_and(|n| n > 0), "{k} not measured: {line}");
    }
    // `snapshot` times store and tmux and the fleet build times il; none
    // runs inside `build_timed`.
    for k in ["store_ms", "tmux_ms", "il_ms"] {
        assert_eq!(val(k), Some("skip"), "{line}");
    }
    let parts: u128 = TIMING_KEYS[2..].iter().filter_map(|k| ms(k)).sum();
    assert_eq!(Some(parts), ms("total_ms"), "{line}");
}

/// #12718: the fast build marks the docs scan `skip`, with the same keys.
#[test]
fn harness_timing_fast_build_skips_docs() {
    let line = timed_build(true).line();
    let f = fields(&line);
    let keys: Vec<&str> = f.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(keys, TIMING_KEYS, "{line}");
    assert!(line.contains(" kind=harness_fast "), "{line}");
    assert!(line.contains(" docs_ms=skip "), "{line}");
    assert!(!line.contains(" agents_ms=skip "), "{line}");
}

/// `session_status`, `map_state`, `architect_state`, `resolve_target` and
/// `tmux_sessions` over the recorded input tables.
#[test]
fn harness_status_matches_python() {
    let g = Golden::load();
    let mut bad = Vec::new();
    let got: Vec<PyValue> = list(g.input("session_status"))
        .iter()
        .map(|c| {
            let c = list(c);
            let b = |v: &PyValue| matches!(v, PyValue::Bool(true));
            s(session_status(&c[0], b(&c[1]), &c[2], b(&c[3])))
        })
        .collect();
    g.check("session_status", &PyValue::List(got), &mut bad);
    let got: Vec<PyValue> = list(g.input("map_state"))
        .iter()
        .map(|c| {
            let c = list(c);
            let ags: Vec<&str> = list(&c[4]).iter().map(st).collect();
            let b = |v: &PyValue| matches!(v, PyValue::Bool(true));
            s(map_state(&c[0], &c[1], &c[2], b(&c[3]), &ags, b(&c[5])))
        })
        .collect();
    g.check("map_state", &PyValue::List(got), &mut bad);
    let got: Vec<PyValue> = list(g.input("architect_state"))
        .iter()
        .map(|c| {
            let c = list(c);
            s(architect_state(num(&c[0]), num(&c[1]), &c[2], g.now))
        })
        .collect();
    g.check("architect_state", &PyValue::List(got), &mut bad);
    let got: Vec<PyValue> = list(g.input("resolve"))
        .iter()
        .map(|c| {
            let c = list(c);
            let names: Vec<String> = list(&c[1]).iter().map(|x| st(x).to_owned()).collect();
            s(&resolve_target(st(&c[0]), &names))
        })
        .collect();
    g.check("resolve", &PyValue::List(got), &mut bad);
    let got: Vec<PyValue> = list(g.input("tmux_runs"))
        .iter()
        .map(|c| {
            let run = || match c {
                PyValue::List(x) => Ok((
                    num(&x[0]) as i32,
                    st(&x[1]).to_owned(),
                    st(&x[2]).to_owned(),
                )),
                _ => Err(std::io::Error::other("tmux not found")),
            };
            tmux_sessions(&run).map_or(PyValue::Null, |set| {
                PyValue::List(set.iter().map(|x| s(x)).collect())
            })
        })
        .collect();
    g.check("tmux_runs", &PyValue::List(got), &mut bad);
    assert!(
        bad.is_empty(),
        "{} status cases differ:\n{}",
        bad.len(),
        bad.join("\n\n")
    );
}

/// `one_line`, `_scrub`, `_doc_denied`, `unified_diff`, `doc_title` and
/// `file_loc` over the recorded inputs.
#[test]
fn harness_text_matches_python() {
    let g = Golden::load();
    let mut bad = Vec::new();
    let got: Vec<PyValue> = list(g.input("one_line"))
        .iter()
        .map(|c| {
            let c = list(c);
            s(&one_line(Some(&c[0]), num(&c[1]) as usize))
        })
        .collect();
    g.check("one_line", &PyValue::List(got), &mut bad);
    let got: Vec<PyValue> = list(g.input("scrub"))
        .iter()
        .map(|c| s(&scrub(Some(c))))
        .collect();
    g.check("scrub", &PyValue::List(got), &mut bad);
    let got: Vec<PyValue> = list(g.input("denied"))
        .iter()
        .map(|c| PyValue::Bool(doc_denied(st(c))))
        .collect();
    g.check("denied", &PyValue::List(got), &mut bad);
    let got: Vec<PyValue> = list(g.input("unified_diff"))
        .iter()
        .map(|c| {
            let c = list(c);
            let (a, b) = (
                crate::pystr::splitlines(st(&c[0])),
                crate::pystr::splitlines(st(&c[1])),
            );
            s(&super::difflib::unified_diff(&a, &b, 2).join("\n"))
        })
        .collect();
    g.check("unified_diff", &PyValue::List(got), &mut bad);
    let dir = tempfile::tempdir().expect("tempdir");
    let tree = dir.path().join("tree");
    copy_tree(&serve_fixture().join("tree"), &tree);
    let mut docs = super::docs::DocState::default();
    let path = |c: &PyValue| tree.join(st(c)).to_string_lossy().into_owned();
    let got: Vec<PyValue> = list(g.input("titles"))
        .iter()
        .map(|c| s(&docs.meta.title(&path(c))))
        .collect();
    g.check("titles", &PyValue::List(got), &mut bad);
    let got: Vec<PyValue> = list(g.input("locs"))
        .iter()
        .map(|c| {
            docs.meta
                .loc(&path(c))
                .map_or(PyValue::Null, |n| PyValue::Int(PyInt::Small(n)))
        })
        .collect();
    g.check("locs", &PyValue::List(got), &mut bad);
    assert!(
        bad.is_empty(),
        "{} text cases differ:\n{}",
        bad.len(),
        bad.join("\n\n")
    );
}
