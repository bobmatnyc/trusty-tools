//! #12294 PR B: the park-verb goldens replay against the port.
//!
//! `fixtures/il/park/gen.py` ran the frozen `datg.py` (freeze `2b2096bf06`, #12294 T20)
//! with its clock pinned: per case a sequence of CLI calls on a synthetic
//! ledger at `<W>/p`, one process per call. Each case here rebuilds the world
//! and makes the same calls through `trusty-architect-il datg`; stdout, stderr,
//! the exit code and every file under the world must match. A call the script
//! made with `crash` (one `datg` function replaced by one that raises, as a
//! killed process stops there) is made through the library with the matching
//! [`Fault`]: the files it leaves must match, so the stop between
//! `parked.json` and `state.json` leaves what the Python leaves, and the next
//! calls repair it the same way. A JSON decoder's message is compared up to the
//! decoder's text.
//! Test: `il_park_golden_records_its_source`, `il_park_goldens_replay_against_the_port`,
//! `crash_archive_then_update_leaves_the_task_in_both_files_as_python_does`,
//! `park_verbs_wait_on_the_python_lock_file`, `park_verbs_refuse_an_off_schema_state`,
//! `park_archive_reminder_write_failure_keeps_state`.

mod golden_source;
mod il_support;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use golden_source::source_problems;
use il_support::run_at;
use serde_json::Value;
use trusty_architect::FakeClock;
use trusty_architect::il::store::{Paths, lock};
use trusty_architect::il::{Ctx, Env, Fault, Json, Ledger, Where, resolve};

fn golden() -> Value {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/il/park/golden.json");
    serde_json::from_str(&std::fs::read_to_string(p).expect("golden")).expect("json")
}

/// Every file under `root`, keyed by its `/`-separated relative path, with `root` written `<W>`.
fn walk(root: &Path) -> BTreeMap<String, String> {
    let w = root.to_string_lossy().into_owned();
    let mut out = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).expect("read_dir").flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else {
                let rel = p.strip_prefix(root).expect("rel").to_string_lossy();
                let text = std::fs::read_to_string(&p).expect("text");
                out.insert(rel.replace('\\', "/"), text.replace(&w, "<W>"));
            }
        }
    }
    out
}

/// The text of a `parked.json malformed (...)` message with the parenthesis cut.
fn decoder_cut(s: &str) -> String {
    const HEAD: &str = "parked.json malformed (";
    const TAIL: &str = "); refusing to write";
    match (s.find(HEAD), s.find(TAIL)) {
        (Some(a), Some(b)) if b > a => format!("{}<decoder>{}", &s[..a + HEAD.len()], &s[b..]),
        _ => s.to_owned(),
    }
}

/// A recorded `crash` call made through the library with the matching fault; `Err` is the expected end.
fn crash(w: &Path, call: &[String], at: &str, clock: &FakeClock) -> Result<String, String> {
    let paths = resolve(&Where {
        project: w.join("p"),
        ..Where::default()
    })
    .map_err(|e| e.to_string())?;
    let mut ledger = Ledger::new(paths);
    ledger.fault = Some(match at {
        "commit" => Fault::Rename,
        "_write_parked" => Fault::Parked,
        other => panic!("no fault for {other}"),
    });
    let ctx = Ctx {
        clock,
        env_session: String::new(),
        warnings: Vec::new(),
    };
    let r = if call[0] == "park-archive" {
        let ids: Vec<String> = call
            .windows(2)
            .filter(|p| p[0] == "--id")
            .map(|p| p[1].clone())
            .collect();
        ledger.park_archive(&ctx, &ids, call.iter().any(|a| a == "--dry-run"))
    } else {
        ledger.park_restore(&ctx, &call[1])
    };
    r.map_err(|e| e.to_string())
}

/// A fresh world holding a case's starting files; the directory lives as long as the guard.
fn world(case: &Value) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("tempdir");
    let w = dir.path().canonicalize().expect("canonical");
    // #12294: a case's `dirs` are empty directories (an `archive.jsonl` directory fails the archive write).
    for rel in case["dirs"].as_array().into_iter().flatten() {
        std::fs::create_dir_all(w.join(rel.as_str().expect("dir"))).expect("mkdir");
    }
    for (rel, text) in case["files"].as_object().expect("files") {
        let p = w.join(rel);
        std::fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
        std::fs::write(&p, text.as_str().expect("text")).expect("write");
    }
    (dir, w)
}

/// Replays one case; returns the mismatches and the files after the last call.
fn replay(case: &Value, epoch: i64) -> (Vec<String>, BTreeMap<String, String>) {
    let name = case["name"].as_str().expect("name");
    let cut = case["decoder"].as_bool().expect("decoder");
    let (_dir, w) = world(case);
    let ws = w.to_string_lossy().into_owned();
    let clock = FakeClock::new(epoch as f64);
    let mut problems = Vec::new();
    let calls = case["calls"].as_array().expect("calls");
    let runs = case["runs"].as_array().expect("runs");
    assert_eq!(calls.len(), runs.len(), "{name}: one run per call");
    for (i, (call, want)) in calls.iter().zip(runs).enumerate() {
        let call: Vec<String> = call
            .as_array()
            .expect("call")
            .iter()
            .map(|a| a.as_str().expect("arg").to_owned())
            .collect();
        if let Some(at) = want.get("crash").and_then(Value::as_str) {
            if let Ok(msg) = crash(&w, &call, at, &clock) {
                problems.push(format!(
                    "{name} call {i}: the {at} fault did not stop it: {msg}"
                ));
            }
        } else {
            let project = w.join("p").to_string_lossy().into_owned();
            let mut args = vec!["datg", "--project", project.as_str()];
            args.extend(call.iter().map(String::as_str));
            let out = run_at(&args, "", &Env::bare(&w), epoch);
            let fix = |s: &str| {
                let s = s.replace(&ws, "<W>");
                if cut { decoder_cut(&s) } else { s }
            };
            let got = (Value::from(out.code), fix(&out.stdout), fix(&out.stderr));
            let exp = (
                want["code"].clone(),
                fix(want["stdout"].as_str().expect("stdout")),
                fix(want["stderr"].as_str().expect("stderr")),
            );
            if got != exp {
                problems.push(format!(
                    "{name} call {i} {call:?}:\n got {got:?}\nwant {exp:?}"
                ));
            }
        }
        let files = walk(&w);
        let exp_files = want["files"].as_object().expect("files");
        let keys: BTreeSet<&String> = files.keys().chain(exp_files.keys()).collect();
        for k in keys {
            let gv = files.get(k).map(String::as_str);
            let ev = exp_files.get(k).and_then(Value::as_str);
            if gv != ev {
                problems.push(format!(
                    "{name} call {i}: file {k}:\n got {gv:?}\nwant {ev:?}"
                ));
            }
        }
    }
    (problems, walk(&w))
}

fn epoch(g: &Value) -> i64 {
    g["epoch"].as_i64().expect("epoch")
}

/// Why: a golden is parity evidence only against the frozen script it came from.
/// What: `source` names the freeze and `datg.py` with the modules it imports.
/// Test: this test.
#[test]
fn il_park_golden_records_its_source() {
    let g = golden();
    assert_eq!(source_problems(&g), Vec::<String>::new());
    for s in [
        "datg.py",
        "datg_store.py",
        "ids36.py",
        "il_remind.py",
        "owner_item_check.py",
    ] {
        assert!(g["source"]["scripts"].get(s).is_some(), "{s} has no source");
    }
}

/// Why: the port is a drop-in only if every recorded call answers and writes as the script did.
/// What: replays each case on a rebuilt world; see the module doc.
/// Test: this test.
#[test]
fn il_park_goldens_replay_against_the_port() {
    let g = golden();
    let cases = g["cases"].as_array().expect("cases");
    assert!(cases.len() >= 20, "the golden holds every case");
    let problems: Vec<String> = cases.iter().flat_map(|c| replay(c, epoch(&g)).0).collect();
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// Why: a reminder must not leave `state.json` when its `archive.jsonl` row was not written (#12294, fail-open check).
/// What: replays `reminders-archive-fail` (`archive.jsonl` is a directory): park-archive exits 2 with
/// datg's message, `state.json` is byte-for-byte the starting one (both done reminders and `zq-T02`
/// still in it), and the dry run after it still names the two reminders.
/// Test: this test.
#[test]
fn park_archive_reminder_write_failure_keeps_state() {
    let g = golden();
    let case = g["cases"]
        .as_array()
        .expect("cases")
        .iter()
        .find(|c| c["name"] == "reminders-archive-fail")
        .expect("case");
    let (problems, files) = replay(case, epoch(&g));
    assert!(problems.is_empty(), "{}", problems.join("\n"));
    let state = "p/.trusty-mpm/datg/state.json";
    assert_eq!(files[state], case["files"][state].as_str().expect("state"));
    let first = &case["runs"][0];
    assert_eq!(first["code"], 2);
    assert!(
        first["stderr"]
            .as_str()
            .expect("stderr")
            .contains("cannot write archive.jsonl ([Errno 21] Is a directory"),
        "{first}"
    );
    assert!(
        case["runs"][1]["stdout"]
            .as_str()
            .expect("stdout")
            .ends_with("; 2 done reminders to archive.jsonl\n")
    );
}

fn task_ids(text: &str, key: &str) -> Vec<String> {
    let doc = Json::parse(text).expect("json");
    doc.arr(key).iter().map(|t| t.s("id").to_owned()).collect()
}

/// Why: the Python has no repair when a task changes between a stopped archive
/// and the next run: the stale copy stays in `parked.json` while the live one
/// is in `state.json`, and `park-restore` refuses it. The port keeps that
/// (Architect ruling 01:31Z: a port copies, it does not fix).
/// What: replays `crash-archive-diverged` and pins `zq-T02` in both files at the end.
/// Test: this test.
#[test]
fn crash_archive_then_update_leaves_the_task_in_both_files_as_python_does() {
    let g = golden();
    let case = g["cases"]
        .as_array()
        .expect("cases")
        .iter()
        .find(|c| c["name"] == "crash-archive-diverged")
        .expect("case");
    let (problems, files) = replay(case, epoch(&g));
    assert!(problems.is_empty(), "{}", problems.join("\n"));
    let dir = "p/.trusty-mpm/datg/";
    let live = task_ids(&files[&format!("{dir}state.json")], "tasks");
    let side = task_ids(&files[&format!("{dir}parked.json")], "tasks");
    assert!(live.contains(&"zq-T02".to_owned()), "{live:?}");
    assert!(side.contains(&"zq-T02".to_owned()), "{side:?}");
}

/// Why: a Python writer and the port must serialise on one file while both run.
/// What: holds `<dir>/.lock` as the Python's `flock` does; both park verbs give
/// up after the bounded wait (the port's departure: the script waits forever)
/// with exit 2 and no file changed.
/// Test: this test.
#[test]
fn park_verbs_wait_on_the_python_lock_file() {
    let g = golden();
    let (_dir, w) = world(&g["cases"][0]);
    let datg = w.join("p/.trusty-mpm/datg");
    let held = lock(&Paths::at(datg), Duration::from_secs(1)).expect("lock");
    let before = walk(&w);
    let project = w.join("p").to_string_lossy().into_owned();
    let env = Env::bare(&w).with("TRUSTY_IL_LOCK_WAIT_MS", "50");
    for verb in [&["park-archive"][..], &["park-restore", "zq-T02"][..]] {
        let mut args = vec!["datg", "--project", project.as_str()];
        args.extend(verb);
        let out = run_at(&args, "", &env, epoch(&g));
        assert_eq!(out.code, 2, "{verb:?}: {}", out.stderr);
        assert!(out.stderr.contains("ledger locked"), "{}", out.stderr);
        assert!(out.stderr.contains(".lock"), "{}", out.stderr);
    }
    assert_eq!(walk(&w), before);
    drop(held);
    let args = [
        "datg",
        "--project",
        project.as_str(),
        "park-archive",
        "--dry-run",
    ];
    assert_eq!(run_at(&args, "", &env, epoch(&g)).code, 0);
}

/// Why: `datg.py` parses strictly: argparse refuses an extra positional with
/// `unrecognized arguments` and exit 2 before any verb runs, so a forgotten
/// `--id` must not archive every parked task.
/// What: `park-archive zq-T02` on `archive-all`, `park-restore zq-T08 zq-T77`
/// and a bare `park-restore` on `restore` each exit 2 with the argparse message
/// and leave every file byte-identical.
/// Test: this test.
#[test]
fn park_verbs_refuse_stray_positionals_and_write_nothing() {
    // #12294: a direct test, not a golden: `gen.py` cannot record an argparse
    // error because its `SystemExit` escapes the runner.
    let g = golden();
    let calls: [(&str, &[&str], &str); 3] = [
        (
            "archive-all",
            &["park-archive", "zq-T02"],
            "unrecognized arguments: zq-T02",
        ),
        (
            "restore",
            &["park-restore", "zq-T08", "zq-T77"],
            "unrecognized arguments: zq-T77",
        ),
        (
            "restore",
            &["park-restore"],
            "the following arguments are required: id",
        ),
    ];
    for (name, verb, msg) in calls {
        let case = g["cases"]
            .as_array()
            .expect("cases")
            .iter()
            .find(|c| c["name"] == name)
            .expect("case");
        let (_dir, w) = world(case);
        let before = walk(&w);
        let project = w.join("p").to_string_lossy().into_owned();
        let mut args = vec!["datg", "--project", project.as_str()];
        args.extend(verb);
        let out = run_at(&args, "", &Env::bare(&w), epoch(&g));
        assert_eq!(out.code, 2, "{verb:?}: {}", out.stderr);
        assert_eq!(out.stdout, "", "{verb:?}");
        assert!(out.stderr.contains(msg), "{verb:?}: {}", out.stderr);
        assert_eq!(walk(&w), before, "{verb:?} changed a file");
    }
}

/// Why: the port checks `state.json` against the schema before every write
/// (a departure the rest of `il/` makes); the script would archive from an
/// off-schema ledger.
/// What: a status outside the schema (the first open entry, item `zq-D01`) makes both park verbs exit 2 with
/// the schema message and no file changed.
/// Test: this test.
#[test]
fn park_verbs_refuse_an_off_schema_state() {
    let g = golden();
    let (_dir, w) = world(&g["cases"][0]);
    let state = w.join("p/.trusty-mpm/datg/state.json");
    let text = std::fs::read_to_string(&state).expect("state");
    let bad = text.replacen("\"status\":\"open\"", "\"status\":\"bogus\"", 1);
    assert_ne!(bad, text, "the fixture has an open entry");
    std::fs::write(&state, bad).expect("write");
    let before = walk(&w);
    let project = w.join("p").to_string_lossy().into_owned();
    for verb in [&["park-archive"][..], &["park-restore", "zq-T02"][..]] {
        let mut args = vec!["datg", "--project", project.as_str()];
        args.extend(verb);
        let out = run_at(&args, "", &Env::bare(&w), epoch(&g));
        assert_eq!(out.code, 2, "{verb:?}: {}", out.stderr);
        assert!(out.stderr.contains("state.json schema"), "{}", out.stderr);
    }
    let after: BTreeMap<String, String> = walk(&w)
        .into_iter()
        .filter(|(k, _)| !k.ends_with(".lock"))
        .collect();
    assert_eq!(after, before);
}
