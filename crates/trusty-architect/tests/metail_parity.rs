//! #12294 W3e-3: the meta_il goldens replay against the port.
//!
//! `fixtures/metail/gen.py` ran the frozen `meta_il.py` (freeze
//! `57cb71a473`) with its clock pinned: per case a sequence of `ensure`,
//! `update` and `tasks` calls on a synthetic ledger at `<W>/il`. Each case
//! here rebuilds the world and makes the same calls through `metail`; every
//! result (or exception class and first argument) and every file under the
//! world afterwards must match. A message the script took from Python's JSON
//! decoder is compared up to the decoder's text.

mod golden_source;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use golden_source::source_problems;
use serde_json::Value;
use trusty_architect::FakeClock;
use trusty_architect::il::{Json, Where};
use trusty_architect::metail::{MetaError, ensure, tasks, update};

fn golden() -> Value {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/metail/golden.json");
    serde_json::from_str(&std::fs::read_to_string(p).expect("golden")).expect("json")
}

fn walk(root: &Path) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).expect("read_dir").flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else {
                let rel = p
                    .strip_prefix(root)
                    .expect("rel")
                    .to_string_lossy()
                    .into_owned();
                out.insert(rel, std::fs::read_to_string(&p).expect("text"));
            }
        }
    }
    out
}

fn to_json(v: &Value) -> Json {
    Json::parse(&v.to_string()).expect("json")
}

fn from_json(v: &Json) -> Value {
    serde_json::from_str(&v.dump()).expect("value")
}

fn error(e: &MetaError) -> Value {
    serde_json::json!({"error": e.class(), "message": e.to_string()})
}

/// The recorded outcome, with a JSON decoder's message cut to the text the port shares.
fn outcome(v: &Value) -> Value {
    let mut out = serde_json::json!({});
    if let Some(r) = v.get("result") {
        out["result"] = r.clone();
    }
    if let Some(e) = v.get("error") {
        out["error"] = e.clone();
        out["message"] = v["message"].clone();
    }
    out
}

fn decoder_cut(v: &mut Value) {
    if let Some(m) = v.get("message").and_then(Value::as_str)
        && m.starts_with("state.json malformed (")
        && !m.starts_with("state.json malformed (bad shape)")
    {
        v["message"] =
            Value::String("state.json malformed (<decoder>); refusing to write".to_owned());
    }
}

/// Why: a golden is parity evidence only against the frozen script it came from.
/// What: `source` names the freeze and `meta_il.py` with the modules it ran.
/// Test: this test.
#[test]
fn metail_golden_records_its_source() {
    let g = golden();
    assert_eq!(source_problems(&g), Vec::<String>::new());
    for s in [
        "meta_il.py",
        "datg_store.py",
        "ids36.py",
        "meta_registry.py",
    ] {
        assert!(g["source"]["scripts"].get(s).is_some(), "{s} has no source");
    }
}

/// Why: the port is a drop-in only if every recorded call answers and writes as the script did.
/// What: replays each case's calls on a rebuilt world; see the module doc.
/// Test: this test.
#[test]
fn metail_goldens_replay_against_the_port() {
    let g = golden();
    let clock = FakeClock::new(g["epoch"].as_f64().expect("epoch"));
    let mut problems = Vec::new();
    for case in g["cases"].as_array().expect("cases") {
        let name = case["name"].as_str().expect("name");
        let dir = tempfile::tempdir().expect("tempdir");
        let w = dir.path().canonicalize().expect("canonical");
        for (rel, text) in case["files"].as_object().expect("files") {
            let p = w.join(rel);
            std::fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
            std::fs::write(&p, text.as_str().expect("text")).expect("write");
        }
        let at = Where {
            project: w.join("il"),
            ..Where::default()
        };
        let ops = case["ops"].as_array().expect("ops");
        for (i, (op, want)) in ops
            .iter()
            .zip(case["runs"].as_array().expect("runs"))
            .enumerate()
        {
            let got = match op["op"].as_str().expect("op") {
                "ensure" => {
                    let entries: Vec<Json> = op["entries"]
                        .as_array()
                        .expect("entries")
                        .iter()
                        .map(to_json)
                        .collect();
                    let now = op["now"].as_str().expect("now");
                    ensure(&at, &entries, now, &clock)
                        .map_or_else(|e| error(&e), |n| serde_json::json!({"result": n}))
                }
                "update" => {
                    let pairs: Vec<(String, Json)> = op["fields"]
                        .as_array()
                        .expect("fields")
                        .iter()
                        .map(|p| (p[0].as_str().expect("key").to_owned(), to_json(&p[1])))
                        .collect();
                    let fields: Vec<(&str, Json)> =
                        pairs.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
                    let eid = op["eid"].as_str().expect("eid");
                    update(&at, eid, &fields, &clock)
                        .map_or_else(|e| error(&e), |()| serde_json::json!({"result": null}))
                }
                _ => {
                    let list: Vec<Value> = tasks(&at)
                        .iter()
                        .map(|(k, t)| serde_json::json!([k, from_json(t)]))
                        .collect();
                    serde_json::json!({"result": list})
                }
            };
            let (mut got, mut exp) = (got, outcome(want));
            decoder_cut(&mut got);
            decoder_cut(&mut exp);
            if got != exp {
                problems.push(format!("{name} op {i}: got {got}\nwant {exp}"));
            }
            let files = walk(&w);
            let exp_files = want["files"].as_object().expect("files");
            let keys: BTreeSet<&String> = files.keys().chain(exp_files.keys()).collect();
            for k in keys {
                let gv = files
                    .get(k)
                    .map_or(Value::Null, |t| Value::String(t.clone()));
                let ev = exp_files.get(k).cloned().unwrap_or(Value::Null);
                if gv != ev {
                    problems.push(format!("{name} op {i}: file {k}:\n got {gv}\nwant {ev}"));
                }
            }
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}
