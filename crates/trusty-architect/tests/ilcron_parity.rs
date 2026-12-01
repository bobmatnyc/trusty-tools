//! #12294 W3e-2: the il-cron goldens replay against the port.
//!
//! `fixtures/ilcron/gen.py` ran the frozen `il-cron.py` (P2 freeze
//! `0fbbc81eed`) on synthetic worlds: a schedule, a cron state, per-PM
//! ledgers and shell stand-ins for datg, il-archive and one custom job that
//! log each call to `calls.log`. Every run passes `--now`. Each run here
//! rebuilds the world, runs `ilcron::cli::run` with the same argv and
//! environment, and must match stdout, stderr, the exit code and every file
//! under the world afterwards, except where the port departs on purpose:
//! [`DEPARTURES`] (see the README) with the check that holds instead,
//! [`WARNINGS`] (one stderr line), and the exit code, which is 1 where a
//! cycle printed an error alert (the script exits 0).

mod golden_source;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use golden_source::source_problems;
use serde_json::Value;
use trusty_architect::SystemClock;
use trusty_architect::ilcron::cli::{Deps, run};

fn golden() -> Value {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ilcron/golden.json");
    serde_json::from_str(&std::fs::read_to_string(p).expect("golden")).expect("json")
}

/// Cases whose missing schedule the port warns about on stderr.
const WARNINGS: [(&str, &str); 1] = [(
    "schedule-missing",
    "il-cron: warning: <W>/sched.json is missing; no jobs run\n",
)];

/// Cases the port answers differently on purpose: `(case, alert prefix, state written)`.
/// The script runs every job (or none) and stamps the cycle; the port prints
/// the alert, exits 1, runs nothing and, for a bad state or schedule, writes nothing.
const DEPARTURES: [(&str, &str, bool); 4] = [
    (
        "state-corrupt",
        "ALERT il-cron|error|StateUnreadable: il-cron error StateUnreadable: <W>/inbox/il-cron-state.json does not load",
        false,
    ),
    (
        "schedule-corrupt",
        "ALERT il-cron|error|ScheduleUnreadable: il-cron error ScheduleUnreadable: <W>/sched.json does not load",
        false,
    ),
    (
        "bad-due",
        "ALERT il-cron|nightly|config|2026-10-17T06: job nightly not run: due \"next tuesday\" does not parse",
        true,
    ),
    (
        "bad-every",
        "ALERT il-cron|nightly|config|2026-10-17T06: job nightly not run: every \"weekly\" does not parse",
        true,
    ),
];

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
                out.insert(
                    rel,
                    std::fs::read_to_string(&p).expect("text").replace(w, "<W>"),
                );
            }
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
    // The generator's world paths all have `w_len` characters, so a result the
    // script cuts at 200 characters cuts the same text here.
    let len = usize::try_from(g["w_len"].as_u64().expect("w_len")).expect("len");
    let pad = len
        .checked_sub(base.to_string_lossy().chars().count() + 1)
        .expect("the temp dir path is longer than the golden's w_len");
    let root = base.join("w".repeat(pad));
    std::fs::create_dir(&root).expect("mkdir");
    let w = root.to_string_lossy().into_owned();
    for d in case["dirs"].as_array().expect("dirs") {
        std::fs::create_dir_all(root.join(d.as_str().expect("dir"))).expect("mkdir");
    }
    for (rel, text) in case["files"].as_object().expect("files") {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
        std::fs::write(&p, text.as_str().expect("text").replace("<W>", &w)).expect("write");
    }
    let env = g["env"]
        .as_object()
        .expect("env")
        .iter()
        .map(|(k, v)| (k.clone(), v.as_str().expect("v").replace("<W>", &w)))
        .collect();
    World {
        _dir: dir,
        root,
        w,
        env,
    }
}

fn args_of(v: &Value) -> Vec<String> {
    v.as_array()
        .expect("args")
        .iter()
        .map(|a| a.as_str().expect("arg").to_owned())
        .collect()
}

/// Why: a golden is parity evidence only against the frozen scripts it came from.
/// What: `source` names the freeze and `il-cron.py` with what it imports.
/// Test: this test.
#[test]
fn ilcron_golden_records_its_source() {
    let g = golden();
    assert_eq!(source_problems(&g), Vec::<String>::new());
    for s in ["il-cron.py", "ctx-watch.py", "datg.py"] {
        assert!(g["source"]["scripts"].get(s).is_some(), "{s} has no source");
    }
}

/// Why: the port is a drop-in only if every recorded run answers as the script did.
/// What: replays each case's runs on a rebuilt world; see the module doc.
/// Test: this test.
#[test]
fn ilcron_goldens_replay_against_the_port() {
    let g = golden();
    let mut problems = Vec::new();
    for case in g["cases"].as_array().expect("cases") {
        let name = case["name"].as_str().expect("name");
        let wd = build(&g, case);
        let lookup = |k: &str| wd.env.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
        let deps = Deps {
            clock: &SystemClock,
            env: &lookup,
            environ: &wd.env,
            checkout: None,
            datg: Vec::new(),
            archive: Vec::new(),
        };
        for (i, want) in case["runs"].as_array().expect("runs").iter().enumerate() {
            let before = walk(&wd.root, &wd.w);
            let out = run(&args_of(&want["args"]), &deps);
            let tag = format!("{name} run {i}");
            let scrub = |s: &str| s.replace(&wd.w, "<W>");
            let (stdout, stderr) = (scrub(&out.stdout), scrub(&out.stderr));
            let after = walk(&wd.root, &wd.w);
            if let Some((_, alert, writes)) = DEPARTURES.iter().find(|d| d.0 == name) {
                let ok = out.code == 1
                    && stdout.starts_with(alert)
                    && stdout.lines().count() == 1
                    && !after.contains_key("calls.log")
                    && (*writes || after == before);
                if !ok {
                    problems.push(format!(
                        "{tag}: departure: code {} stdout {stdout:?}",
                        out.code
                    ));
                }
                continue;
            }
            let mut check = |what: &str, got: Value, exp: Value| {
                if got != exp {
                    problems.push(format!("{tag}: {what}:\n got {got}\nwant {exp}"));
                }
            };
            let want_out = want["stdout"].as_str().expect("out");
            let code = if want_out.contains("ALERT il-cron|error|") {
                1
            } else {
                want["code"].as_i64().expect("code")
            };
            check("code", Value::from(out.code), Value::from(code));
            check("stdout", Value::String(stdout), want["stdout"].clone());
            let want_err = WARNINGS.iter().find(|(c, _)| *c == name).map_or_else(
                || want["stderr"].as_str().expect("err").to_owned(),
                |(_, w)| (*w).to_owned(),
            );
            check("stderr", Value::String(stderr), Value::String(want_err));
            let exp = want["files"].as_object().expect("files");
            let keys: BTreeSet<&String> = after.keys().chain(exp.keys()).collect();
            for k in keys {
                let got = after
                    .get(k)
                    .map_or(Value::Null, |t| Value::String(t.clone()));
                check(
                    &format!("file {k}"),
                    got,
                    exp.get(k).cloned().unwrap_or(Value::Null),
                );
            }
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// Why: a bad command line must read as the script's.
/// What: `-h`, an unknown option, a missing value and an extra argument.
/// Test: this test.
#[test]
fn ilcron_cli_goldens_replay_against_the_port() {
    let deps = Deps {
        clock: &SystemClock,
        env: &|_| None,
        environ: &[],
        checkout: None,
        datg: Vec::new(),
        archive: Vec::new(),
    };
    for want in golden()["cli"].as_array().expect("cli") {
        let args = args_of(&want["args"]);
        let out = run(&args, &deps);
        assert_eq!(
            out.stdout,
            want["stdout"].as_str().expect("out"),
            "{args:?}"
        );
        assert_eq!(
            out.stderr,
            want["stderr"].as_str().expect("err"),
            "{args:?}"
        );
        assert_eq!(
            i64::from(out.code),
            want["code"].as_i64().expect("code"),
            "{args:?}"
        );
    }
}

/// Why: the shipped binary must route the verb to the port.
/// What: `trusty-architect-il-jobs il-cron --dry-run --force --now ...` on the
/// first world lists the recorded due jobs; `--list` of a missing state prints `{}`.
/// Test: this test.
#[test]
fn the_binary_runs_il_cron() {
    let g = golden();
    let case = g["cases"]
        .as_array()
        .expect("cases")
        .iter()
        .find(|c| c["name"] == "unknown-builtin")
        .expect("case");
    let wd = build(&g, case);
    let bin = env!("CARGO_BIN_EXE_trusty-architect-il-jobs");
    let out = std::process::Command::new(bin)
        .env_clear()
        .envs(wd.env.iter().cloned())
        .current_dir(&wd.root)
        .args(["il-cron", "--dry-run", "--now", "2026-10-17T06:00:00Z"])
        .output()
        .expect("run");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "  would run nightly (due 2026-10-16T00:00:00Z)\n"
    );
    assert_eq!(out.status.code(), Some(0));
    let list = std::process::Command::new(bin)
        .env_clear()
        .envs(wd.env.iter().cloned())
        .args(["il-cron", "--list"])
        .output()
        .expect("run");
    assert_eq!(String::from_utf8_lossy(&list.stdout), "{}\n");
}
