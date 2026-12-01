//! #12294 W3e-2: the il-archive goldens replay against the port.
//!
//! `fixtures/ilarchive/gen.py` ran the frozen `il-archive.py` (P2 freeze
//! `0fbbc81eed`) with `datetime.now` pinned, on synthetic worlds under one
//! temp dir: a dashboard store, a per-PM ledger, palace lines, an Architect
//! config and a stand-in memory command that logs its argv to `mem.log`.
//! Each run here rebuilds the world, runs `ilarchive::cli::run` at the same
//! time with the same argv and environment, and must match stdout, stderr,
//! the exit code and every file under the world afterwards.

mod golden_source;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use golden_source::source_problems;
use serde_json::Value;
use trusty_architect::FakeClock;
use trusty_architect::ilarchive::cli::{Deps, run};

/// `NOW` of the generator as Unix seconds.
const NOW: f64 = 1_792_216_800.0;

/// The dashboard store's lock file, relative to the world.
const STORE_LOCK: &str = "oq/.lock";

fn golden() -> Value {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ilarchive/golden.json");
    serde_json::from_str(&std::fs::read_to_string(p).expect("golden")).expect("json")
}

fn args_of(v: &Value, w: &str) -> Vec<String> {
    v.as_array()
        .expect("args")
        .iter()
        .map(|a| a.as_str().expect("arg").replace("<W>", w))
        .collect()
}

/// Every file under `root`, relative path to text with `root` written as `<W>`.
fn walk(root: &Path, w: &str) -> BTreeMap<String, String> {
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
                let text = std::fs::read_to_string(&p).expect("text").replace(w, "<W>");
                out.insert(rel, text);
            }
        }
    }
    out
}

fn build(files: &Value, w: &str) {
    for (rel, text) in files.as_object().expect("files") {
        let p = PathBuf::from(format!("{w}/{rel}"));
        std::fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
        std::fs::write(&p, text.as_str().expect("text").replace("<W>", w)).expect("write");
    }
}

/// Why: a golden is parity evidence only against the frozen script it came from.
/// What: `source` names the freeze and `il-archive.py` with the modules it loaded.
/// Test: this test.
#[test]
fn ilarchive_golden_records_its_source() {
    let g = golden();
    assert_eq!(source_problems(&g), Vec::<String>::new());
    for s in [
        "il-archive.py",
        "datg.py",
        "dashboard_store.py",
        "dashboard_derive.py",
    ] {
        assert!(g["source"]["scripts"].get(s).is_some(), "{s} has no source");
    }
}

/// Why: the port is a drop-in only if every recorded run answers as the script did.
/// What: replays each case's runs on a rebuilt world; see the module doc.
/// Test: this test.
#[test]
fn ilarchive_goldens_replay_against_the_port() {
    let g = golden();
    let mut problems = Vec::new();
    for case in g["cases"].as_array().expect("cases") {
        let name = case["name"].as_str().expect("name");
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().canonicalize().expect("canonical");
        let w = root.to_string_lossy().into_owned();
        build(&case["files"], &w);
        let environ: Vec<(String, String)> = case["env"]
            .as_object()
            .expect("env")
            .iter()
            .map(|(k, v)| (k.clone(), v.as_str().expect("v").replace("<W>", &w)))
            .collect();
        let lookup = |k: &str| environ.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
        let deps = Deps {
            clock: Arc::new(FakeClock::new(NOW)),
            env: &lookup,
            environ: &environ,
            checkout: None,
            cwd: &root,
        };
        for (i, want) in case["runs"].as_array().expect("runs").iter().enumerate() {
            let out = run(&args_of(&want["args"], &w), &deps);
            let tag = format!("{name} run {i}");
            let scrub = |s: &str| s.replace(&w, "<W>");
            let mut check = |what: &str, got: Value, exp: &Value| {
                if &got != exp {
                    problems.push(format!("{tag}: {what}:\n got {got}\nwant {exp}"));
                }
            };
            check("code", Value::from(out.code), &want["code"]);
            check("stdout", Value::String(scrub(&out.stdout)), &want["stdout"]);
            check("stderr", Value::String(scrub(&out.stderr)), &want["stderr"]);
            let got = walk(&root, &w);
            let exp = want["files"].as_object().expect("files");
            let keys: std::collections::BTreeSet<&String> = got.keys().chain(exp.keys()).collect();
            for k in keys {
                // The store lock holds the port's writer-class line (#12029 AC2,
                // `dashboard_golden.rs` skips it too): only its presence is compared.
                if k == STORE_LOCK {
                    check(
                        "store lock",
                        Value::Bool(got.contains_key(k)),
                        &Value::Bool(exp.contains_key(k)),
                    );
                    continue;
                }
                let g = got.get(k).map_or(Value::Null, |t| Value::String(t.clone()));
                check(&format!("file {k}"), g, exp.get(k).unwrap_or(&Value::Null));
            }
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// Why: a bad command line must read as the script's.
/// What: each recorded argparse case: help, missing and invalid arguments, extras.
/// Test: this test.
#[test]
fn ilarchive_cli_goldens_replay_against_the_port() {
    let root = PathBuf::from("/nonexistent-ilarchive");
    let deps = Deps {
        clock: Arc::new(FakeClock::new(NOW)),
        env: &|_| None,
        environ: &[],
        checkout: None,
        cwd: &root,
    };
    let mut problems = Vec::new();
    for want in golden()["cli"].as_array().expect("cli") {
        let args = args_of(&want["args"], "/w");
        if want["code"] != 2 && !args.iter().any(|a| a == "-h") {
            continue;
        }
        let out = run(&args, &deps);
        let got = (
            out.stdout.as_str(),
            out.stderr.as_str(),
            i64::from(out.code),
        );
        let exp = (
            want["stdout"].as_str().expect("out"),
            want["stderr"].as_str().expect("err"),
            want["code"].as_i64().expect("code"),
        );
        if got != exp {
            problems.push(format!("{args:?}: got {got:?} want {exp:?}"));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// Why: the shipped binary must route the verb to the port.
/// What: `trusty-architect-il-jobs il-archive pm-ledger prune --dry-run` on the
/// recorded world prints the recorded line; `il-archive` with no target exits 2.
/// Test: this test.
#[test]
fn the_binary_runs_il_archive() {
    let g = golden();
    let case = g["cases"]
        .as_array()
        .expect("cases")
        .iter()
        .find(|c| c["name"] == "pm-ledger-dry-run")
        .expect("case");
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().canonicalize().expect("canonical");
    let w = root.to_string_lossy().into_owned();
    build(&case["files"], &w);
    let bin = env!("CARGO_BIN_EXE_trusty-architect-il-jobs");
    let mut cmd = std::process::Command::new(bin);
    cmd.env_clear().current_dir(&root).arg("il-archive");
    cmd.args(args_of(&case["runs"][0]["args"], &w));
    for (k, v) in case["env"].as_object().expect("env") {
        cmd.env(k, v.as_str().expect("v").replace("<W>", &w));
    }
    let out = cmd.output().expect("run");
    // The binary reads the system clock, so the picked lines differ from the
    // recorded run; the verb, the project and the exit code are what it proves.
    assert!(
        String::from_utf8_lossy(&out.stdout).starts_with("dry-run: would archive pm-ledger proj: "),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert_eq!(out.status.code(), Some(0));
    let none = std::process::Command::new(bin)
        .env_clear()
        .arg("il-archive")
        .output()
        .expect("run");
    assert_eq!(none.status.code(), Some(2));
}
