//! #12294 W3e-3: the il_dashboard_sync goldens replay against the port.
//!
//! `fixtures/ilsync/gen.py` ran the frozen `il_dashboard_sync.py` (freeze
//! `8f07e79e0f`, #12294) with `datetime.now` pinned, on synthetic worlds: an IL as
//! `datg show` prints it, an archive, a dashboard item list, PM ledgers, a
//! tm session file, and shell stand-ins for datg and dashboard-db that log
//! every call (argv and `DASHBOARD_ROOT`) to `calls.log`. Each run here
//! rebuilds the world, runs `ilsync::cli::run` at the same time with the
//! same argv and environment, and must match stdout, stderr, the exit code
//! and every file under the world afterwards (the calls, with every JSON
//! body sent, included). Where the script raised, its traceback is not
//! compared: the port prints the exception's last line, `<Class>: <message>`.

mod golden_source;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use golden_source::source_problems;
use serde_json::Value;
use trusty_architect::FakeClock;
use trusty_architect::ilsync::cli::{Deps, run};
use trusty_architect::ilsync::docs::default_goal;
use trusty_architect::ilsync::{PREFIX, lock_path};

/// `NOW` of the generator as Unix seconds.
const NOW: f64 = 1_792_216_800.0;

/// The generator's made-up ledger code (`PREFIX` in `gen.py`), passed as `Deps::prefix`.
const SYNTHETIC: &str = "zq-";

/// The golden with the script's default goal, written `<DEFAULT_GOAL>`, filled in.
fn golden() -> Value {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ilsync/golden.json");
    let text = std::fs::read_to_string(p).expect("golden");
    serde_json::from_str(&text.replace("<DEFAULT_GOAL>", &default_goal())).expect("json")
}

/// Every file under `root`, `root` written as `<W>`.
fn walk(root: &Path, w: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).expect("read_dir").flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
                continue;
            }
            let rel = p
                .strip_prefix(root)
                .expect("rel")
                .to_string_lossy()
                .into_owned();
            out.insert(
                rel,
                std::fs::read_to_string(&p).expect("text").replace(w, "<W>"),
            );
        }
    }
    out
}

struct World {
    _dir: tempfile::TempDir,
    root: PathBuf,
    w: String,
    env: Vec<(String, String)>,
}

fn build(g: &Value, case: &Value) -> World {
    let dir = tempfile::tempdir().expect("tempdir");
    let base = dir.path().canonicalize().expect("canonical");
    // Every generator world path has `w_len` characters, so text the script
    // cuts at a fixed length cuts the same way here.
    let len = usize::try_from(g["w_len"].as_u64().expect("w_len")).expect("len");
    let pad = len
        .checked_sub(base.to_string_lossy().chars().count() + 1)
        .expect("the temp dir path is longer than the golden's w_len");
    let root = base.join("w".repeat(pad));
    std::fs::create_dir(&root).expect("mkdir");
    let w = root.to_string_lossy().into_owned();
    for (rel, text) in case["files"].as_object().expect("files") {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
        std::fs::write(&p, text.as_str().expect("text").replace("<W>", &w)).expect("write");
    }
    let env = case["env"]
        .as_object()
        .expect("env")
        .iter()
        .filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.replace("<W>", &w))))
        .collect();
    World {
        _dir: dir,
        root,
        w,
        env,
    }
}

fn args_of(v: &Value, w: &str) -> Vec<String> {
    v.as_array()
        .expect("args")
        .iter()
        .map(|a| a.as_str().expect("arg").replace("<W>", w))
        .collect()
}

/// The hash in the lock file name of `store`.
fn lock_name(store: &str, env: &dyn Fn(&str) -> Option<String>) -> String {
    let name = lock_path(store, env)
        .file_name()
        .expect("name")
        .to_string_lossy()
        .into_owned();
    name.trim_start_matches("il_dashboard_sync-")
        .trim_end_matches(".lock")
        .to_owned()
}

/// The script's stderr with a traceback reduced to what the port prints:
/// the text before it and the exception from its last `<Class>: ` line on.
fn expected_stderr(s: &str) -> String {
    let Some(at) = s.find("Traceback (most recent call last):") else {
        return s.to_owned();
    };
    let tail = &s[at..];
    let exc = tail
        .match_indices('\n')
        .map(|(i, _)| i + 1)
        .rev()
        .find(|&i| {
            let rest = &tail[i..];
            rest.split(": ")
                .next()
                .is_some_and(|c| !c.is_empty() && !c.starts_with(' ') && c.ends_with("Error"))
        })
        .unwrap_or(tail.len());
    format!("{}{}", &s[..at], &tail[exc..])
}

/// Why: a golden is parity evidence only against the frozen script it came from.
/// What: `source` names the freeze and `il_dashboard_sync.py` with the modules it ran.
/// Test: this test.
#[test]
fn ilsync_golden_records_its_source() {
    let g = golden();
    assert_eq!(source_problems(&g), Vec::<String>::new());
    for s in [
        "il_dashboard_sync.py",
        "datg.py",
        "il_remind.py",
        "task_steer.py",
    ] {
        assert!(g["source"]["scripts"].get(s).is_some(), "{s} has no source");
    }
}

/// Why: the port is a drop-in only if every recorded run answers and writes as the script did.
/// What: replays each case's runs on a rebuilt world; see the module doc.
/// Test: this test.
#[test]
fn ilsync_goldens_replay_against_the_port() {
    let g = golden();
    let mut problems = Vec::new();
    for case in g["cases"].as_array().expect("cases") {
        let name = case["name"].as_str().expect("name");
        let world = build(&g, case);
        let w = world.w.clone();
        let lookup = |k: &str| {
            world
                .env
                .iter()
                .find(|(n, _)| n == k)
                .map(|(_, v)| v.clone())
        };
        let clock = FakeClock::new(NOW);
        let deps = Deps {
            clock: &clock,
            env: &lookup,
            environ: &world.env,
            checkout: Some(&world.root),
            datg: Vec::new(),
            dashboard: Vec::new(),
            lock_wait: Duration::from_secs(5),
            prefix: SYNTHETIC,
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
            let err = expected_stderr(want["stderr"].as_str().expect("stderr"));
            check(
                "stderr",
                Value::String(scrub(&out.stderr)),
                &Value::String(err),
            );
            let exp = want["files"].as_object().expect("files");
            // The generator names the lock of DASHBOARD_ROOT `<HASH>` and of a `--root` store `<HASH:root>`.
            let args = args_of(&want["args"], &w);
            let mut names = Vec::new();
            if let Some(i) = args
                .iter()
                .position(|a| a == "--root")
                .filter(|i| i + 1 < args.len())
            {
                names.push((lock_name(&args[i + 1], &lookup), "<HASH:root>"));
            }
            if let Some(store) = lookup("DASHBOARD_ROOT") {
                names.push((lock_name(&store, &lookup), "<HASH>"));
            }
            let got: BTreeMap<String, String> = walk(&world.root, &w)
                .into_iter()
                .map(|(k, v)| {
                    (
                        names
                            .iter()
                            .fold(k, |k, (h, label)| k.replace(h.as_str(), label)),
                        v,
                    )
                })
                .collect();
            let keys: BTreeSet<&String> = got.keys().chain(exp.keys()).collect();
            for k in keys {
                let gv = got.get(k).map_or(Value::Null, |t| Value::String(t.clone()));
                check(&format!("file {k}"), gv, exp.get(k).unwrap_or(&Value::Null));
            }
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// Why: a bad command line must read as the script's.
/// What: each recorded argparse case: help, an unknown option, a missing value, an extra argument.
/// Test: this test.
#[test]
fn ilsync_cli_goldens_replay_against_the_port() {
    let clock = FakeClock::new(NOW);
    let deps = Deps {
        clock: &clock,
        env: &|_| None,
        environ: &[],
        checkout: None,
        datg: Vec::new(),
        dashboard: Vec::new(),
        lock_wait: Duration::from_secs(1),
        prefix: SYNTHETIC,
    };
    let mut problems = Vec::new();
    for want in golden()["cli"].as_array().expect("cli") {
        let args = args_of(&want["args"], "/w");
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
/// What: `trusty-architect-il-jobs il-dashboard-sync --dry-run` in the
/// recorded `full-sync-dry-run` world, its ids moved to the binary's prefix,
/// prints the recorded first line and summary; an unknown option exits 2.
/// Test: this test.
#[test]
fn the_binary_runs_il_dashboard_sync() {
    let g = golden();
    let case = g["cases"]
        .as_array()
        .expect("cases")
        .iter()
        .find(|c| c["name"] == "full-sync-dry-run")
        .expect("case");
    let world = build(&g, case);
    // The binary runs with its own prefix, so the world's ledger ids take it.
    for rel in case["files"].as_object().expect("files").keys() {
        let p = world.root.join(rel);
        let text = std::fs::read_to_string(&p).expect("read");
        std::fs::write(&p, text.replace(SYNTHETIC, PREFIX)).expect("write");
    }
    std::fs::write(world.root.join("ARCHITECT.md"), "").expect("marker");
    let bin = env!("CARGO_BIN_EXE_trusty-architect-il-jobs");
    let mut cmd = std::process::Command::new(bin);
    cmd.env_clear()
        .current_dir(&world.root)
        .arg("il-dashboard-sync");
    cmd.args(args_of(&case["runs"][0]["args"], &world.w));
    cmd.envs(world.env.iter().map(|(k, v)| (k, v)));
    let out = cmd.output().expect("run");
    // The binary runs on the wall clock, so the 24 h title window can count
    // one more create than the pinned golden: compare the lines that do not depend on it.
    let stdout = String::from_utf8_lossy(&out.stdout);
    let want = case["runs"][0]["stdout"]
        .as_str()
        .expect("stdout")
        .replace(SYNTHETIC, PREFIX);
    assert_eq!(stdout.lines().next(), want.lines().next(), "{stdout}");
    let last = stdout.lines().next_back().unwrap_or_default();
    assert!(
        last.starts_with("il_dashboard_sync (dry-run): would_create=")
            && last.ends_with(" would_close=5 errors=0"),
        "{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.status.code(), Some(0));
    let bad = std::process::Command::new(bin)
        .env_clear()
        .args(["il-dashboard-sync", "--bogus"])
        .output()
        .expect("run");
    assert_eq!(bad.status.code(), Some(2));
}
