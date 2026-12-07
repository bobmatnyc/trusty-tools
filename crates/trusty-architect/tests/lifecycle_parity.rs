//! #12287: the project-lifecycle goldens replay against the port.
//!
//! `fixtures/lifecycle/gen.py` drove `project_lifecycle.py`,
//! `project_lifecycle_ports.py` and `dashboard_lifecycle.py` at the P2 freeze
//! `0fbbc81eed` on synthetic worlds (real git, fake gh/tmux/tm/search/memory).
//! Each case's ops replay here on the same world through the same fakes;
//! every plan's `--json` text, render text, on_step events, exit code and
//! scrubbed token must match, and so must the world after (state, ledger,
//! manifests, paths, removed indexes, pushes, remote refs). Dashboard replies
//! compare as JSON values (the HTTP server serializes them). `DEPARTURES`
//! lists each case the port answers differently on purpose, with the check
//! that holds instead.

mod golden_source;
mod lifecycle_support;

use std::sync::{Arc, Mutex, mpsc};

use golden_source::source_problems;
use lifecycle_support::{Fake, FakeState, World, commit, ctx, git, world};
use serde_json::{Map, Value, json};
use trusty_architect::dashboard::canonical::python_pretty;
use trusty_architect::lifecycle::cli::{render, run};
use trusty_architect::lifecycle::dashboard::{CtxFactory, Lifecycle, RouteError, handle};
use trusty_architect::lifecycle::{Ctx, Index, Plan, execute, fingerprint, remote_ok};

fn golden() -> Value {
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/lifecycle/golden.json");
    serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
}

/// Cases where the port departs from the script; see the README.
const DEPARTURES: [&str; 1] = ["detached-head"];

/// Why: a golden is parity evidence only against the frozen scripts it came from.
/// What: `source` names the freeze commit and the three lifecycle scripts.
/// Test: this test.
#[test]
fn lifecycle_golden_records_its_source() {
    let g = golden();
    assert_eq!(source_problems(&g), Vec::<String>::new());
    for s in [
        "project_lifecycle.py",
        "project_lifecycle_ports.py",
        "dashboard_lifecycle.py",
    ] {
        assert!(g["source"]["scripts"].get(s).is_some(), "{s} has no source");
    }
    for (k, v) in g["git_env"].as_object().unwrap() {
        assert!(
            lifecycle_support::GIT_ENV.contains(&(k.as_str(), v.as_str().unwrap())),
            "{k}"
        );
    }
}

fn sub(v: &Value, w: &str) -> Value {
    match v {
        Value::String(s) => json!(s.replace("<W>", w)),
        Value::Array(a) => Value::Array(a.iter().map(|x| sub(x, w)).collect()),
        Value::Object(o) => Value::Object(o.iter().map(|(k, x)| (k.clone(), sub(x, w))).collect()),
        other => other.clone(),
    }
}

fn scrub_value(v: &Value, w: &str) -> Value {
    match v {
        Value::String(s) => json!(s.replace(w, "<W>")),
        Value::Array(a) => Value::Array(a.iter().map(|x| scrub_value(x, w)).collect()),
        Value::Object(o) => Value::Object(
            o.iter()
                .map(|(k, x)| (k.clone(), scrub_value(x, w)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn place(w: &World, rel: &str) -> String {
    if rel == "root" {
        w.root.clone()
    } else {
        format!("{}/{rel}", w.w)
    }
}

fn strs(v: &Value) -> Vec<String> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_str().unwrap().to_owned())
        .collect()
}

fn set_port(st: &mut FakeState, key: &str, v: &Value) {
    match key {
        "tmux" => st.tmux = strs(v),
        "sessions" => st.sessions = v.as_array().unwrap().clone(),
        "owner" => st.owner = v.as_str().map(str::to_owned),
        "swallow_push" => st.swallow_push = v.as_bool().unwrap(),
        "sessions_error" => st.sessions_error = v.as_str().map(str::to_owned),
        "search_error" => st.search_error = v.as_str().map(str::to_owned),
        "indexes" => {
            st.indexes = v
                .as_array()
                .unwrap()
                .iter()
                .map(|i| Index {
                    id: i["id"].as_str().unwrap().into(),
                    roots: strs(&i["roots"]),
                })
                .collect()
        }
        other => panic!("unknown port key {other}"),
    }
}

fn scrubbed_token(plan: &Plan, w: &str) -> Value {
    if plan.token.is_none() {
        return Value::Null;
    }
    let mut p = plan.clone();
    p.root = p.root.map(|r| r.replace(w, "<W>"));
    p.target = p.target.map(|t| t.replace(w, "<W>"));
    json!(fingerprint(&p))
}

fn plan_record(plan: &Plan, w: &str, events: &[Value]) -> Value {
    let (mut js, mut rd) = (python_pretty(&plan.to_value()), render(plan));
    if let Some(t) = &plan.token {
        js = js.replace(t.as_str(), "<TOKEN>");
        rd = rd.replace(t.as_str(), "<TOKEN>");
    }
    json!({"json": js.replace(w, "<W>"), "render": rd.replace(w, "<W>"), "token": scrubbed_token(plan, w),
           "events": events, "exit": if plan.ok == Some(true) { 0 } else { 2 }})
}

fn snapshot(w: &World, st: &FakeState) -> Value {
    let text = |p: String| {
        std::fs::read_to_string(p)
            .ok()
            .map(|t| t.replace(&w.w, "<W>"))
    };
    let mut mans = Map::new();
    let mut stack = vec![format!("{}/mem", w.w)];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = e.path().to_string_lossy().into_owned();
            if e.path().is_dir() {
                stack.push(p);
            } else if p.ends_with("/ARCHIVE-MANIFEST.json") {
                mans.insert(
                    p.replacen(&format!("{}/", w.w), "", 1),
                    json!(text(p.clone())),
                );
            }
        }
    }
    let exists: Map<String, Value> = [
        "work/o/proj",
        "archives/o/proj",
        "archives/_no-github/proj",
        "palaces/o-proj/kg.redb",
    ]
    .iter()
    .map(|p| {
        (
            (*p).to_owned(),
            json!(std::path::Path::new(&format!("{}/{p}", w.w)).exists()),
        )
    })
    .collect();
    let refs = std::process::Command::new("git")
        .args(["-C", &format!("{}/remote.git", w.w), "show-ref"])
        .output()
        .unwrap();
    json!({"state": text(format!("{}/state.json", w.w)), "ledger": text(format!("{}/ledger.jsonl", w.w)),
           "manifests": mans, "exists": exists, "removed": st.removed,
           "pushes": st.calls.iter().filter(|c| c[0] == "push").collect::<Vec<_>>(),
           "net": st.calls.iter().map(|c| c[0].clone()).collect::<Vec<_>>(),
           "remote_refs": String::from_utf8_lossy(&refs.stdout)})
}

/// The manifests with the `palace.json` entry masked: that file holds W, so
/// its size and hash differ between the Python world and this one. Each
/// text must still be `json.dumps(indent=2, sort_keys=True)` of itself.
fn norm_manifests(m: &Value) -> Value {
    let out: Map<String, Value> = m
        .as_object()
        .unwrap()
        .iter()
        .map(|(k, text)| {
            let text = text.as_str().unwrap();
            let mut v: Value = serde_json::from_str(text).unwrap();
            assert_eq!(
                python_pretty(&v),
                text,
                "{k} is not in the script's JSON shape"
            );
            if let Some(f) = v["files"].get_mut("palace.json") {
                *f = json!("<depends on W>");
            }
            (k.clone(), json!(python_pretty(&v)))
        })
        .collect();
    Value::Object(out)
}

fn after_diffs(name: &str, want: &Value, have: &Value, failures: &mut Vec<String>) {
    for (k, want) in want.as_object().unwrap() {
        let (want, have) = if k == "manifests" {
            (norm_manifests(want), norm_manifests(&have[k]))
        } else {
            (want.clone(), have[k].clone())
        };
        if want != have {
            failures.push(format!(
                "{name}.after.{k}:\n--- python\n{want}\n--- rust\n{have}"
            ));
        }
    }
}

fn run_case(c: &Value) -> (Vec<Value>, Value) {
    let w = world();
    let (fake, st) = Fake::new(&w);
    let events: Arc<Mutex<Vec<Value>>> = Arc::default();
    let mut cx: Ctx = ctx(&w, fake);
    let (ev, ww) = (Arc::clone(&events), w.w.clone());
    cx.on_step = Box::new(move |s| {
        ev.lock()
            .unwrap()
            .push(json!([s.step, s.status, s.detail.replace(&ww, "<W>")]));
    });
    let (mut results, mut last_token) = (Vec::new(), None::<String>);
    for op in c["ops"].as_array().unwrap() {
        let a: Vec<Value> = op
            .as_array()
            .unwrap()
            .iter()
            .map(|v| sub(v, &w.w))
            .collect();
        let s = |i: usize| a[i].as_str().unwrap().to_owned();
        match s(0).as_str() {
            "commit" => commit(&place(&w, &s(1)), &s(2), &s(3)),
            "git" => {
                let args: Vec<String> = a[2..]
                    .iter()
                    .map(|v| v.as_str().unwrap().to_owned())
                    .collect();
                git(
                    &place(&w, &s(1)),
                    &args.iter().map(String::as_str).collect::<Vec<_>>(),
                );
            }
            "clone_other" => {
                let ok = std::process::Command::new("git")
                    .args([
                        "clone",
                        "-q",
                        &format!("{}/remote.git", w.w),
                        &format!("{}/other", w.w),
                    ])
                    .envs(lifecycle_support::GIT_ENV)
                    .status()
                    .unwrap();
                assert!(ok.success());
            }
            "write" => {
                let p = place(&w, &s(1));
                std::fs::create_dir_all(std::path::Path::new(&p).parent().unwrap()).unwrap();
                std::fs::write(p, s(2)).unwrap();
            }
            "mkdir" => std::fs::create_dir_all(place(&w, &s(1))).unwrap(),
            "rename" => std::fs::rename(place(&w, &s(1)), place(&w, &s(2))).unwrap(),
            "rmdir" => std::fs::remove_dir(place(&w, &s(1))).unwrap(),
            "ports" => set_port(&mut st.lock().unwrap(), &s(1), &a[2]),
            "exec" => {
                let token = match a[4].as_str() {
                    Some("<DRY>") => last_token.clone(),
                    other => other.map(str::to_owned),
                };
                events.lock().unwrap().clear();
                let live = a[3].as_bool().unwrap();
                let plan =
                    execute(&mut cx, &s(1), &s(2), live, token.as_deref(), a[5].as_str()).unwrap();
                if !live {
                    last_token.clone_from(&plan.token);
                }
                results.push(plan_record(&plan, &w.w, &events.lock().unwrap()));
            }
            other => panic!("unknown op {other}"),
        }
    }
    let after = snapshot(&w, &st.lock().unwrap());
    (results, after)
}

/// Why: AC1, the module reproduces `project_lifecycle.py` on synthetic fixtures.
/// What: replays every golden case; a departure case checks its departure.
/// Test: this test.
#[test]
fn lifecycle_cases_match_the_goldens() {
    let g = golden();
    let mut failures = Vec::new();
    for c in g["cases"].as_array().unwrap() {
        let name = c["name"].as_str().unwrap();
        let (got, after) = run_case(c);
        if DEPARTURES.contains(&name) {
            let r = got[0]["render"].as_str().unwrap();
            assert!(
                r.contains(
                    "REFUSED [detached-head] HEAD is detached at a commit no branch contains"
                ),
                "{r}"
            );
            assert!(
                !c["results"][0]["render"]
                    .as_str()
                    .unwrap()
                    .contains("detached-head")
            );
            continue;
        }
        for (i, (want, have)) in c["results"]
            .as_array()
            .unwrap()
            .iter()
            .zip(&got)
            .enumerate()
        {
            for k in ["json", "render", "token", "events", "exit"] {
                if want[k] != have[k] {
                    failures.push(format!(
                        "{name}[{i}].{k}:\n--- python\n{}\n--- rust\n{}",
                        want[k], have[k]
                    ));
                }
            }
        }
        after_diffs(name, &c["after"], &after, &mut failures);
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

fn body(v: &Value) -> Map<String, Value> {
    v.as_object().unwrap().clone()
}

/// Why: AC1 for `dashboard_lifecycle.py`: plan, run, status and the route.
/// What: replays each dashboard case on one world; replies compare as JSON.
/// Test: this test.
#[test]
fn lifecycle_dashboard_matches_the_goldens() {
    let g = golden();
    let mut failures = Vec::new();
    for c in g["dash"].as_array().unwrap() {
        let name = c["name"].as_str().unwrap();
        let w = Arc::new(world());
        let (_, st) = Fake::new(&w);
        let factory: CtxFactory = {
            let (w, st) = (Arc::clone(&w), Arc::clone(&st));
            Arc::new(move || ctx(&w, Fake::sharing(&w, &st)))
        };
        let token = execute(&mut factory(), "archive", "o/proj", false, None, None)
            .unwrap()
            .token;
        let dtoken = execute(&mut factory(), "decommission", "o/proj", false, None, None)
            .unwrap()
            .token;
        let (tx, rx) = mpsc::channel::<()>();
        let tx = Mutex::new(tx);
        let lc = Lifecycle::new(
            Arc::clone(&factory),
            Arc::new(move || {
                let _ = tx.lock().unwrap().send(());
            }),
        );
        let gate = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        let mut got = Vec::new();
        for op in c["ops"].as_array().unwrap() {
            let a: Vec<Value> = op
                .as_array()
                .unwrap()
                .iter()
                .map(|v| sub(v, &w.w))
                .collect();
            match a[0].as_str().unwrap() {
                "gate" => st.lock().unwrap().gate = Some(Arc::clone(&gate)),
                "release" => {
                    *gate.0.lock().unwrap() = true;
                    gate.1.notify_all();
                }
                "wait" => {
                    rx.recv_timeout(std::time::Duration::from_secs(30)).unwrap();
                    got.push(json!({"op": "wait"}));
                }
                verb @ ("plan" | "run" | "status") => {
                    let mut b = body(&a[1]);
                    if b.get("token").and_then(Value::as_str) == Some("<PLAN>") {
                        let t = if b["action"] == "decommission" {
                            &dtoken
                        } else {
                            &token
                        };
                        b.insert("token".into(), json!(t));
                    }
                    let r = match verb {
                        "plan" => lc.plan(&b),
                        "run" => lc.run(&b),
                        _ => lc.status(&b),
                    };
                    got.push(match r {
                        Ok(v) => json!({"op": verb, "reply": scrub_value(&v, &w.w)}),
                        Err(RouteError::Refused(e)) => {
                            json!({"op": verb, "refused": [e.status, e.code, e.message]})
                        }
                        Err(RouteError::Internal(e)) => panic!("{name}: internal {e}"),
                    });
                }
                "handle" => {
                    let want = &c["results"][got.len()]["reply"];
                    let guard = want["guard"].clone();
                    let parts = strs(&a[2]);
                    let parts: Vec<&str> = parts.iter().map(String::as_str).collect();
                    let r = handle(
                        a[1].as_str().unwrap(),
                        &parts,
                        |_| {
                            guard.as_array().map(|g| {
                                (
                                    g[0].as_u64().unwrap() as u16,
                                    g[1].as_str().unwrap().into(),
                                    g[2].as_str().unwrap().into(),
                                )
                            })
                        },
                        a[3].as_str().unwrap().as_bytes(),
                        "csrf-test",
                        &lc,
                    );
                    got.push(json!({"op": "handle", "reply": {"guard": guard, "status": r.status,
                                                               "body": scrub_value(&r.body, &w.w)}}));
                }
                other => panic!("unknown op {other}"),
            }
        }
        for r in &mut got {
            for path in [&["reply", "token"][..], &["reply", "body", "token"][..]] {
                let slot = path.iter().try_fold(&mut *r, |v, k| v.get_mut(*k));
                if let Some(t) = slot.filter(|t| t.is_string()) {
                    *t = json!("<TOKEN>");
                }
            }
        }
        if c["results"] != Value::Array(got.clone()) {
            failures.push(format!(
                "{name}:\n--- python\n{}\n--- rust\n{}",
                c["results"],
                Value::Array(got)
            ));
        }
        if let Some(after) = c.get("after") {
            let have = snapshot(&w, &st.lock().unwrap());
            after_diffs(name, after, &have, &mut failures);
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

/// Why: argparse errors and help are part of the script's output.
/// What: each recorded argv runs through `cli::run`, which must not build a context.
/// Test: this test.
#[test]
fn lifecycle_cli_matches_the_goldens() {
    for c in golden()["cli"].as_array().unwrap() {
        let args = strs(&c["args"]);
        let out = run(&args, || Err("no context in an argparse case".into()));
        assert_eq!(
            (out.stdout.as_str(), out.stderr.as_str(), out.code),
            (
                c["stdout"].as_str().unwrap(),
                c["stderr"].as_str().unwrap(),
                c["code"].as_i64().unwrap() as i32
            ),
            "{args:?}"
        );
    }
}

/// Why: the remote check accepts and refuses exactly the URLs the script does.
/// What: `remote_ok` on each recorded url and label.
/// Test: this test.
#[test]
fn lifecycle_remote_ok_matches_the_goldens() {
    for c in golden()["remote_ok"].as_array().unwrap() {
        let got = remote_ok(c["url"].as_str(), c["label"].as_str().unwrap());
        assert_eq!(json!(got), c["result"], "{c}");
    }
}
