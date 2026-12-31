//! The Python and Rust store writers racing on one dir-format store (#12717 PR3d).
//!
//! Why: with `architect-dashboard` on by default, the console's Rust serve
//! path and the vendored `dashboard-db.py` write the same store at once.
//! Both take the `flock` on `<root>/.lock`; this proves the pair loses no
//! write, leaves no torn or temporary file, never admits two writes on one
//! version, and claims every collection only as the `python` writer class.
//! What: pass 1 starts about 25 Rust `PUT /api/notes/<id>` creates (through
//! `Dashboard::handle`) and 25 `dashboard-db.py set` subprocesses on one
//! barrier, with disjoint ids, then reads every id back through a direct
//! Rust get and one Python `list`. Pass 2 races both writers on one shared
//! document with the same `if_version` each round; exactly one write per
//! round applies and the rest answer 409 (Rust) or exit 3 (Python).
//! Without python3 the test prints a `SKIP:` line and passes; with python3
//! and no scripts it panics. `ARCHITECT_SCRIPTS` overrides the script dir.
//! With `ARCHITECT_PARITY_GATE` set a missing python3 fails instead (#12294).
//! Test: `python_and_rust_writers_share_one_store`, `the_gate_names_a_missing_python`.

mod live_views_support;
mod python_gate;

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Barrier};
use std::thread;

use live_views_support::{live, options, serve_tree, sources};
use python_gate::{Tally, assert_gate_names, expect_exit, skip};
use serde_json::{Value, json};
use trusty_architect::dashboard::serve::{DashRequest, Dashboard, Views};

const HOST: &str = "127.0.0.1:7890";
const ORIGIN: &str = "http://127.0.0.1:7890";
const CSRF: &str = "X-Dash-Secrets-CSRF";
/// Creates per writer in pass 1.
const PER_WRITER: usize = 25;
/// Writers per side in each pass-2 round.
const RACERS: usize = 3;
/// Pass-2 rounds.
const ROUNDS: usize = 4;
const COLL: &str = "notes";

/// The vendored scripts dir, or `None` with a `SKIP:` line when python3 does not run.
fn scripts() -> Option<PathBuf> {
    let runs = Command::new("python3")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !runs {
        skip(
            "dashboard_two_writers::python_and_rust_writers_share_one_store",
            "python3 does not run",
        );
        return None;
    }
    let dir = std::env::var_os("ARCHITECT_SCRIPTS")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../trusty-mpm/src/assets/architect/scripts")
        });
    for f in ["dashboard-db.py", "dashboard_store.py"] {
        assert!(
            dir.join(f).is_file(),
            "python3 runs but {f} is missing under {}",
            dir.display()
        );
    }
    Some(dir)
}

/// One `dashboard-db.py --root <store> <args>` run.
fn py(scripts: &Path, store: &Path, args: &[&str]) -> Output {
    Command::new("python3")
        .arg(scripts.join("dashboard-db.py"))
        .arg("--root")
        .arg(store)
        .args(args)
        .env("DASHBOARD_FORMAT", "dir")
        .stdin(Stdio::null())
        .output()
        .expect("python3 spawns")
}

fn req(dash: &Dashboard, method: &str, target: &str, body: &str, token: &str) -> (u16, Value) {
    let mut headers: Vec<(String, String)> = vec![
        ("Host".into(), HOST.into()),
        ("Origin".into(), ORIGIN.into()),
    ];
    if method != "GET" {
        headers.push(("Content-Type".into(), "application/json".into()));
        headers.push(("Content-Length".into(), body.len().to_string()));
        headers.push((CSRF.into(), token.into()));
    }
    let r = DashRequest {
        method: method.into(),
        target: target.into(),
        headers,
    };
    let resp = dash.handle(r, body.as_bytes().to_vec());
    let text = String::from_utf8_lossy(&resp.body).into_owned();
    let v = serde_json::from_str(&text).unwrap_or_else(|_| json!({ "raw": text }));
    (resp.status, v)
}

/// A dashboard whose store is the empty dir `store`, and its CSRF token.
fn dashboard(root: &Path, store: &Path) -> (Dashboard, String) {
    let tree = serve_tree(root);
    let mut opts = options(
        &tree,
        vec![("architect".into(), tree.clone())],
        root.join("inbox"),
    );
    opts.store_root = store.to_path_buf();
    let views: Arc<dyn Views> = Arc::new(live(&opts, sources(root)));
    let dash = Dashboard::new(opts, views).expect("handler builds");
    let (status, body) = req(&dash, "POST", "/api/projects/session", "{}", "");
    assert_eq!(status, 200, "{body}");
    let token = body["csrf"].as_str().expect("csrf").to_owned();
    (dash, token)
}

/// Every file under `dir`.
fn files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        for e in std::fs::read_dir(&d).expect("read_dir") {
            let p = e.expect("entry").path();
            if p.is_dir() {
                todo.push(p);
            } else {
                out.push(p);
            }
        }
    }
    out
}

fn version(dash: &Dashboard, token: &str, id: &str) -> u64 {
    let (status, v) = req(dash, "GET", &format!("/api/{COLL}/{id}"), "", token);
    assert_eq!(status, 200, "{v}");
    v["version"].as_u64().expect("version")
}

/// Pass 1: disjoint creates from both writers at once, then every id visible to both readers.
/// Returns how many ids both readers saw.
fn pass_creates(scripts: &Path, store: &Path, dash: &Arc<Dashboard>, token: &str) -> usize {
    let gate = Arc::new(Barrier::new(2 * PER_WRITER));
    let mut handles = Vec::new();
    for i in 0..PER_WRITER {
        let (g, dash, token) = (Arc::clone(&gate), Arc::clone(dash), token.to_owned());
        handles.push(thread::spawn(move || {
            let body = json!({ "data": { "who": "rust", "n": i }, "if_version": 0 }).to_string();
            g.wait();
            let (status, v) = req(&dash, "PUT", &format!("/api/{COLL}/r{i:02}"), &body, &token);
            assert_eq!(status, 200, "rust create r{i:02}: {v}");
        }));
        let (g, scripts, store) = (Arc::clone(&gate), scripts.to_owned(), store.to_owned());
        handles.push(thread::spawn(move || {
            let data = json!({ "who": "python", "n": i }).to_string();
            let id = format!("p{i:02}");
            g.wait();
            let out = py(
                &scripts,
                &store,
                &["set", COLL, &id, "--json", &data, "--if-version", "0"],
            );
            expect_exit(
                &format!("python create {id}"),
                out.status.code(),
                &String::from_utf8_lossy(&out.stderr),
                &[0],
            );
        }));
    }
    for h in handles {
        h.join().expect("writer thread");
    }
    let ids: Vec<String> = (0..PER_WRITER)
        .flat_map(|i| [format!("r{i:02}"), format!("p{i:02}")])
        .collect();
    // Direct gets: the list memo may answer stale for up to LIST_MAX_AGE_NS.
    for id in &ids {
        assert_eq!(version(dash, token, id), 1, "rust reader sees {id}");
    }
    let out = py(scripts, store, &["list", COLL]);
    expect_exit(
        "python list",
        out.status.code(),
        &String::from_utf8_lossy(&out.stderr),
        &[0],
    );
    let listed: Value = serde_json::from_slice(&out.stdout).expect("python list is JSON");
    let seen: Vec<&str> = listed
        .as_array()
        .expect("list")
        .iter()
        .filter_map(|d| d["id"].as_str())
        .collect();
    for id in &ids {
        assert!(seen.contains(&id.as_str()), "python reader sees {id}");
    }
    assert_eq!(seen.len(), ids.len(), "no extra documents");
    seen.len()
}

/// One pass-2 round at `v`: every racer writes with `if_version` `v`; returns the applied count.
fn round(scripts: &Path, store: &Path, dash: &Arc<Dashboard>, token: &str, v: u64) -> usize {
    let gate = Arc::new(Barrier::new(2 * RACERS));
    let mut handles: Vec<thread::JoinHandle<bool>> = Vec::new();
    for i in 0..RACERS {
        let (g, dash, token) = (Arc::clone(&gate), Arc::clone(dash), token.to_owned());
        handles.push(thread::spawn(move || {
            let body = json!({ "data": { "rust": i }, "if_version": v }).to_string();
            g.wait();
            let (status, b) = req(
                &dash,
                "PATCH",
                &format!("/api/{COLL}/shared"),
                &body,
                &token,
            );
            assert!(status == 200 || status == 409, "rust update: {status} {b}");
            status == 200
        }));
        let (g, scripts, store) = (Arc::clone(&gate), scripts.to_owned(), store.to_owned());
        handles.push(thread::spawn(move || {
            let data = json!({ "python": i }).to_string();
            let vs = v.to_string();
            g.wait();
            let out = py(
                &scripts,
                &store,
                &[
                    "update",
                    COLL,
                    "shared",
                    "--json",
                    &data,
                    "--if-version",
                    &vs,
                ],
            );
            let code = out.status.code();
            // 3 is the version conflict of a lost race.
            let stderr = String::from_utf8_lossy(&out.stderr);
            expect_exit("python update", code, &stderr, &[0, 3]);
            code == Some(0)
        }));
    }
    handles
        .into_iter()
        .map(|h| h.join().expect("racer thread"))
        .filter(|ok| *ok)
        .count()
}

#[test]
fn python_and_rust_writers_share_one_store() {
    let Some(scripts) = scripts() else { return };
    let dir = tempfile::tempdir().expect("tempdir");
    let root = std::fs::canonicalize(dir.path()).expect("canonical root");
    let store = root.join("store");
    std::fs::create_dir_all(&store).expect("store dir");
    let (dash, token) = dashboard(&root, &store);
    let dash = Arc::new(dash);

    let mut tally = Tally::new(
        "dashboard_two_writers::python_and_rust_writers_share_one_store",
        &["dashboard-db.py set", "dashboard-db.py update"],
    );
    let both = pass_creates(&scripts, &store, &dash, &token);
    tally.add("dashboard-db.py set", both);

    let seed = json!({ "data": { "seed": true }, "if_version": 0 }).to_string();
    let (status, b) = req(&dash, "PUT", &format!("/api/{COLL}/shared"), &seed, &token);
    assert_eq!(status, 200, "{b}");
    let mut successes = 1;
    for _ in 0..ROUNDS {
        let v = version(&dash, &token, "shared");
        let applied = round(&scripts, &store, &dash, &token, v);
        assert_eq!(applied, 1, "exactly one write applies on version {v}");
        successes += applied;
        tally.add("dashboard-db.py update", 1);
    }
    let shown = u64::try_from(successes).expect("small");
    assert_eq!(
        version(&dash, &token, "shared"),
        shown,
        "final version counts the successes"
    );

    let all = files(&store);
    let mut claims = Vec::new();
    for p in &all {
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        assert!(
            !name.ends_with(".tmp"),
            "leftover temp file {}",
            p.display()
        );
        if name == ".lock" {
            let text = std::fs::read_to_string(p).expect("lock readable");
            claims.extend(
                text.lines()
                    .filter(|l| l.starts_with("writer "))
                    .map(str::to_owned),
            );
            continue;
        }
        let bytes = std::fs::read(p).expect("doc readable");
        serde_json::from_slice::<Value>(&bytes)
            .unwrap_or_else(|e| panic!("{} does not parse: {e}", p.display()));
    }
    assert!(!claims.is_empty(), "the Rust writer claimed its collection");
    for c in &claims {
        assert!(
            c.starts_with("writer python "),
            "claim {c:?} is not the python class"
        );
    }
    tally.finish();
}

/// #12294: a gate run with no python3 on `PATH` fails and names it; a plain run skips.
#[test]
fn the_gate_names_a_missing_python() {
    let empty = tempfile::tempdir().expect("tempdir");
    assert_gate_names(
        "python_and_rust_writers_share_one_store",
        &[],
        &[("PATH", empty.path())],
        "python3 does not run",
    );
}
